//! Live mode for a registered mini.
//!
//! Actionable writes go to the mini's home store first, as a compare-and-set
//! against the home revision; once home confirms, the same post-state is
//! mirrored into the mini so the agent's view stays consistent. Narrative
//! writes stay local proposals, merged back through the registered merge path
//! before a close. The mini's cut is never evidence for an action.
//!
//! Everything here talks to storage through [`Backend`] and to the merge path
//! through [`MergeBack`], so the rules are testable without an external binary.
use crate::backend::{Backend, Claims, Ctx, SeedWrite, WriteBatch};
use crate::engine;
use crate::error::{ErrorKind, Result, SdError};
use crate::model::{Comment, Seed, Snapshot};
use crate::vocab::term;
use std::collections::{BTreeMap, BTreeSet};

// ---------------------------------------------------------------- classifier

/// Seed predicates Seeds declares narrative. This is the whole allowlist:
/// any other field is actionable.
pub fn narrative_predicates() -> Vec<String> {
    vec![term::notes()]
}

/// Bookkeeping every write changes. Never an action by itself, never
/// narrative content either.
pub fn bookkeeping_predicates() -> Vec<String> {
    vec![term::revision(), term::updated_at()]
}

/// Copy every declared narrative field from `from` onto `onto`. Must cover
/// exactly [`narrative_predicates`] (a unit test holds the two together).
pub fn overlay_narrative(onto: &mut Seed, from: &Seed) {
    onto.notes.clone_from(&from.notes);
}

/// What a write is, for routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteClass {
    /// Only declared narrative changes: stays a local proposal.
    Narrative,
    /// Anything else: goes home immediately.
    Actionable,
}

/// Whether a comment asks something: a question mark or an `@name` mention.
/// A comment that asks is actionable (someone must answer it).
pub fn comment_asks(text: &str) -> bool {
    text.contains('?')
        || text
            .split(|c: char| !(c.is_alphanumeric() || c == '@' || c == '-' || c == '_'))
            .any(|word| {
                word.strip_prefix('@')
                    .and_then(|rest| rest.chars().next())
                    .is_some_and(char::is_alphanumeric)
            })
}

/// The predicates whose values differ between two versions of a seed.
pub fn changed_predicates(before: &Seed, after: &Seed) -> BTreeSet<String> {
    let b: BTreeSet<_> = before.facts().into_iter().collect();
    let a: BTreeSet<_> = after.facts().into_iter().collect();
    b.symmetric_difference(&a).map(|(p, _)| p.clone()).collect()
}

fn only_narrative(before: &Seed, after: &Seed) -> bool {
    let allowed: BTreeSet<String> = narrative_predicates()
        .into_iter()
        .chain(bookkeeping_predicates())
        .collect();
    before.ephemeral == after.ephemeral && changed_predicates(before, after).is_subset(&allowed)
}

/// THE classifier. A batch is narrative only when every part of it is on the
/// declared narrative allowlist: comments that ask nothing, and seed edits
/// that change only narrative fields. New seeds, deletions, any other field
/// (claims, status, priority, rank, due, defer, lane, dependencies, labels,
/// unmodelled facts) and comments that ask are actionable.
pub fn classify(
    batch: &WriteBatch,
    current: &mut dyn FnMut(&str) -> Result<Option<Seed>>,
) -> Result<WriteClass> {
    if !batch.delete_seeds.is_empty() || !batch.delete_comments.is_empty() {
        return Ok(WriteClass::Actionable);
    }
    if batch.comments.iter().any(|c| comment_asks(&c.text)) {
        return Ok(WriteClass::Actionable);
    }
    for w in &batch.seeds {
        match current(&w.seed.id)? {
            Some(before) if only_narrative(&before, &w.seed) => {}
            _ => return Ok(WriteClass::Actionable),
        }
    }
    Ok(WriteClass::Narrative)
}

// ---------------------------------------------------------------- routing

const NARRATIVE_SCHEMA: &str = "seeds-live-narrative/v1";

/// The router's signal that a write is narrative and belongs in the mini.
/// Nothing was written anywhere when it is returned.
fn narrative_signal() -> SdError {
    SdError::failed("narrative write: route it to the mini as a proposal")
        .with_details(serde_json::json!({ "schema": NARRATIVE_SCHEMA }))
}

