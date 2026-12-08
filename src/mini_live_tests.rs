#![allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::ptr_arg,
    clippy::type_complexity,
    clippy::cloned_ref_to_slice_refs
)]
use super::*;
use crate::engine::{CreateReq, UpdateReq};
use crate::quipu_backend::QuipuBackend;
use quipu::Store;
use std::collections::HashMap;
use std::path::PathBuf;

const G: &str = "urn:live:project";
const LABEL: &str = "agent-a@urn:fixture:mini";

fn ctx(actor: &str, now: &str) -> Ctx {
    Ctx {
        now: now.into(),
        actor: actor.into(),
        prefix: "live".into(),
        claims: Default::default(),
    }
}

fn open(path: &PathBuf) -> QuipuBackend {
    QuipuBackend::writable(Store::open(path.to_str().unwrap()).unwrap(), G).unwrap()
}

fn head(path: &PathBuf) -> i64 {
    Store::open_read_only(path.to_str().unwrap())
        .unwrap()
        .latest_tx_id()
        .unwrap()
}

fn seed(path: &PathBuf, id: &str) -> Seed {
    open(path).snapshot(None).unwrap().get(id).unwrap().clone()
}

/// A home file and per-agent local files that can be reopened (the close
/// flow drops every handle before a merge).
struct Fx {
    _dir: tempfile::TempDir,
    home: PathBuf,
    id: String,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home.db");
        let mut b = open(&home);
        let (s, _) = engine::create(
            &mut b,
            &ctx("fixture", "2026-01-01T00:00:00Z"),
            &CreateReq {
                title: "Z".into(),
                ..Default::default()
            },
        )
        .unwrap();
        Self {
            _dir: dir,
            home,
            id: s.id,
        }
    }
    /// A local copy of home, as a registration would cut it.
    fn local(&self, name: &str) -> PathBuf {
        let path = self._dir.path().join(format!("{name}.db"));
        let home = open(&self.home);
        let mut local = open(&path);
        let ids = [self.id.clone()].into_iter().collect();
        mirror(
            &mut local,
            &home,
            &ids,
            &BTreeSet::new(),
            &ctx("fixture", "2026-01-01T00:00:00Z"),
            "fixture",
        )
        .unwrap();
        path
    }
    fn stores(&self, local: &PathBuf) -> Paths {
        Paths {
            home: self.home.clone(),
            local: local.clone(),
        }
    }
}

struct Paths {
    home: PathBuf,
    local: PathBuf,
}
impl LiveStores for Paths {
    fn home(&mut self) -> Result<Box<dyn Backend>> {
        Ok(Box::new(open(&self.home)))
    }
    fn local(&mut self) -> Result<Box<dyn Backend>> {
        Ok(Box::new(open(&self.local)))
    }
}

/// Run one update through the router at home, then mirror it.
fn live_update(fx: &Fx, local: &PathBuf, actor: &str, now: &str, req: &UpdateReq) -> Result<u64> {
    let c = ctx(actor, now);
    let mut home = open(&fx.home);
    let writes = {
        let mut router = LiveRouter::new(&mut home, LABEL);
        engine::update(&mut router, &c, &[fx.id.clone()], req)?;
        router.home_writes
    };
    let narrative = writes
        .iter()
        .flat_map(|w| w.narrative_written.iter().cloned())
        .collect();
    let mut l = open(local);
    mirror(
        &mut l,
        &home,
        &touched_ids(&writes),
        &narrative,
        &c,
        "seeds:live-mirror",
    )?;
    Ok(writes.last().unwrap().tx)
}

fn claim() -> UpdateReq {
    UpdateReq {
        claim: true,
        ..Default::default()
    }
}

// ---------------------------------------------------------------- classifier

fn classify_one(before: Option<&Seed>, batch: &WriteBatch) -> WriteClass {
    classify(batch, &mut |_| Ok(before.cloned())).unwrap()
}

