//! The storage seam.
//!
//! The core (verbs, the ready computation, JSON output) talks to storage only
//! through [`Backend`]. The one implementation today is
//! [`crate::quipu_backend::QuipuBackend`], which runs on a quipu store: a local
//! file in the native `sd` CLI, an in-memory store on wasm32. A backend never
//! reads a clock or the filesystem on its own behalf; time arrives in [`Ctx`].

use crate::error::Result;
use std::collections::BTreeSet;

use crate::model::{Comment, Fact, Obj, Seed, Snapshot};

/// Who is acting, and when. Injected by the caller: the core never reads a
/// clock, so it runs unchanged on wasm32.
#[derive(Debug, Clone)]
pub struct Ctx {
    /// The current instant, ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
    pub now: String,
    /// The actor, recorded on every transaction and used by `--claim`.
    pub actor: String,
    /// The id prefix for new seeds.
    pub prefix: String,
    /// What the writer SAYS it is (br's tier-1 attribution). Self-asserted and
    /// unverified: recorded as `declared`, never as the actor.
    pub claims: Claims,
}

/// Self-asserted attribution for a write: `--agent-name`, `--harness`,
/// `--model`. Nothing checks it, so it is stored as a claim beside the write's
/// actor and never stands in for it (or for a signed principal).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Claims {
    /// The agent's name, as it gives it.
    pub agent_name: Option<String>,
    /// The harness it says it runs in.
    pub harness: Option<String>,
    /// The model it says it is.
    pub model: Option<String>,
    /// The session it says it writes from (br's `--session`).
    pub session: Option<String>,
}

impl Claims {
    /// Whether no claim was made.
    pub fn is_empty(&self) -> bool {
        self.agent_name.is_none()
            && self.harness.is_none()
            && self.model.is_none()
            && self.session.is_none()
    }
}

/// The provenance record for one write, identical in every storage mode: a
/// `seeds:Write` node (the actor, source, time and every seed written) and,
/// when the writer made claims, a `seeds:AttributionClaim` node tagged
/// `aegis:sourceKind "declared"`. Written to [`crate::vocab::provenance_graph`],
/// which snapshots and exports never read.
pub fn write_record(write_iri: &str, batch: &WriteBatch, ctx: &Ctx) -> Vec<(String, Vec<Fact>)> {
    use crate::vocab::{self, AEGIS, RDF_TYPE};
    let s = |t: &str| Obj::Str(t.to_string());
    let mut w: Vec<Fact> = vec![
        (RDF_TYPE.into(), Obj::Iri(vocab::seeds("Write"))),
        (vocab::seeds("actor"), s(&ctx.actor)),
        (vocab::seeds("source"), s(&batch.source)),
        (vocab::seeds("at"), s(&ctx.now)),
    ];
    let written = batch
        .seeds
        .iter()
        .map(|x| x.seed.id.clone())
        .chain(batch.delete_seeds.iter().map(|(id, _)| id.clone()))
        .chain(batch.comments.iter().map(|c| c.seed.clone()));
    for id in written {
        let f = (vocab::seeds("wrote"), Obj::Iri(vocab::item_iri(&id)));
        if !w.contains(&f) {
            w.push(f);
        }
    }
    // Each seed version this write produced, as `<id>@<revision>`, so a claim
    // is matched to exactly the version it wrote (a timestamp is not unique:
    // several writes land in one second).
    for x in &batch.seeds {
        w.push((
            vocab::seeds("version"),
            s(&format!("{}@{}", x.seed.id, x.seed.revision)),
        ));
    }
    let mut out = Vec::new();
    if !ctx.claims.is_empty() {
        let claim_iri = format!("{write_iri}-claim");
        w.push((vocab::seeds("claimed"), Obj::Iri(claim_iri.clone())));
        let mut c: Vec<Fact> = vec![
            (RDF_TYPE.into(), Obj::Iri(vocab::seeds("AttributionClaim"))),
            (format!("{AEGIS}sourceKind"), s("declared")),
        ];
        for (p, v) in [
            ("agentName", &ctx.claims.agent_name),
            ("harness", &ctx.claims.harness),
            ("model", &ctx.claims.model),
            ("session", &ctx.claims.session),
        ] {
            if let Some(v) = v {
                c.push((vocab::seeds(p), s(v)));
            }
        }
        out.push((claim_iri, c));
    }
    out.insert(0, (write_iri.to_string(), w));
    out
}

/// What a listing's filters say about which seeds can match, in the terms a
/// backend can answer from an index ([`Backend::snapshot_where`]). Every
/// field narrows; an empty query matches every seed. Values are compared the
/// way [`Seed::from_facts`] reads them, so a backend can push each down as a
/// bound pattern; [`SeedQuery::matches`] is the exact meaning.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedQuery {
    /// Only seeds whose status is one of these. Statuses outside
    /// [`crate::model::STATUSES`] are matched too when `other_statuses`.
    pub statuses: Option<BTreeSet<String>>,
    /// With `statuses`: also seeds whose status is none of
    /// [`crate::model::STATUSES`] (a value some other writer stored).
    pub other_statuses: bool,
    /// Only this type.
    pub issue_type: Option<String>,
    /// Only this assignee.
    pub assignee: Option<String>,
    /// Only seeds carrying every one of these labels.
    pub labels: BTreeSet<String>,
    /// Only this priority.
    pub priority: Option<u8>,
    /// Only children of this seed.
    pub parent: Option<String>,
    /// Only this work lane (`now`, `next` or `later`).
    pub lane: Option<String>,
}