/// Whether `e` is the router's narrative signal.
pub fn is_narrative_signal(e: &SdError) -> bool {
    e.kind == ErrorKind::Failed
        && e.details.as_ref().and_then(|d| d.get("schema")) == Some(&NARRATIVE_SCHEMA.into())
}

/// One home write the router made, for mirroring.
#[derive(Debug, Clone)]
pub struct HomeWrite {
    /// The batch as the engine built it.
    pub batch: WriteBatch,
    /// The home transaction.
    pub tx: u64,
    /// Seeds whose narrative fields this home write changed.
    pub narrative_written: BTreeSet<String>,
}

/// Reads come from home. Commits are classified: actionable batches are
/// re-read and written at home as a compare-and-set on the home revision;
/// narrative batches return [`is_narrative_signal`] with nothing written.
/// Once one batch went home, later batches of the same command follow it.
pub struct LiveRouter<'a> {
    home: &'a mut dyn Backend,
    mini_label: String,
    /// Home writes made, in order.
    pub home_writes: Vec<HomeWrite>,
}

impl<'a> LiveRouter<'a> {
    /// Route against `home`; home writes name `mini_label` in their source.
    pub fn new(home: &'a mut dyn Backend, mini_label: &str) -> Self {
        Self {
            home,
            mini_label: mini_label.into(),
            home_writes: Vec::new(),
        }
    }
}

/// Re-read every written seed at home and refuse unless its revision is the
/// one the batch was built from. Revision covers every seed field (owner,
/// assignee, status, blockers, holds), so a stale read never acts.
fn verify_home_revisions(
    home: &dyn Backend,
    batch: &WriteBatch,
) -> Result<BTreeMap<String, Option<Seed>>> {
    let ids: Vec<String> = batch
        .seeds
        .iter()
        .map(|w| w.seed.id.clone())
        .chain(batch.delete_seeds.iter().map(|(id, _)| id.clone()))
        .collect();
    let snap = if ids.is_empty() {
        Snapshot::default()
    } else {
        home.snapshot_items(&ids)?
    };
    let mut pre = BTreeMap::new();
    let check = |id: &str, want: Option<u64>| -> Result<()> {
        let have = snap.seeds.get(id).map(|s| s.revision);
        if have != want {
            return Err(SdError::conflict(format!(
                "{id}: home revision is {}, the write was built from {}; nothing was \
                 written at home. Re-read and retry.",
                have.map_or("absent".into(), |r| r.to_string()),
                want.map_or("absent".into(), |r| r.to_string()),
            )));
        }
        Ok(())
    };
    for w in &batch.seeds {
        check(&w.seed.id, w.expected_revision)?;
        pre.insert(w.seed.id.clone(), snap.seeds.get(&w.seed.id).cloned());
    }
    for (id, rev) in &batch.delete_seeds {
        check(id, Some(*rev))?;
    }
    Ok(pre)
}

impl Backend for LiveRouter<'_> {
    fn project_graph(&self) -> Option<&str> {
        self.home.project_graph()
    }
    fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        self.home.snapshot(at)
    }
    fn snapshot_items(&self, ids: &[String]) -> Result<Snapshot> {
        self.home.snapshot_items(ids)
    }
    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
        self.home.ready_ids(at)
    }
    fn claims_of(&self, id: &str) -> Result<Vec<(u64, Claims)>> {
        self.home.claims_of(id)
    }
    fn legacy_present(&self) -> Result<bool> {
        self.home.legacy_present()
    }
    fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> Result<u64> {
        if self.home_writes.is_empty() {
            let home = &*self.home;
            let class = classify(batch, &mut |id| {
                Ok(home.snapshot_items(&[id.to_string()])?.seeds.remove(id))
            })?;
            if class == WriteClass::Narrative {
                return Err(narrative_signal());
            }
        }
        let pre = verify_home_revisions(&*self.home, batch)?;
        let mut named = batch.clone();
        named.source = format!("{};live-mini={}", batch.source, self.mini_label);
        let tx = self.home.commit(&named, ctx)?;
        let narrative_written = batch
            .seeds
            .iter()
            .filter(|w| match pre.get(&w.seed.id).cloned().flatten() {
                Some(before) => {
                    let mut probe = before.clone();
                    overlay_narrative(&mut probe, &w.seed);
                    probe != before
                }
                None => true,
            })
            .map(|w| w.seed.id.clone())
            .collect();
        self.home_writes.push(HomeWrite {
            batch: batch.clone(),
            tx,
            narrative_written,
        });
        Ok(tx)
    }
}