fn edit(before: &Seed, change: impl FnOnce(&mut Seed)) -> WriteBatch {
    let mut after = before.clone();
    change(&mut after);
    after.revision += 1;
    after.updated_at = "2026-02-02T00:00:00Z".into();
    WriteBatch {
        seeds: vec![SeedWrite {
            seed: after,
            expected_revision: Some(before.revision),
        }],
        ..WriteBatch::default()
    }
}

fn base_seed() -> Seed {
    Seed {
        id: "live-1".into(),
        title: "t".into(),
        status: "open".into(),
        issue_type: "task".into(),
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: "2026-01-01T00:00:00Z".into(),
        revision: 1,
        ..Seed::default()
    }
}

#[test]
fn notes_and_plain_comments_are_the_whole_narrative_allowlist() {
    let s = base_seed();
    assert_eq!(
        classify_one(Some(&s), &edit(&s, |x| x.notes = Some("progress".into()))),
        WriteClass::Narrative
    );
    let comment = |text: &str| WriteBatch {
        comments: vec![Comment {
            seed: s.id.clone(),
            index: 1,
            author: "a".into(),
            text: text.into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            extra: Default::default(),
        }],
        ..WriteBatch::default()
    };
    assert_eq!(
        classify_one(Some(&s), &comment("built the parser")),
        WriteClass::Narrative
    );
    for asks in [
        "does this block release?",
        "@reviewer please look",
        "cc (@ops)",
    ] {
        assert_eq!(
            classify_one(Some(&s), &comment(asks)),
            WriteClass::Actionable,
            "{asks}"
        );
    }
    assert_eq!(
        classify_one(Some(&s), &comment("mail me at a@b.example")),
        WriteClass::Narrative
    );
}

#[test]
fn every_other_field_is_actionable() {
    let s = base_seed();
    let one = |v: &str| [v.to_string()].into_iter().collect::<BTreeSet<_>>();
    let cases: Vec<(&str, Box<dyn Fn(&mut Seed)>)> = vec![
        ("assignee", Box::new(|x| x.assignee = Some("a".into()))),
        ("status", Box::new(|x| x.status = "in_progress".into())),
        ("close", Box::new(|x| x.status = "closed".into())),
        ("priority", Box::new(|x| x.priority = 4)),
        ("rank", Box::new(|x| x.rank = Some("1".into()))),
        ("due", Box::new(|x| x.due_at = Some("2026-03-01".into()))),
        (
            "defer",
            Box::new(|x| x.defer_until = Some("2026-03-01".into())),
        ),
        ("lane", Box::new(|x| x.lane = Some("now".into()))),
        ("owner", Box::new(|x| x.owner = Some("o".into()))),
        ("blocker", Box::new(move |x| x.blocked_on = one("live-2"))),
        (
            "label",
            Box::new(|x| {
                x.labels.insert("hold".into());
            }),
        ),
        (
            "description",
            Box::new(|x| x.description = Some("d".into())),
        ),
        ("title", Box::new(|x| x.title = "u".into())),
        ("ephemeral", Box::new(|x| x.ephemeral = true)),
        (
            "unmodelled",
            Box::new(|x| {
                x.extra
                    .insert(("urn:x:p".into(), crate::model::Obj::Str("v".into())));
            }),
        ),
    ];
    for (name, change) in cases {
        let batch = edit(&s, |x| change(x));
        assert_eq!(
            classify_one(Some(&s), &batch),
            WriteClass::Actionable,
            "{name}"
        );
        // A narrative edit alongside does not soften it.
        let batch = edit(&s, |x| {
            change(x);
            x.notes = Some("n".into());
        });
        assert_eq!(
            classify_one(Some(&s), &batch),
            WriteClass::Actionable,
            "{name}+notes"
        );
    }
    // New seeds and deletions are actionable.
    let new = WriteBatch {
        seeds: vec![SeedWrite {
            seed: s.clone(),
            expected_revision: None,
        }],
        ..WriteBatch::default()
    };
    assert_eq!(classify_one(None, &new), WriteClass::Actionable);
    let delete = WriteBatch {
        delete_seeds: vec![(s.id.clone(), 1)],
        ..WriteBatch::default()
    };
    assert_eq!(classify_one(Some(&s), &delete), WriteClass::Actionable);
    let uncomment = WriteBatch {
        delete_comments: vec![(s.id.clone(), 1)],
        ..WriteBatch::default()
    };
    assert_eq!(classify_one(Some(&s), &uncomment), WriteClass::Actionable);
}