impl SeedQuery {
    /// Whether the query constrains nothing (every seed matches).
    pub fn is_unconstrained(&self) -> bool {
        self.statuses.is_none()
            && self.issue_type.is_none()
            && self.assignee.is_none()
            && self.labels.is_empty()
            && self.priority.is_none()
            && self.parent.is_none()
            && self.lane.is_none()
    }

    /// Whether `s` matches: the exact meaning a backend's answer must cover.
    pub fn matches(&self, s: &Seed) -> bool {
        let known = crate::model::STATUSES.contains(&s.status.as_str());
        self.statuses
            .as_ref()
            .is_none_or(|w| w.contains(&s.status) || (self.other_statuses && !known))
            && self.issue_type.as_ref().is_none_or(|t| &s.issue_type == t)
            && self
                .assignee
                .as_ref()
                .is_none_or(|a| s.assignee.as_ref() == Some(a))
            && self.labels.is_subset(&s.labels)
            && self.priority.is_none_or(|p| s.priority == p)
            && self
                .parent
                .as_ref()
                .is_none_or(|p| s.parent.as_ref() == Some(p))
            && self
                .lane
                .as_ref()
                .is_none_or(|l| s.lane.as_ref() == Some(l))
    }
}

/// Add `more` to `snap`: its seeds (a later read of a seed replaces the
/// earlier one; both are current) and the comments `snap` does not hold yet,
/// so scoped reads of overlapping items never duplicate a comment.
pub fn merge_snapshots(snap: &mut Snapshot, more: Snapshot) {
    snap.seeds.extend(more.seeds);
    let have: BTreeSet<(String, u64)> = snap
        .comments
        .iter()
        .map(|c| (c.seed.clone(), c.index))
        .collect();
    snap.comments.extend(
        more.comments
            .into_iter()
            .filter(|c| !have.contains(&(c.seed.clone(), c.index))),
    );
    snap.comments
        .sort_by(|a, b| (&a.seed, a.index).cmp(&(&b.seed, b.index)));
}

/// One seed to write, with the revision the writer read it at.
#[derive(Debug, Clone)]
pub struct SeedWrite {
    /// The complete post-state of the seed.
    pub seed: Seed,
    /// The revision the writer based this on: `None` for a new seed (which
    /// must not exist yet), `Some(r)` for an update (which must still be at
    /// revision `r`). A mismatch is a [`crate::error::ErrorKind::Conflict`]
    /// and nothing in the batch is written.
    pub expected_revision: Option<u64>,
}

/// Everything one verb writes. A batch is one transaction: all of it lands, or
/// none of it does. (A sync too large for the server is pushed as several
/// batches, each its own transaction; see [`crate::sync_batch::split_for_cap`].)
#[derive(Debug, Clone, Default)]
pub struct WriteBatch {
    /// Shared seeds whose revisions must still match, without rewriting them.
    pub read_revisions: Vec<(String, u64)>,
    /// Seeds to create or replace.
    pub seeds: Vec<SeedWrite>,
    /// New comments (a comment is never edited).
    pub comments: Vec<Comment>,
    /// Seeds to remove entirely, each with the revision the writer read. Only
    /// import and sync remove seeds (to match a ledger that no longer holds
    /// them); no verb deletes.
    pub delete_seeds: Vec<(String, u64)>,
    /// Comments to remove, as (seed id, index). Only sync uses this, to
    /// renumber a comment that collided with one written elsewhere.
    pub delete_comments: Vec<(String, u64)>,
    /// The transaction source tag, e.g. `seeds:update`.
    pub source: String,
}

impl WriteBatch {
    /// A batch that changes nothing.
    pub fn is_empty(&self) -> bool {
        self.seeds.is_empty()
            && self.comments.is_empty()
            && self.delete_seeds.is_empty()
            && self.delete_comments.is_empty()
    }
}

/// A directive-hint lookup running on its own thread
/// ([`Backend::spawn_directive_hints`]).
pub type DirectiveHintsJob = std::thread::JoinHandle<Result<Option<Vec<(String, f64)>>>>;

/// A duplicate lookup and its elapsed time, measured by the native worker.
pub type DuplicateJob<T> = std::thread::JoinHandle<(Result<T>, std::time::Duration)>;

/// Independent reads started alongside the caller's active snapshot.
pub struct DuplicateJobs {
    pub closed: Option<DuplicateJob<Option<Snapshot>>>,
    pub resolve: DuplicateJob<CreationResolution>,
}