/// Reads delegate; commits are recorded and never written. Used to check
/// that a home close would pass before anything is merged.
struct DryRun<'a>(&'a dyn Backend);

impl Backend for DryRun<'_> {
    fn project_graph(&self) -> Option<&str> {
        self.0.project_graph()
    }
    fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        self.0.snapshot(at)
    }
    fn snapshot_items(&self, ids: &[String]) -> Result<Snapshot> {
        self.0.snapshot_items(ids)
    }
    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
        self.0.ready_ids(at)
    }
    fn claims_of(&self, id: &str) -> Result<Vec<(u64, Claims)>> {
        self.0.claims_of(id)
    }
    fn legacy_present(&self) -> Result<bool> {
        self.0.legacy_present()
    }
    fn commit(&mut self, _batch: &WriteBatch, _ctx: &Ctx) -> Result<u64> {
        Ok(0)
    }
}

// ---------------------------------------------------------------- mirroring

/// What a mirror into the mini did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MirrorReport {
    /// The mini transaction, when anything changed.
    pub tx: Option<u64>,
    /// What could not be mirrored (home stays authoritative).
    pub skipped: Vec<String>,
}

/// Apply home's current state of `ids` to the mini. The mini keeps its own
/// pending narrative fields unless home's write changed them
/// (`narrative_written`). Revision and modification time follow home, so a
/// later merge sees identical values for every slot home already decided.
pub fn mirror(
    local: &mut dyn Backend,
    home: &dyn Backend,
    ids: &BTreeSet<String>,
    narrative_written: &BTreeSet<String>,
    ctx: &Ctx,
    source: &str,
) -> Result<MirrorReport> {
    let ids: Vec<String> = ids.iter().cloned().collect();
    let h = home.snapshot_items(&ids)?;
    let l = local.snapshot_items(&ids)?;
    let mut batch = WriteBatch {
        source: source.into(),
        ..WriteBatch::default()
    };
    let mut report = MirrorReport::default();
    for id in &ids {
        match (h.seeds.get(id), l.seeds.get(id)) {
            (Some(hs), ls) => {
                let mut want = hs.clone();
                if let Some(ls) = ls {
                    if ls.ephemeral != hs.ephemeral {
                        report
                            .skipped
                            .push(format!("{id} lives in a different graph locally"));
                        continue;
                    }
                    if !narrative_written.contains(id) {
                        overlay_narrative(&mut want, ls);
                    }
                    if want == *ls {
                        continue;
                    }
                }
                batch.seeds.push(SeedWrite {
                    seed: want,
                    expected_revision: ls.map(|s| s.revision),
                });
            }
            (None, Some(ls)) => batch.delete_seeds.push((id.clone(), ls.revision)),
            (None, None) => {}
        }
        let local_comments: BTreeMap<u64, &Comment> = l
            .comments_on(id)
            .into_iter()
            .map(|c| (c.index, c))
            .collect();
        for hc in h.comments_on(id) {
            match local_comments.get(&hc.index) {
                None => batch.comments.push(hc.clone()),
                Some(lc) if *lc == hc => {}
                Some(_) => report.skipped.push(format!(
                    "comment {} on {id} differs locally; a merge will hold it",
                    hc.index
                )),
            }
        }
    }
    if !batch.is_empty() {
        report.tx = Some(local.commit(&batch, ctx)?);
    }
    Ok(report)
}

/// Before a merge: give every seed whose local difference from home is only
/// narrative home's revision and actionable state, keeping the local
/// narrative. Seeds with any local actionable difference are left for the
/// merge to judge. Writes nothing when nothing differs.
pub fn rebase_onto_home(
    local: &mut dyn Backend,
    home: &dyn Backend,
    ctx: &Ctx,
) -> Result<Vec<String>> {
    let l = local.snapshot(None)?;
    let ids: Vec<String> = l.seeds.keys().cloned().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let h = home.snapshot_items(&ids)?;
    let mut batch = WriteBatch {
        source: "seeds:live-rebase".into(),
        ..WriteBatch::default()
    };
    for (id, ls) in &l.seeds {
        let Some(hs) = h.seeds.get(id) else { continue };
        if ls == hs || !only_narrative(hs, ls) {
            continue;
        }
        let mut want = hs.clone();
        overlay_narrative(&mut want, ls);
        if want != *ls {
            batch.seeds.push(SeedWrite {
                seed: want,
                expected_revision: Some(ls.revision),
            });
        }
    }
    let rebased = batch.seeds.iter().map(|w| w.seed.id.clone()).collect();
    if !batch.is_empty() {
        local.commit(&batch, ctx)?;
    }
    Ok(rebased)
}