#[test]
fn overlay_covers_exactly_the_narrative_predicates() {
    let a = base_seed();
    let mut b = Seed::maximal();
    b.id = a.id.clone();
    let mut x = a.clone();
    overlay_narrative(&mut x, &b);
    let expected: BTreeSet<String> = narrative_predicates().into_iter().collect();
    assert_eq!(changed_predicates(&a, &x), expected);
}

// ---------------------------------------------------------------- routing

#[test]
fn narrative_update_writes_nothing_at_home() {
    let fx = Fx::new();
    let local = fx.local("a");
    let before = head(&fx.home);
    let err = live_update(
        &fx,
        &local,
        "a",
        "2026-01-02T00:00:00Z",
        &UpdateReq {
            notes: Some("progress".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(is_narrative_signal(&err), "{err:?}");
    assert_eq!(head(&fx.home), before);
}

#[test]
fn second_claim_refuses_at_home_with_zero_home_writes() {
    let fx = Fx::new();
    let (la, lb) = (fx.local("a"), fx.local("b"));
    live_update(&fx, &la, "a", "2026-01-02T00:00:00Z", &claim()).unwrap();
    let home_seed = seed(&fx.home, &fx.id);
    assert_eq!(home_seed.assignee.as_deref(), Some("a"));
    assert_eq!(home_seed.status, "in_progress");
    // The claimant's mini follows home, revision and time included.
    assert_eq!(seed(&la, &fx.id), home_seed);
    // b's mini still shows the item unclaimed: that cut is not evidence.
    assert_eq!(seed(&lb, &fx.id).assignee, None);
    let before = head(&fx.home);
    let err = live_update(&fx, &lb, "b", "2026-01-02T00:00:01Z", &claim()).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict, "{err:?}");
    assert_eq!(head(&fx.home), before, "the loser wrote at home");
    assert_eq!(seed(&lb, &fx.id).assignee, None, "the loser's mini changed");
}

#[test]
fn a_write_built_from_a_stale_revision_refuses_before_any_home_write() {
    let fx = Fx::new();
    let la = fx.local("a");
    // b read revision 1; a claims first.
    let stale = seed(&fx.home, &fx.id);
    live_update(&fx, &la, "a", "2026-01-02T00:00:00Z", &claim()).unwrap();
    let before = head(&fx.home);
    let mut home = open(&fx.home);
    let mut router = LiveRouter::new(&mut home, LABEL);
    let batch = edit(&stale, |x| {
        x.assignee = Some("b".into());
        x.status = "in_progress".into();
    });
    let err = router
        .commit(&batch, &ctx("b", "2026-01-02T00:00:01Z"))
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    assert!(router.home_writes.is_empty());
    drop(home);
    assert_eq!(head(&fx.home), before);
}

#[test]
fn home_writes_name_the_mini() {
    let fx = Fx::new();
    let la = fx.local("a");
    let tx = live_update(&fx, &la, "a", "2026-01-02T00:00:00Z", &claim()).unwrap();
    assert!(home_claim_sources(&fx.home, &fx.id)
        .iter()
        .any(|(t, s)| *t <= tx as i64 && s.ends_with(&format!(";live-mini={LABEL}"))));
}

/// (transaction, source) of every provenance record that wrote `id`.
fn home_claim_sources(home: &PathBuf, id: &str) -> Vec<(i64, String)> {
    let store = Store::open_read_only(home.to_str().unwrap()).unwrap();
    let pg = store
        .committed_graph_id(&crate::vocab::provenance_graph(G))
        .unwrap()
        .unwrap();
    let facts = store
        .facts_as_of_in_graph(
            &quipu::store::AsOf {
                tx: None,
                valid_at: None,
            },
            pg,
        )
        .unwrap();
    let item = store.lookup(&crate::vocab::item_iri(id)).unwrap().unwrap();
    let wrote = crate::vocab::seeds("wrote");
    let source = crate::vocab::seeds("source");
    let writers: BTreeSet<i64> = facts
        .iter()
        .filter(|f| {
            store.resolve(f.attribute).unwrap() == wrote
                && f.value == quipu::types::Value::Ref(item)
        })
        .map(|f| f.entity)
        .collect();
    facts
        .iter()
        .filter(|f| writers.contains(&f.entity) && store.resolve(f.attribute).unwrap() == source)
        .map(|f| match &f.value {
            quipu::types::Value::Str(s) => (f.tx, s.clone()),
            v => panic!("{v:?}"),
        })
        .collect()
}

// ---------------------------------------------------------------- close

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ok,
    Held,
    /// The merge is admitted but the reply never arrives.
    LostApplied,
    /// The reply is lost and nothing was admitted.
    LostNothing,
    /// The process dies before submitting.
    Crash,
}

/// Simulates the home merge process: carries local narrative (notes and
/// comments home lacks) into home, and keeps receipts by incoming head.
struct FakeMerge {
    paths: (PathBuf, PathBuf),
    id: String,
    mode: Mode,
    merges: usize,
    receipts: HashMap<String, MergeReceipt>,
    /// Home status of the item at each merge: never closed.
    seen_status: Vec<String>,
}
impl FakeMerge {
    fn new(fx: &Fx, local: &PathBuf, mode: Mode) -> Self {
        Self {
            paths: (fx.home.clone(), local.clone()),
            id: fx.id.clone(),
            mode,
            merges: 0,
            receipts: HashMap::new(),
            seen_status: Vec::new(),
        }
    }
    fn apply(&mut self) -> MergeReceipt {
        let incoming = self.head_now();
        let mut home = open(&self.paths.0);
        let local = open(&self.paths.1);
        let l = local.snapshot(None).unwrap();
        let h = home.snapshot(None).unwrap();
        let mut batch = WriteBatch {
            source: "fake-merge".into(),
            ..WriteBatch::default()
        };
        let hs = h.get(&self.id).unwrap();
        let ls = l.get(&self.id).unwrap();
        self.seen_status.push(hs.status.clone());
        // The rebase made revision and time identical; only narrative moves.
        assert_eq!((hs.revision, &hs.updated_at), (ls.revision, &ls.updated_at));
        if hs.notes != ls.notes {
            let mut s = hs.clone();
            s.notes.clone_from(&ls.notes);
            batch.seeds.push(SeedWrite {
                seed: s,
                expected_revision: Some(hs.revision),
            });
        }
        for c in l.comments_on(&self.id) {
            if !h.comments_on(&self.id).iter().any(|x| x.index == c.index) {
                batch.comments.push(c.clone());
            }
        }
        if !batch.is_empty() {
            home.commit(&batch, &ctx("owner", "2026-01-03T00:00:00Z"))
                .unwrap();
        }
        let r = MergeReceipt {
            merge_id: format!("sha256:merge-{}", self.receipts.len() + 1),
            incoming: incoming.clone(),
            held: 0,
        };
        self.receipts.insert(incoming, r.clone());
        r
    }
    fn head_now(&self) -> String {
        format!("urn:fixture:mini@urn:fixture:epoch#{}", head(&self.paths.1))
    }
}
impl MergeBack for FakeMerge {
    fn head(&mut self) -> Result<String> {
        Ok(self.head_now())
    }
    fn merge(&mut self) -> Result<MergeReply> {
        self.merges += 1;
        match self.mode {
            Mode::Ok => Ok(MergeReply::Applied(self.apply())),
            Mode::Held => Ok(MergeReply::Held(serde_json::json!({"outcome":"HELD"}))),
            Mode::LostApplied => {
                self.apply();
                Ok(MergeReply::Lost("reply truncated".into()))
            }
            Mode::LostNothing => Ok(MergeReply::Lost("reply truncated".into())),
            Mode::Crash => Err(SdError::failed("killed before submitting")),
        }
    }
    fn receipt(&mut self, incoming: &str) -> Result<Option<MergeReceipt>> {
        Ok(self.receipts.get(incoming).cloned())
    }
}

/// a claims at home, then writes narrative locally (notes and a comment).
fn claimed_with_narrative(fx: &Fx) -> PathBuf {
    let la = fx.local("a");
    live_update(fx, &la, "a", "2026-01-02T00:00:00Z", &claim()).unwrap();
    let c = ctx("a", "2026-01-02T00:00:05Z");
    let mut l = open(&la);
    engine::update(
        &mut l,
        &c,
        &[fx.id.clone()],
        &UpdateReq {
            notes: Some("halfway".into()),
            ..Default::default()
        },
    )
    .unwrap();
    engine::comment_add(&mut l, &c, &fx.id, "parser landed", None).unwrap();
    la
}

fn close_req(fx: &Fx) -> LiveCloseReq {
    LiveCloseReq {
        id: fx.id.clone(),
        reason: Some("shipped".into()),
        mini_label: LABEL.into(),
        ..Default::default()
    }
}

#[test]
fn close_merges_first_then_closes_at_home_citing_the_receipt() {
    let fx = Fx::new();
    let la = claimed_with_narrative(&fx);
    let mut merger = FakeMerge::new(&fx, &la, Mode::Ok);
    let report = close_live(
        &mut fx.stores(&la),
        &mut merger,
        &ctx("a", "2026-01-04T00:00:00Z"),
        &close_req(&fx),
    )
    .unwrap();
    assert_eq!(merger.merges, 1);
    assert_eq!(merger.seen_status, vec!["in_progress".to_string()]);
    let home = seed(&fx.home, &fx.id);
    assert_eq!(home.status, "closed");
    assert_eq!(home.notes.as_deref(), Some("halfway"));
    let reason = home.close_reason.unwrap();
    assert!(
        reason.starts_with("shipped; mini merge receipt sha256:merge-1"),
        "{reason}"
    );
    assert!(reason.contains(&report.receipt.incoming));
    assert!(!report.receipt_read_back);
    // The mini follows home after the close.
    assert_eq!(seed(&la, &fx.id).status, "closed");
    assert_eq!(seed(&la, &fx.id).revision, seed(&fx.home, &fx.id).revision);
    let comments = open(&fx.home)
        .snapshot(None)
        .unwrap()
        .comments_on(&fx.id)
        .iter()
        .map(|c| c.text.clone())
        .collect::<Vec<_>>();
    assert_eq!(comments, vec!["parser landed"]);
}

#[test]
fn held_merge_keeps_the_item_in_progress_and_reports_the_hold() {
    let fx = Fx::new();
    let la = claimed_with_narrative(&fx);
    let before = head(&fx.home);
    let mut merger = FakeMerge::new(&fx, &la, Mode::Held);
    let err = close_live(
        &mut fx.stores(&la),
        &mut merger,
        &ctx("a", "2026-01-04T00:00:00Z"),
        &close_req(&fx),
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    assert!(err.message.contains("held"), "{}", err.message);
    assert_eq!(err.details.unwrap()["merge"]["outcome"], "HELD");
    assert_eq!(head(&fx.home), before);
    let home = seed(&fx.home, &fx.id);
    assert_eq!(
        (home.status.as_str(), home.assignee.as_deref()),
        ("in_progress", Some("a"))
    );
}

#[test]
fn lost_reply_is_reconciled_by_reading_the_receipt_back_never_by_resending() {
    let fx = Fx::new();
    let la = claimed_with_narrative(&fx);
    let mut merger = FakeMerge::new(&fx, &la, Mode::LostApplied);
    let report = close_live(
        &mut fx.stores(&la),
        &mut merger,
        &ctx("a", "2026-01-04T00:00:00Z"),
        &close_req(&fx),
    )
    .unwrap();
    assert_eq!(merger.merges, 1);
    assert!(report.receipt_read_back);
    assert_eq!(seed(&fx.home, &fx.id).status, "closed");

    let fx = Fx::new();
    let la = claimed_with_narrative(&fx);
    let before = head(&fx.home);
    let mut merger = FakeMerge::new(&fx, &la, Mode::LostNothing);
    let err = close_live(
        &mut fx.stores(&la),
        &mut merger,
        &ctx("a", "2026-01-04T00:00:00Z"),
        &close_req(&fx),
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Indeterminate);
    assert_eq!(merger.merges, 1, "a lost reply was resent");
    assert_eq!(head(&fx.home), before);
}

#[test]
fn crash_between_local_close_and_merge_leaves_proposal_and_named_home_claim() {
    let fx = Fx::new();
    let la = claimed_with_narrative(&fx);
    let mut merger = FakeMerge::new(&fx, &la, Mode::Crash);
    close_live(
        &mut fx.stores(&la),
        &mut merger,
        &ctx("a", "2026-01-04T00:00:00Z"),
        &close_req(&fx),
    )
    .unwrap_err();
    // The proposal is in the local file only.
    let local = open(&la).snapshot(None).unwrap();
    assert_eq!(local.get(&fx.id).unwrap().notes.as_deref(), Some("halfway"));
    assert!(local
        .comments_on(&fx.id)
        .iter()
        .any(|c| c.text == "parser landed"));
    let home = seed(&fx.home, &fx.id);
    assert_eq!(home.notes, None);
    assert_eq!(
        (home.status.as_str(), home.assignee.as_deref()),
        ("in_progress", Some("a"))
    );
    assert!(home_claim_sources(&fx.home, &fx.id)
        .iter()
        .any(|(_, s)| s.contains(&format!("live-mini={LABEL}"))));
    // Rerunning finishes the close.
    merger.mode = Mode::Ok;
    close_live(
        &mut fx.stores(&la),
        &mut merger,
        &ctx("a", "2026-01-04T00:00:09Z"),
        &close_req(&fx),
    )
    .unwrap();
    let home = seed(&fx.home, &fx.id);
    assert_eq!(
        (home.status.as_str(), home.notes.as_deref()),
        ("closed", Some("halfway"))
    );
}

#[test]
fn rerun_after_merge_reuses_the_receipt_without_merging_again() {
    let fx = Fx::new();
    let la = claimed_with_narrative(&fx);
    let mut merger = FakeMerge::new(&fx, &la, Mode::Ok);
    // A first run merged, then died before the home close: emulate it by
    // running the local close and merge only.
    {
        let mut stores = fx.stores(&la);
        let home = stores.home().unwrap();
        let mut local = stores.local().unwrap();
        let c = ctx("a", "2026-01-04T00:00:00Z");
        rebase_onto_home(&mut *local, &*home, &c).unwrap();
    }
    merger.merge().unwrap();
    assert_eq!(merger.merges, 1);
    let report = close_live(
        &mut fx.stores(&la),
        &mut merger,
        &ctx("a", "2026-01-04T00:00:09Z"),
        &close_req(&fx),
    )
    .unwrap();
    assert_eq!(merger.merges, 1, "an admitted head was merged again");
    assert!(report.receipt_read_back);
    assert_eq!(seed(&fx.home, &fx.id).status, "closed");
}

#[test]
fn close_refuses_an_item_another_agent_holds_before_merging() {
    let fx = Fx::new();
    let (la, lb) = (fx.local("a"), fx.local("b"));
    live_update(&fx, &la, "a", "2026-01-02T00:00:00Z", &claim()).unwrap();
    let before = head(&fx.home);
    let mut merger = FakeMerge::new(&fx, &lb, Mode::Ok);
    let err = close_live(
        &mut fx.stores(&lb),
        &mut merger,
        &ctx("b", "2026-01-04T00:00:00Z"),
        &close_req(&fx),
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Conflict);
    assert_eq!(merger.merges, 0);
    assert_eq!(head(&fx.home), before);
}