/// What a backend's own resolver said about a proposed seed. "Not asked" is
/// a separate state: it must never read as "asked, nothing found".
#[derive(Debug, Clone)]
pub enum CreationResolution {
    /// This backend has no resolver; intake's name corpus is the whole check.
    NoResolver,
    /// The resolver answered in full; an empty list means nothing was found.
    Candidates(Vec<quipu::resolution::EntityCandidate>),
    /// The resolver did not cover this board, for the short reason `why`: the
    /// backend did not ask it, or the server left the board's graph out.
    /// `candidates` is what it did find in other graphs; an empty list says
    /// nothing about duplicates.
    NotQueried {
        why: &'static str,
        candidates: Vec<quipu::resolution::EntityCandidate>,
    },
}

/// Storage for one project.
pub trait Backend {
    /// Like `spawn_directive_hints`, return None for inline reads. Only
    /// start the closed lookup when a cutoff and cap are supplied.
    fn spawn_duplicate_reads(
        &self,
        _closed: Option<(&str, usize)>,
        _title: &str,
        _description: Option<&str>,
    ) -> Option<DuplicateJobs> {
        None
    }

    /// Remote creation resolution, including configured embeddings. Local
    /// backends have no resolver and intake builds an active-only name corpus.
    fn creation_resolution(
        &self,
        _title: &str,
        _description: Option<&str>,
    ) -> Result<CreationResolution> {
        Ok(CreationResolution::NoResolver)
    }

    /// Operator directives nearest to a new seed's text, best first, as
    /// (IRI, score) (aegis-8dda.9). Local backends have no directive corpus
    /// and return None. Advisory only: callers never block a create on it.
    fn directive_hints(&self, _text: &str, _limit: usize) -> Result<Option<Vec<(String, f64)>>> {
        Ok(None)
    }

    /// [`Backend::directive_hints`] started on its own thread, so a create
    /// can run it alongside the duplicate gate's `/resolve` (aegis-n0wc).
    /// `None`: this backend has no concurrent form, and the caller asks
    /// [`Backend::directive_hints`] in line instead.
    fn spawn_directive_hints(&self, _text: &str, _limit: usize) -> Option<DirectiveHintsJob> {
        None
    }

    /// IDs carrying governed rescope metadata. Remote readers must override
    /// this with a bounded indexed read; an incomplete answer is an error.
    fn spec_change_ids(&self) -> Result<Vec<String>> {
        let snap = self.snapshot(None)?;
        Ok(snap
            .seeds
            .values()
            .filter(|seed| {
                seed.extra
                    .iter()
                    .any(|(p, _)| p == &crate::vocab::seeds("specVersion"))
            })
            .map(|seed| seed.id.clone())
            .collect())
    }
    /// Explicit project dataset for declarations that refer to local seed IDs.
    fn project_graph(&self) -> Option<&str> {
        None
    }
    /// Whether blocker discovery requires an explicit graph because the
    /// backend cannot enumerate the entire store.
    fn blocker_requires_graph(&self) -> bool {
        false
    }
    /// A bounded read of a declared external blocker condition. Implementations
    /// must distinguish ASK false from an unreadable or invalid response.
    fn blocker_query(
        &self,
        _query: &str,
        _graph: Option<&str>,
        _at: Option<u64>,
    ) -> Result<serde_json::Value> {
        Err(crate::error::SdError::refused(
            "this backend cannot read external blocker conditions",
        ))
    }