// ---------------------------------------------------------------- merge seam

/// A merge receipt, as home recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeReceipt {
    /// The merge's id.
    pub merge_id: String,
    /// The frozen incoming coordinate (`STORE@EPOCH#TX`).
    pub incoming: String,
    /// Slots the merge held (nonzero means not fully admitted).
    pub held: u64,
}

/// What one merge attempt reported.
#[derive(Debug, Clone)]
pub enum MergeReply {
    /// Admitted (or already admitted) with this receipt.
    Applied(MergeReceipt),
    /// Held: competing edits need a decision. Nothing was admitted.
    Held(serde_json::Value),
    /// Refused by the home process.
    Refused(SdError),
    /// No readable reply: the merge may or may not have been admitted.
    Lost(String),
}

/// The registered merge path for one mini. The command-line implementation
/// runs `quipu mini status|merge|receipt`; tests substitute a fake.
pub trait MergeBack {
    /// The frozen incoming coordinate of the mini's current head.
    fn head(&mut self) -> Result<String>;
    /// Submit the mini's pending proposals to home, once.
    fn merge(&mut self) -> Result<MergeReply>;
    /// Read back the receipt for `incoming`, if home has one.
    fn receipt(&mut self, incoming: &str) -> Result<Option<MergeReceipt>>;
}

/// Opens the two stores. Handles are dropped before every merge so the merge
/// process can open both files.
pub trait LiveStores {
    /// The home store, writable.
    fn home(&mut self) -> Result<Box<dyn Backend>>;
    /// The mini, writable for local proposals.
    fn local(&mut self) -> Result<Box<dyn Backend>>;
}

// ---------------------------------------------------------------- close

/// `sd close` in live mode, for one item.
#[derive(Debug, Clone, Default)]
pub struct LiveCloseReq {
    /// The item.
    pub id: String,
    /// The close reason as given.
    pub reason: Option<String>,
    /// The close outcome.
    pub outcome: Option<String>,
    /// Close despite open blockers.
    pub force: bool,
    /// A comment written with the home close.
    pub transition_comment: Option<String>,
    /// How home writes name the mini.
    pub mini_label: String,
}

/// What a live close did.
#[derive(Debug, Clone)]
pub struct LiveCloseReport {
    /// The item as closed at home.
    pub seed: Seed,
    /// The home close transaction.
    pub home_tx: u64,
    /// The merge receipt the close cites.
    pub receipt: MergeReceipt,
    /// Whether the receipt was read back rather than produced by this run.
    pub receipt_read_back: bool,
    /// The mirror of the close into the mini.
    pub mirror: MirrorReport,
    /// Engine warnings.
    pub warnings: Vec<String>,
}

fn check_closable(home: &dyn Backend, id: &str, ctx: &Ctx) -> Result<Seed> {
    let snap = home.snapshot_items(&[id.to_string()])?;
    let seed = snap.get(id)?.clone();
    if seed.status == "closed" {
        return Err(SdError::conflict(format!(
            "{id} is already closed at home; nothing was merged or written"
        )));
    }
    if let Some(holder) = seed.assignee.as_deref().filter(|a| *a != ctx.actor) {
        return Err(SdError::conflict(format!(
            "{id} is claimed at home by {holder}; nothing was merged or written"
        )));
    }
    Ok(seed)
}