    /// Seeds carrying external-blocker metadata. Remote implementations use
    /// indexed discovery; the local/wasm default retains its complete snapshot.
    fn blocker_snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        let mut snapshot = self.snapshot(at)?;
        snapshot
            .seeds
            .retain(|_, seed| crate::blockers::has_metadata(seed));
        snapshot.comments.clear();
        Ok(snapshot)
    }

    /// Every seed and comment, as of transaction `at` (current state when
    /// `None`).
    fn snapshot(&self, at: Option<u64>) -> Result<Snapshot>;

    /// Write one crew message into its window graph. Idempotent across windows on
    /// the message id: an existing message is not rewritten. Returns whether
    /// it was written and the transaction. A backend without named graphs
    /// refuses rather than falling back to a seed.
    fn message_send(
        &mut self,
        _ctx: &Ctx,
        _window: &str,
        _message: &crate::message::Message,
        _source: &str,
    ) -> Result<(bool, u64)> {
        Err(crate::error::SdError::usage(
            "messages need a quipu store or server; this backend has no message graphs",
        ))
    }

    /// Send and return the verified original receipt, including on keyed retries.
    fn message_deliver(
        &mut self,
        ctx: &Ctx,
        window: &str,
        message: &crate::message::Message,
        source: &str,
    ) -> Result<(bool, u64, String, crate::message::Message)> {
        let (written, tx) = self.message_send(ctx, window, message, source)?;
        let (window, original) = self.message_receipt(&message.id)?.ok_or_else(|| {
            crate::error::SdError::new(
                crate::error::ErrorKind::Indeterminate,
                "message write has no verified delivery receipt",
            )
        })?;
        Ok((written, tx, window, original))
    }

    /// A bounded unread inbox with its full matching count. Coverage failures
    /// refuse the view; a page is never presented as a complete mailbox.
    fn message_inbox(
        &self,
        windows: &[String],
        recipient: &str,
        since: Option<&str>,
        limit: usize,
    ) -> Result<crate::message::Inbox> {
        crate::message::validate_inbox(windows, recipient, limit)?;
        let project = self
            .project_graph()
            .ok_or_else(|| crate::error::SdError::usage("inbox needs a project graph"))?;
        if windows
            .iter()
            .any(|w| !crate::message::is_window_of(project, w))
        {
            return Err(crate::error::SdError::usage(
                "inbox window is outside the project",
            ));
        }

        let mut messages = Vec::new();
        let unique: std::collections::BTreeSet<_> = windows.iter().collect();
        for window in unique {
            let listing = self.message_unread_listing_since(
                std::slice::from_ref(window),
                Some(recipient),
                since,
            )?;
            if !listing.warnings.is_empty() {
                return Err(crate::error::SdError::failed(listing.warnings.join("; ")));
            }
            messages.extend(listing.messages.into_iter().map(|m| (window.clone(), m)));
        }
        messages.sort_by(|a, b| (&a.1.sent_at, &a.1.id, &a.0).cmp(&(&b.1.sent_at, &b.1.id, &b.0)));
        let total = messages.len();
        messages.truncate(limit);
        Ok(crate::message::Inbox { messages, total })
    }

    /// Atomically mark a message only when it belongs to this recipient.
    /// Backends must implement the guard inside their write transaction.
    fn message_ack(
        &mut self,
        _ctx: &Ctx,
        _window: &str,
        _id: &str,
        _recipient: &str,
    ) -> Result<bool> {
        Err(crate::error::SdError::usage(
            "this backend has no atomic recipient ACK",
        ))
    }

    /// Resolve a delivery's immutable binding and original message. An unreadable,
    /// malformed or dangling binding is an error, never evidence of absence.
    fn message_receipt(&self, _id: &str) -> Result<Option<(String, crate::message::Message)>> {
        Err(crate::error::SdError::usage(
            "this backend has no message bindings",
        ))
    }

    /// Fetch only the named subject in one window. Neighbours must not affect
    /// this read; incomplete target coverage and malformed targets are errors.
    fn message_in_window(
        &self,
        _window: &str,
        _id: &str,
    ) -> Result<Option<crate::message::Message>> {
        Err(crate::error::SdError::usage(
            "this backend has no exact message lookup",
        ))
    }

    /// Bindings are authoritative. Legacy unbound messages are looked up by
    /// exact subject across the selected windows, refusing duplicate placement.
    fn message_lookup(
        &self,
        windows: &[String],
        id: &str,
    ) -> Result<Option<(String, crate::message::Message)>> {
        let suffix = id.strip_prefix("msg-").unwrap_or("");
        if suffix.len() != 20 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(crate::error::SdError::usage("invalid message id"));
        }
        if let Some((window, message)) = self.message_receipt(id)? {
            return Ok(windows.contains(&window).then_some((window, message)));
        }
        let mut found = None;
        let unique: std::collections::BTreeSet<_> = windows.iter().collect();
        for window in unique {
            if let Some(message) = self.message_in_window(window, id)? {
                if found.is_some() {
                    return Err(crate::error::SdError::failed(format!(
                        "ambiguous message {id} in selected windows"
                    )));
                }
                found = Some((window.clone(), message));
            }
        }
        Ok(found)
    }

    /// Mark one message read (append `schema:dateRead` once; a message already
    /// read keeps its first mark). Returns whether a mark was written.
    fn message_mark_read(&mut self, _ctx: &Ctx, _window: &str, _id: &str) -> Result<bool> {
        Err(crate::error::SdError::usage(
            "messages need a quipu store or server; this backend has no message graphs",
        ))
    }

    /// Every registered local, unfrozen message window. Refuse unknown coverage.
    fn message_windows(&self) -> Result<Vec<String>> {
        Err(crate::error::SdError::usage(
            "this backend cannot enumerate live message windows",
        ))
    }

    /// Messages in the named windows, for one recipient or all. A window that
    /// does not exist holds no messages; an unreadable one is an error.
    fn messages(
        &self,
        _windows: &[String],
        _recipient: Option<&str>,
    ) -> Result<Vec<crate::message::Message>> {
        Err(crate::error::SdError::usage(
            "messages need a quipu store or server; this backend has no message graphs",
        ))
    }

    /// A mailbox listing that reports malformed records without hiding good
    /// messages. Coverage and transport failures must still fail the read.
    fn message_listing(
        &self,
        windows: &[String],
        recipient: Option<&str>,
    ) -> Result<crate::message::Listing> {
        Ok(crate::message::Listing {
            messages: self.messages(windows, recipient)?,
            warnings: Vec::new(),
        })
    }

    /// A mailbox listing without messages sent before `since` (the TTL
    /// cutoff). The default lists, then drops expired messages; a remote
    /// backend pushes the cutoff into its query so expired rows never leave
    /// the server. `since: None` is exactly [`Backend::message_listing`].
    fn message_listing_since(
        &self,
        windows: &[String],
        recipient: Option<&str>,
        since: Option<&str>,
    ) -> Result<crate::message::Listing> {
        let mut listing = self.message_listing(windows, recipient)?;
        if let Some(cutoff) = since {
            listing
                .messages
                .retain(|m| !crate::message::is_expired(m, cutoff));
        }
        Ok(listing)
    }

    /// [`Backend::message_listing_since`] restricted to unread messages. The
    /// default lists, then drops read messages; a remote backend pushes the
    /// read predicate into its query so read mail never leaves the server.
    fn message_unread_listing_since(
        &self,
        windows: &[String],
        recipient: Option<&str>,
        since: Option<&str>,
    ) -> Result<crate::message::Listing> {
        let mut listing = self.message_listing_since(windows, recipient, since)?;
        listing.messages.retain(|m| m.read_at.is_none());
        Ok(listing)
    }

    /// An indexed search page. The backend selects and counts matches before
    /// retrieving the full facts of just the requested page.
    fn search_page(
        &self,
        _req: &crate::engine::SearchReq,
    ) -> Result<Option<crate::engine::SearchPage>> {
        Ok(None)
    }

    /// An indexed listing, selecting a page before fetching full seed bodies.
    fn list_page(&self, _req: &crate::engine::ListReq) -> Result<Option<crate::engine::Page>> {
        Ok(None)
    }

    /// Whether the ledger answers and what is there, from existence checks
    /// that do not grow with the board. `None`: this backend has no cheaper
    /// answer than a snapshot (a local store), so the caller reads one.
    fn presence(&self) -> Result<Option<Presence>> {
        Ok(None)
    }

    /// Exact item count without requesting the expensive comment count.
    fn ledger_issue_count(&self) -> Result<(usize, u64)> {
        let snap = self.snapshot(None)?;
        Ok((snap.seeds.len(), snap.tx))
    }

    /// Ledger sizes without requiring a materialized ledger on indexed backends.
    fn ledger_counts(&self) -> Result<(usize, usize, u64)> {
        let snap = self.snapshot(None)?;
        Ok((snap.seeds.len(), snap.comments.len(), snap.tx))
    }

    /// Optional indexed count of rows hidden by the default kind filter.
    fn hidden_kind_count(&self, _req: &crate::engine::HiddenKindReq) -> Result<Option<usize>> {
        Ok(None)
    }

    /// An indexed aggregate, when available. `None` retains the local model.
    fn aggregate_count(
        &self,
        _req: &crate::engine::CountReq,
    ) -> Result<Option<crate::engine::Count>> {
        Ok(None)
    }

    /// Summary statistics without reading seed bodies or comment facts.
    fn aggregate_stats(
        &self,
        _ctx: &Ctx,
        _req: crate::engine::StatsReq,
    ) -> Result<Option<crate::engine::Stats>> {
        Ok(None)
    }

    /// Optional indexed label counts over effective seeds, including closed items.
    /// None preserves the local snapshot implementation; errors never fall back.
    fn indexed_label_counts(&self, _at: Option<u64>) -> Result<Option<Vec<(String, usize)>>> {
        Ok(None)
    }

    /// Current named items and their comments, for edits that need no graph-wide
    /// context. Backends without an indexed read retain the full-snapshot path.
    /// Graph-aware edits must load their complete validation context separately;
    /// this method alone cannot prove that a claim is unblocked or an edge acyclic.
    fn snapshot_items(&self, _ids: &[String]) -> Result<Snapshot> {
        self.snapshot(None)
    }

    /// Whether the scoped reads below are answered from an index, so a command
    /// that answers from a few items should ask for those rather than take a
    /// whole snapshot. `false` (the default) keeps every command on
    /// [`Backend::snapshot`]: a local store's snapshot is fast. A remote
    /// store's is not (a 28k-seed board: ~13 s), so it says `true`
    /// (aegis-aane52 S2).
    fn scoped_reads(&self) -> bool {
        false
    }

    /// The transaction every read of this backend is pinned to, if any. A
    /// pinned backend answers its scoped reads as of that transaction, so a
    /// read `--at` the same transaction can stay scoped instead of taking a
    /// whole [`Backend::snapshot`]. `None` (the default): reads are current.
    fn read_pin(&self) -> Option<u64> {
        None
    }

    /// The current state of the named seeds, WITHOUT the guarantee that
    /// their comments are included (a listing never prints them). Like every
    /// scoped read it may return more than asked (the default returns
    /// [`Backend::snapshot_items`]); callers only look up what they asked for.
    fn snapshot_seeds(&self, ids: &[String]) -> Result<Snapshot> {
        self.snapshot_items(ids)
    }

    /// The current state of the named seeds in the board ARCHIVE (aegis-n0wc.1),
    /// with their comments: closed seeds a board archive moved out of the live
    /// graph. Asked only for ids a live read did not find, so a read by exact id
    /// still finds an archived seed and an edge to one still has a status. The
    /// default (a backend with no archive) finds nothing. An error is an error,
    /// never "not archived".
    fn snapshot_archived(&self, _ids: &[String]) -> Result<Snapshot> {
        Ok(Snapshot::default())
    }

    /// Occupied child candidates, including archived and related identities.
    /// This is a planning read only. Commit still requires atomic absence.
    fn occupied_child_ids(&self, ids: &[String]) -> Result<BTreeSet<String>> {
        let live = self.snapshot_seeds(ids)?;
        let archived = self.snapshot_archived(ids)?;
        let mut taken = BTreeSet::new();
        for id in ids {
            if live.seeds.contains_key(id)
                || archived.seeds.contains_key(id)
                || self.id_reserved_elsewhere(id)?
            {
                taken.insert(id.clone());
            }
        }
        Ok(taken)
    }

    /// Whether an ID belongs to a related off-board graph. This reserves an
    /// identity without importing machine records into work views. Backends
    /// without such a layout have no additional reservations.
    fn id_reserved_elsewhere(&self, _id: &str) -> Result<bool> {
        Ok(false)
    }

    /// How many seeds the board archive holds (aegis-n0wc.1), or `None` when
    /// this backend has no archive or the count could not be read.
    fn archived_count(&self) -> Result<Option<usize>> {
        Ok(None)
    }

    /// On a routed (graph-set) project: admit owner-qualified history on this
    /// server and name the owner `{store_id, log_epoch}` its transactions are
    /// local to, or refuse. `None` means the project is not routed.
    fn routed_history_owner(&self) -> Result<Option<serde_json::Value>> {
        Ok(None)
    }

    /// Resolve a history search probe to its next committed source transaction.
    /// `None` is a proven upper bound, not a current-state snapshot. Legacy/local
    /// backends support arbitrary historical bounds; remote backends must resolve
    /// a real committed ID without scanning the transaction log or whole board.
    fn history_transaction_at_or_after(&self, probe: u64) -> Result<Option<u64>> {
        Ok(Some(probe))
    }

    /// One exact seed as of `at`, without comments or unrelated seeds.
    /// Local backends may retain their inexpensive complete snapshot. Remote
    /// implementations must scope every historical read as well as the current
    /// read; history must never hydrate the whole board before a refusal.
    fn snapshot_seed_at(&self, _id: &str, at: Option<u64>) -> Result<Snapshot> {
        self.snapshot(at)
    }

    /// One seed and all its comments at the same historical cut. The seed-only
    /// history seam stays independent of comment-family size. Local backends
    /// retain their complete snapshot; an implementation's seed-only seam
    /// cannot establish comment completeness.
    fn snapshot_seed_comments_at(&self, _id: &str, at: u64) -> Result<Snapshot> {
        self.snapshot(Some(at))
    }

    /// The current state of every seed that may match `q`: a SUPERSET of the
    /// seeds that do (the caller applies its exact filter again), never a
    /// subset. Comments are not guaranteed. The default is the whole
    /// snapshot, the largest superset.
    fn snapshot_where(&self, _q: &SeedQuery) -> Result<Snapshot> {
        self.snapshot(None)
    }

    /// [`Self::snapshot_where`] without the seeds' long text bodies
    /// (description, notes, design, acceptance criteria, bridge JSON), for a
    /// reader that decides on identity, title, status, type, labels and
    /// dates only: the duplicate intake gate (aegis-10m). Its seeds must
    /// never be written back. The default is the full read.
    fn snapshot_where_brief(&self, q: &SeedQuery) -> Result<Snapshot> {
        self.snapshot_where(q)
    }

    /// Current closed seeds at or after `since`, without unrelated bodies or
    /// comments on indexed backends. A superset is allowed: the engine reapplies
    /// both filters. Historical reads retain the ordinary pinned snapshot.
    fn snapshot_closed_since(&self, _since: Option<&str>) -> Result<Snapshot> {
        self.snapshot(None)
    }

    /// [`Backend::snapshot_closed_since`] for a best-effort reader such as
    /// duplicate hints (aegis-n0wc): `None` means the window held more than
    /// `cap` closed seeds and none was read, so the caller must treat that
    /// half as UNKNOWN. Backends that answer from a whole local snapshot are
    /// cheap at any size and never skip.
    fn snapshot_closed_since_capped(
        &self,
        since: Option<&str>,
        _cap: usize,
    ) -> Result<Option<Snapshot>> {
        self.snapshot_closed_since(since).map(Some)
    }

    /// The current state of every seed that declares a dependency of any type
    /// (blocks, parent-child, related, discovered-from, in-haul) on one of `ids`, so
    /// [`Snapshot::dependents`] answers for those ids from the result. A
    /// superset again; comments are not guaranteed. The default is the whole
    /// snapshot.
    fn snapshot_dependents(&self, _ids: &[String]) -> Result<Snapshot> {
        self.snapshot(None)
    }

    /// Every (member subject IRI, haul id) edge in the project graph on one of
    /// `hauls`, read without hydrating the members, so a caller can prove a
    /// hydrated membership complete. A partial answer is an error. The default
    /// refuses: a backend must never pass off an unproven set.
    fn haul_member_edges(
        &self,
        _hauls: &[String],
    ) -> Result<std::collections::BTreeSet<(String, String)>> {
        Err(crate::error::SdError::refused(
            "this store cannot prove haul membership complete",
        ))
    }

    /// Counts of incoming typed edges without hydrating their source bodies.
    fn dependent_counts(
        &self,
        _ids: &[String],
    ) -> Result<Option<std::collections::BTreeMap<String, usize>>> {
        Ok(None)
    }

    /// The subjects, in the project graph or its ephemeral graph, whose
    /// `schema:identifier` is `id`: how a scoped read that missed a seed at
    /// its canonical IRI ([`crate::vocab::item_iri`]) says where it is
    /// instead. The default answers nothing (a backend without scoped reads
    /// never needs it).
    fn subjects_of_id(&self, _id: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// The ids the ready definition ([`crate::vocab::ready_query`]) selects, as
    /// of `at`. Filters and the defer date are applied by the caller.
    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>>;

    /// Optional, bounded operator-link evidence for ordering `candidates`:
    /// every signalled item, and only the parent links the candidates reach
    /// ([`crate::directive_rank::Evidence::climb`]). An error is UNKNOWN and
    /// marks the page; `None` is a backend without such evidence.
    /// Historical reads must never call this current-state reader.
    fn directive_rank_evidence(
        &self,
        _candidates: &[crate::model::Seed],
    ) -> Result<Option<crate::directive_rank::Evidence>> {
        Ok(None)
    }

    /// The lane caps the project file sets (`[lanes]` in
    /// `.seeds/config.toml`), handed to the backend by the native layer
    /// (aegis-8dda.3). Empty = none set there.
    fn lane_cap_config(&self) -> crate::model::LaneCapSettings {
        Default::default()
    }

    /// The lane caps stored as `seeds:laneCap` facts on the project graph's
    /// board node ([`crate::vocab::board_iri`]). A failed read is an error,
    /// never an empty answer.
    fn lane_cap_graph(&self) -> Result<crate::model::LaneCapSettings> {
        Ok(Default::default())
    }

    /// Optional indexed readiness narrowed to a superset of this filter's matches.
    fn ready_ids_where(&self, _query: &SeedQuery) -> Result<Option<Vec<String>>> {
        Ok(None)
    }

    /// Apply a batch atomically, checking every [`SeedWrite::expected_revision`]
    /// first. Returns the transaction id, or the current head when the batch
    /// changed nothing.
    ///
    /// For a batch that creates seeds, a [`crate::error::ErrorKind::Conflict`]
    /// means the batch surely did not land: the caller takes another id. A
    /// backend that cannot tell answers
    /// [`crate::error::ErrorKind::Indeterminate`] instead.
    fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> Result<u64>;

    /// Atomically close one parent only if its direct children exactly match
    /// the supplied IDs and all are closed. A separate read cannot prove this.
    fn commit_if_closed_children(
        &mut self,
        _batch: &WriteBatch,
        _ctx: &Ctx,
        _children: &[String],
    ) -> Result<u64> {
        Err(crate::error::SdError::refused(
            "this backend cannot atomically guard child membership and status",
        ))
    }

    /// The attribution claims recorded on writes that produced a version of
    /// seed `id`, as `(revision, claims)` ([`crate::vocab::claims_query`]).
    fn claims_of(&self, id: &str) -> Result<Vec<(u64, Claims)>>;

    /// The largest write this backend accepts, in request bytes, or `None`
    /// when it has no limit (a local store). A write over the limit is
    /// refused before anything is sent, with a message starting
    /// [`TOO_LARGE`], so the caller knows nothing landed and can split it.
    fn max_write_bytes(&self) -> Option<usize> {
        None
    }

    /// The most guard clauses (`FILTER NOT EXISTS` and `UNION` branches, see
    /// [`crate::sync_batch::clause_count`]) one write may nest, or `None`
    /// when unlimited. Over it, the write is refused unsent like
    /// [`Backend::max_write_bytes`].
    fn max_write_clauses(&self) -> Option<usize> {
        None
    }

    /// Whether the project (or its ephemeral graph) holds ANY data in
    /// seeds' OLD vocabulary ([`crate::vocab::legacy_presence_query`]): a
    /// store this build would otherwise read as empty. One bounded existence
    /// check per graph, so every command can afford to ask. Fails closed: an
    /// answer that is not a clear yes or no is an error.
    fn legacy_present(&self) -> Result<bool> {
        Ok(false)
    }

    /// How many subjects hold the old vocabulary
    /// ([`crate::vocab::legacy_count_query`]). Exact and slower; `sd doctor`
    /// reports it.
    fn legacy_items(&self) -> Result<u64> {
        Ok(0)
    }
}

/// What [`Backend::presence`] found. Only `Seeds` and `Empty` say the graph
/// is a project's: the other three must never be reported as a healthy board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// The project graph or its ephemeral graph holds at least one seed.
    Seeds,
    /// The project graph holds facts, but neither graph holds a seed.
    NoSeeds,
    /// Neither holds a seed, the project graph holds no facts, and the server
    /// lists it.
    Empty,
    /// As `Empty`, but the server does not list the project graph.
    Missing,
    /// As `Empty`, but the server's graph list could not be read.
    Unlisted,
}

/// The old-vocabulary count from the rows of
/// [`crate::vocab::legacy_count_query`] on `graph`. Fails CLOSED: anything but
/// exactly one row with one non-negative integer `n` (no row, several rows, a
/// missing or non-numeric count) is an error, never a clean zero, because a
/// zero read from a broken answer is the silent-empty failure this check
/// exists to prevent.
pub fn legacy_count(graph: &str, rows: &[Option<&Obj>]) -> Result<u64> {
    let bad = |why: &str| {
        crate::error::SdError::failed(format!(
            "the old-vocabulary check on graph {graph} could not be completed: {why}"
        ))
    };
    let [only] = rows else {
        return Err(bad(&format!("expected one count row, got {}", rows.len())));
    };
    match only {
        Some(Obj::Int(n)) => u64::try_from(*n).map_err(|_| bad(&format!("negative count {n}"))),
        Some(Obj::Str(s) | Obj::Typed { lexical: s, .. }) => s
            .parse()
            .map_err(|_| bad(&format!("the count {s:?} is not a number"))),
        Some(other) => Err(bad(&format!("the count is not a literal: {other:?}"))),
        None => Err(bad("the answer has no count")),
    }
}