/// Merge the mini's pending narrative, then close at home citing the receipt.
///
/// 1. Re-read the item at home and dry-run the close (nothing written).
/// 2. Local close: rebase narrative-only differences onto home, so the
///    merge sees home's values for every slot home already decided. A crash
///    from here until the merge leaves the proposal in the mini file and the
///    home claim (whose write names the mini) in place; rerunning resumes.
/// 3. Merge once. An earlier receipt for the same head is read back and
///    reused; a lost reply is reconciled by reading the receipt back, never
///    by resending. A held or refused merge stops here: the item stays in
///    progress at home.
/// 4. Re-read at home and close as a compare-and-set, with the receipt in
///    the reason; then mirror the close into the mini.
pub fn close_live(
    stores: &mut dyn LiveStores,
    merger: &mut dyn MergeBack,
    ctx: &Ctx,
    req: &LiveCloseReq,
) -> Result<LiveCloseReport> {
    let ids = [req.id.clone()];
    {
        let home = stores.home()?;
        check_closable(&*home, &req.id, ctx)?;
        engine::close_as(
            &mut DryRun(&*home),
            ctx,
            &ids,
            req.reason.as_deref(),
            req.outcome.as_deref(),
            req.force,
            req.transition_comment.as_deref(),
        )?;
        let mut local = stores.local()?;
        rebase_onto_home(&mut *local, &*home, ctx)?;
    }
    let incoming = merger.head()?;
    let (receipt, read_back) = match merger.receipt(&incoming)? {
        Some(r) => (r, true),
        None => match merger.merge()? {
            MergeReply::Applied(r) => (r, false),
            MergeReply::Held(details) => {
                return Err(SdError::conflict(format!(
                    "the mini merge is held; {} stays in progress at home and was not \
                     closed. Resolve the hold with `quipu mini plan` and a decisions file, \
                     then close again",
                    req.id
                ))
                .with_details(
                    serde_json::json!({"schema":"seeds-live-close-held/v1","merge":details}),
                ))
            }
            MergeReply::Refused(e) => {
                return Err(SdError::new(
                    e.kind,
                    format!(
                        "the mini merge was refused; {} was not closed: {}",
                        req.id, e.message
                    ),
                )
                .with_details(e.details.unwrap_or_default()))
            }
            MergeReply::Lost(why) => match merger.receipt(&incoming)? {
                Some(r) => (r, true),
                None => {
                    return Err(SdError::new(
                        ErrorKind::Indeterminate,
                        format!(
                            "the mini merge reply was lost ({why}) and no receipt exists for \
                             {incoming}; {} was not closed. Read the receipt back with \
                             `quipu mini receipt --incoming {incoming}` before anything else; \
                             do not resend",
                            req.id
                        ),
                    ))
                }
            },
        },
    };
    if receipt.held > 0 || receipt.incoming != incoming {
        return Err(SdError::conflict(format!(
            "merge receipt {} does not fully admit {incoming} ({} slot(s) held); {} stays in \
             progress at home and was not closed",
            receipt.merge_id, receipt.held, req.id
        )));
    }
    let mut home = stores.home()?;
    check_closable(&*home, &req.id, ctx)?;
    let reason = format!(
        "{}{}mini merge receipt {} (incoming {})",
        req.reason.as_deref().unwrap_or(""),
        if req.reason.is_some() { "; " } else { "" },
        receipt.merge_id,
        receipt.incoming
    );
    let (seeds, home_writes, warnings) = {
        let mut router = LiveRouter::new(&mut *home, &req.mini_label);
        let (seeds, _, warnings) = engine::close_as(
            &mut router,
            ctx,
            &ids,
            Some(&reason),
            req.outcome.as_deref(),
            req.force,
            req.transition_comment.as_deref(),
        )?;
        (seeds, router.home_writes, warnings)
    };
    let home_tx = home_writes
        .last()
        .map(|w| w.tx)
        .ok_or_else(|| SdError::failed("the home close wrote nothing"))?;
    let narrative: BTreeSet<String> = home_writes
        .iter()
        .flat_map(|w| w.narrative_written.iter().cloned())
        .collect();
    let mut local = stores.local()?;
    let mirror = mirror(
        &mut *local,
        &*home,
        &ids.iter().cloned().collect(),
        &narrative,
        ctx,
        "seeds:live-mirror",
    )
    .unwrap_or_else(|e| MirrorReport {
        tx: None,
        skipped: vec![format!("mirror failed: {}", e.message)],
    });
    Ok(LiveCloseReport {
        seed: seeds
            .into_iter()
            .next()
            .ok_or_else(|| SdError::not_found(&req.id))?,
        home_tx,
        receipt,
        receipt_read_back: read_back,
        mirror,
        warnings,
    })
}

/// Every seed a list of home writes touched.
pub fn touched_ids(writes: &[HomeWrite]) -> BTreeSet<String> {
    writes
        .iter()
        .flat_map(|w| {
            w.batch
                .seeds
                .iter()
                .map(|s| s.seed.id.clone())
                .chain(w.batch.delete_seeds.iter().map(|(id, _)| id.clone()))
                .chain(w.batch.comments.iter().map(|c| c.seed.clone()))
                .chain(w.batch.delete_comments.iter().map(|(id, _)| id.clone()))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(test)]
#[path = "mini_live_tests.rs"]
mod tests;