/// How a refusal for exceeding [`Backend::max_write_bytes`] begins. The kind
/// is [`crate::error::ErrorKind::Refused`]: the write was never sent.
pub const TOO_LARGE: &str = "write too large for the server";

/// Whether `e` is a [`TOO_LARGE`] refusal: definite, nothing was written.
pub fn is_too_large(e: &crate::error::SdError) -> bool {
    e.kind == crate::error::ErrorKind::Refused && e.message.starts_with(TOO_LARGE)
}

/// Rows of [`crate::vocab::claims_query`] for seed `id` as `(revision,
/// claims)`, by revision.
pub fn claims_rows(
    id: &str,
    rows: Vec<std::collections::BTreeMap<String, Obj>>,
) -> Vec<(u64, Claims)> {
    let get = |r: &std::collections::BTreeMap<String, Obj>, k: &str| match r.get(k) {
        Some(Obj::Str(v)) => Some(v.clone()),
        _ => None,
    };
    let mut out: Vec<(u64, Claims)> = rows
        .iter()
        .filter_map(|r| {
            let rev = get(r, "version")?
                .strip_prefix(&format!("{id}@"))?
                .parse()
                .ok()?;
            Some((
                rev,
                Claims {
                    agent_name: get(r, "agent"),
                    harness: get(r, "harness"),
                    model: get(r, "model"),
                    session: get(r, "session"),
                },
            ))
        })
        .collect();
    out.sort_by_key(|a| a.0);
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // seeds#96 follow-up (sattler): the old-vocabulary count fails CLOSED.
    // Reading any of these as 0 would report a broken answer as a clean,
    // new-vocabulary ledger.
    #[test]
    fn the_old_vocabulary_count_fails_closed() {
        let g = "urn:g";
        let int = |n| Obj::Int(n);
        let s = |v: &str| Obj::Str(v.into());
        assert_eq!(legacy_count(g, &[Some(&int(0))]).unwrap(), 0);
        assert_eq!(legacy_count(g, &[Some(&int(3))]).unwrap(), 3);
        assert_eq!(legacy_count(g, &[Some(&s("2"))]).unwrap(), 2);
        let typed = Obj::Typed {
            lexical: "4".into(),
            datatype: crate::model::XSD_INTEGER.into(),
        };
        assert_eq!(legacy_count(g, &[Some(&typed)]).unwrap(), 4);
        let iri = Obj::Iri("urn:x".into());
        for (what, rows) in [
            ("no row", vec![]),
            ("no count in the row", vec![None]),
            ("two rows", vec![Some(&int(0)), Some(&int(0))]),
            ("a negative count", vec![Some(&int(-1))]),
            ("a non-numeric count", vec![Some(&s("lots"))]),
            ("an empty count", vec![Some(&s(""))]),
            ("an IRI for a count", vec![Some(&iri)]),
        ] {
            let e = legacy_count(g, &rows).expect_err(what);
            assert!(
                e.message.contains("could not be completed") && e.message.contains(g),
                "{what}: {}",
                e.message
            );
        }
    }
}
