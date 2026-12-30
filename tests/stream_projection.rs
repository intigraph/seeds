//! Actual shared producer -> shared applier -> Seeds reads, no live endpoint.
#![cfg(feature = "native")]
#![allow(clippy::unwrap_used)]
#![allow(clippy::disallowed_methods)]

use quipu::applier::Outcome;
use quipu::asof_share::{self, Limits, Request};
use quipu::replicate_source::{Frame, Session, StreamRequest};
use quipu::replicate_wire::event;
use quipu::signing::SigningIdentity;
use ring::signature::Ed25519KeyPair;
use seeds::backend::{Backend, Ctx};
use seeds::engine::{self, CreateReq, ListReq, ReadyReq, UpdateReq};
use seeds::native::stream_projection::StreamBoard;
use seeds::projection::SourceBinding;
use seeds::quipu_backend::QuipuBackend;
use seeds::vocab;
use std::sync::Arc;

const GRAPH: &str = "urn:test:push-board";
fn ctx() -> Ctx {
    Ctx {
        now: "2026-10-25T00:00:00Z".into(),
        actor: "fixture".into(),
        prefix: "sd".into(),
        claims: Default::default(),
    }
}
struct Tree {
    source: QuipuBackend,
    replica: StreamBoard,
    session: Session,
    id: String,
    key: Arc<SigningIdentity>,
    manifest: quipu::asof_share::Manifest,
    binding: SourceBinding,
    public: String,
}
impl Tree {
    fn new() -> Self {
        let mut source = QuipuBackend::in_memory(GRAPH).unwrap();
        source
            .store()
            .graph_create(&vocab::ephemeral_graph(GRAPH))
            .unwrap();
        let id = engine::create(
            &mut source,
            &ctx(),
            &CreateReq {
                title: "before".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .0
        .id;
        let spool = tempfile::tempdir().unwrap();
        let mut graphs = vec![GRAPH.into(), vocab::ephemeral_graph(GRAPH)];
        graphs.sort();
        let request = Request {
            destination: quipu::share_scrub::ShareDestination::Outward,
            graphs: graphs.clone(),
            context_graphs: vec![],
            tx: None,
            expected_store_id: source.store().store_id().unwrap(),
        };
        let cut =
            asof_share::cut(source.store(), &request, spool.path(), &Limits::default()).unwrap();
        let records: Vec<serde_json::Value> = std::fs::read_to_string(&cut.spool)
            .unwrap()
            .lines()
            .flat_map(|line| {
                let v: serde_json::Value = serde_json::from_str(line).unwrap();
                v["records"].as_array().unwrap().clone()
            })
            .collect();
        let binding = SourceBinding {
            store_id: cut.manifest.source.store_id.clone(),
            log_epoch: cut.manifest.source.log_epoch.clone(),
            scope_digest: cut.manifest.scope_digest.clone(),
            policy_digest: cut.manifest.policy_digest.clone(),
        };
        let doc = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(doc.as_ref()).unwrap();
        let public = quipu::signing::public_key_hex(&kp);
        let key = Arc::new(SigningIdentity::new(kp, "fixture"));
        let mut replica =
            StreamBoard::empty(GRAPH, cut.manifest.clone(), &binding, &public).unwrap();
        assert!(replica.list(&ListReq::default(), 0, 5000).is_err());
        let signature = quipu::replica_manifest::sign_manifest(&cut.manifest, &key).unwrap();
        let data = serde_json::json!({"manifest":cut.manifest,"records":records,
            "manifest_signature":signature})
        .to_string();
        assert!(matches!(
            replica.apply_frame("quipu.asof", &data, 0).unwrap(),
            Outcome::Bootstrapped { .. }
        ));
        assert!(replica.list(&ListReq::default(), 0, 5000).is_err());
        let req = StreamRequest {
            graphs,
            context_graphs: vec![],
            since: cut.manifest.watermark_tx,
            expected_store_id: binding.store_id.clone(),
        };
        let (session, open) =
            Session::open(source.store(), &req, "fixture-session".into(), key.clone()).unwrap();
        assert!(matches!(
            replica.apply_frame(open.event, &open.data, 1).unwrap(),
            Outcome::SessionOpened { .. }
        ));
        Self {
            source,
            replica,
            session,
            id,
            key,
            manifest: cut.manifest,
            binding,
            public,
        }
    }
    fn feed(&mut self, frames: Vec<Frame>, now: u64) {
        for f in frames {
            self.replica.apply_frame(f.event, &f.data, now).unwrap();
        }
    }
    fn prove(&mut self, nonce: u8, sent: u64, received: u64) {
        self.replica.challenge([nonce; 16], sent).unwrap();
        let (frames, answered) = self
            .session
            .poll(self.source.store(), 100, Some([nonce; 16]))
            .unwrap();
        assert!(answered);
        self.feed(frames, received);
    }
}

#[test]
fn signed_changes_reach_board_plate_and_ready_without_remote_reads() {
    let mut t = Tree::new();
    let heartbeat = t.session.heartbeat();
    t.feed(vec![heartbeat], 2);
    assert!(
        t.replica.list(&ListReq::default(), 2, 5000).is_err(),
        "heartbeat is not proof"
    );
    t.prove(1, 3, 4);
    let first = t.replica.list(&ListReq::default(), 4, 5000).unwrap();
    assert_eq!(first.value.issues[0].title, "before");
    assert_eq!(first.bounded_freshness_ms, Some(1));
    engine::update(
        &mut t.source,
        &ctx(),
        std::slice::from_ref(&t.id),
        &UpdateReq {
            title: Some("after".into()),
            assignee: Some("reader".into()),
            ..Default::default()
        },
    )
    .unwrap();
    t.prove(2, 5, 6);
    let mut plate = ListReq::default();
    plate.filter.assignee = Some("reader".into());
    for _ in 0..20 {
        let got = t.replica.list(&plate, 6, 5000).unwrap();
        assert_eq!(got.value.issues[0].title, "after");
        assert_eq!(got.progress.source_tx, t.source.snapshot(None).unwrap().tx);
        assert_eq!(
            t.replica
                .ready(&ctx(), &ReadyReq::default(), 6, 5000)
                .unwrap()
                .value
                .issues[0]
                .id,
            t.id
        );
    }
}

#[test]
fn disconnect_expiry_clock_change_and_bad_signature_refuse_bounded_reads() {
    let mut t = Tree::new();
    t.prove(1, 10, 11);
    assert!(t.replica.list(&ListReq::default(), 5011, 5000).is_err());
    t.replica.disconnect();
    assert!(t.replica.stream_request().unwrap().since > 0);
    assert!(t.replica.list(&ListReq::default(), 12, 5000).is_err());
    assert!(t.replica.challenge([2; 16], 12).is_err());
    let mut t = Tree::new();
    t.prove(1, 10, 11);
    t.replica.clock_discontinuity();
    assert!(t.replica.list(&ListReq::default(), 12, 5000).is_err());
    let mut t = Tree::new();
    t.prove(1, 10, 11);
    let mut frame: serde_json::Value = serde_json::from_str(&t.session.heartbeat().data).unwrap();
    frame["signature"] = serde_json::json!("00".repeat(64));
    let _ = t
        .replica
        .apply_frame("quipu.replicate.coverage", &frame.to_string(), 12)
        .unwrap();
    assert!(t.replica.list(&ListReq::default(), 12, 5000).is_err());
    assert!(t.replica.apply_frame("quipu.changes", "{}", 13).is_err());
}

fn multipart_edit(t: &mut Tree) -> Vec<Frame> {
    engine::update(
        &mut t.source,
        &ctx(),
        std::slice::from_ref(&t.id),
        &UpdateReq {
            title: Some("committed after barrier".into()),
            assignee: Some("reader".into()),
            ..Default::default()
        },
    )
    .unwrap();
    t.session.poll(t.source.store(), 100, None).unwrap().0
}

#[test]
fn a_partial_transaction_stays_invisible_until_the_shared_commit_barrier() {
    let mut t = Tree::new();
    t.prove(1, 1, 2);
    t.session = t.session.with_part_max_len(1024);
    let frames = multipart_edit(&mut t);
    assert!(
        frames.iter().any(|f| f.event.ends_with("begin")),
        "{frames:?}"
    );
    let first = frames.first().unwrap();
    assert!(matches!(
        t.replica.apply_frame(first.event, &first.data, 3).unwrap(),
        Outcome::Buffered { .. }
    ));
    assert_eq!(
        t.replica
            .list(&ListReq::default(), 3, 5000)
            .unwrap()
            .value
            .issues[0]
            .title,
        "before"
    );
    t.feed(frames.into_iter().skip(1).collect(), 4);
    t.prove(2, 5, 6);
    assert_eq!(
        t.replica
            .list(&ListReq::default(), 6, 5000)
            .unwrap()
            .value
            .issues[0]
            .title,
        "committed after barrier"
    );
    assert!(
        t.replica.challenge([2; 16], 7).is_err(),
        "an issued nonce cannot be reused"
    );
}

#[test]
fn a_signed_epoch_end_stops_serving_the_old_board() {
    let mut t = Tree::new();
    t.prove(1, 1, 2);
    let packs = tempfile::tempdir().unwrap();
    t.source
        .store_mut()
        .freeze_graph(GRAPH, packs.path().to_str().unwrap(), &ctx().now, None)
        .unwrap();
    let (frames, _) = t.session.poll(t.source.store(), 100, None).unwrap();
    assert!(frames.iter().any(|f| f.event.ends_with("control")));
    t.feed(frames, 3);
    assert!(t.replica.list(&ListReq::default(), 3, 5000).is_err());
}

/// Changes the board's one item on the source and returns the signed tx frames
/// the shared producer sends for it, with the cursor before they are applied.
fn pending_update(t: &mut Tree, nonce: u8, title: &str) -> (Vec<Frame>, i64) {
    engine::update(
        &mut t.source,
        &ctx(),
        std::slice::from_ref(&t.id),
        &UpdateReq {
            title: Some(title.into()),
            ..Default::default()
        },
    )
    .unwrap();
    let since = t.replica.stream_request().unwrap().since;
    t.replica.challenge([nonce; 16], 10).unwrap();
    let (frames, answered) = t
        .session
        .poll(t.source.store(), 100, Some([nonce; 16]))
        .unwrap();
    assert!(answered);
    (frames, since)
}

/// Feeds `frames`, replacing the tx frame's JSON with `edit(frame)`, and
/// asserts the body is refused with no fact applied and no cursor advance.
fn assert_tx_refused(label: &str, edit: impl Fn(&mut serde_json::Value, &str)) {
    let mut t = Tree::new();
    t.prove(1, 1, 2);
    let (frames, since) = pending_update(&mut t, 2, "tampered");
    let req = t.replica.stream_request().unwrap();
    let scope = asof_share::scope_digest(&req.graphs, &req.context_graphs);
    let mut saw_tx = false;
    for f in frames {
        if f.event != quipu::replicate_wire::event::TX {
            let _ = t.replica.apply_frame(f.event, &f.data, 11);
            continue;
        }
        saw_tx = true;
        let mut frame: serde_json::Value = serde_json::from_str(&f.data).unwrap();
        edit(&mut frame, &scope);
        let outcome = t.replica.apply_frame(f.event, &frame.to_string(), 11);
        assert!(
            matches!(outcome, Err(_) | Ok(Outcome::Refused { .. })),
            "{label}: tx body was not refused: {outcome:?}"
        );
    }
    assert!(saw_tx, "{label}: control: the update produced a tx frame");
    assert_eq!(
        t.replica.stream_request().unwrap().since,
        since,
        "{label}: cursor advanced past a refused body"
    );
    if let Ok(page) = t.replica.list(&ListReq::default(), 12, 5000) {
        assert_eq!(
            page.value.issues[0].title, "before",
            "{label}: fact applied"
        );
    }
}

#[test]
fn signed_transaction_bodies_apply_and_tampered_ones_refuse_without_progress() {
    // Positive control: the untouched signed body applies.
    let mut t = Tree::new();
    t.prove(1, 1, 2);
    let (frames, since) = pending_update(&mut t, 2, "after");
    t.feed(frames.clone(), 11);
    t.prove(3, 12, 13);
    let got = t.replica.list(&ListReq::default(), 13, 5000).unwrap();
    assert_eq!(got.value.issues[0].title, "after");
    assert!(t.replica.stream_request().unwrap().since > since);
    // Replay of the same signed body applies nothing a second time.
    for f in frames
        .iter()
        .filter(|f| f.event == quipu::replicate_wire::event::TX)
    {
        let again = t.replica.apply_frame(f.event, &f.data, 14);
        assert!(
            !matches!(again, Ok(Outcome::Applied { .. })),
            "replayed tx body applied twice: {again:?}"
        );
    }

    assert_tx_refused("tampered body", |frame, _| {
        frame["records"][0]["tamper"] = serde_json::json!(1);
    });
    assert_tx_refused("missing signature", |frame, _| {
        frame.as_object_mut().unwrap().remove("signature");
    });
    assert_tx_refused("zeroed signature", |frame, _| {
        frame["signature"] = serde_json::json!("00".repeat(64));
    });
    assert_tx_refused("foreign key", |frame, scope| {
        let doc = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let other = SigningIdentity::new(Ed25519KeyPair::from_pkcs8(doc.as_ref()).unwrap(), "x");
        let records = frame["records"].as_array().unwrap().clone();
        let digest = quipu::replicate_wire::records_digest(&records);
        let session = frame["session"].as_str().unwrap().to_owned();
        let store_id = frame["source"]["store_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let log_epoch = frame["source"]["log_epoch"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let message = quipu::replicate_wire::message(&quipu::replicate_wire::Signed::Transaction {
            session: &session,
            store_id: &store_id,
            log_epoch: &log_epoch,
            scope,
            frame_seq: frame["frame_seq"].as_u64().unwrap(),
            source_tx: frame["source_tx"].as_i64().unwrap(),
            digest: &digest,
            chunked: false,
        });
        frame["signature"] = serde_json::json!(other.sign(&message));
    });
}

fn retitle(t: &mut Tree, title: &str) {
    engine::update(
        &mut t.source,
        &ctx(),
        std::slice::from_ref(&t.id),
        &UpdateReq {
            title: Some(title.into()),
            ..Default::default()
        },
    )
    .unwrap();
}

#[test]
fn a_restart_resumes_its_snapshot_and_tails_the_stream_from_its_cursor() {
    let mut t = Tree::new();
    t.prove(1, 1, 2);
    retitle(&mut t, "after");
    t.prove(2, 3, 4);
    let dir = tempfile::tempdir().unwrap();
    let image = image_of(&t.replica, dir.path());
    let cursor = t.replica.stream_request().unwrap().since;
    // A change the image does not hold: the resumed stream must deliver it.
    retitle(&mut t, "later");

    let mut resumed =
        StreamBoard::resume(GRAPH, t.manifest.clone(), &t.binding, &t.public, &image).unwrap();
    assert_eq!(resumed.applied_source_tx(), t.replica.applied_source_tx());
    assert!(
        resumed.list(&ListReq::default(), 5, 5000).is_err(),
        "a resumed replica serves nothing before a fresh proof"
    );
    assert!(
        resumed.apply_frame("quipu.asof", "{}", 5).is_err(),
        "a resumed replica is bootstrapped"
    );
    let req = resumed.stream_request().unwrap();
    assert_eq!(req.since, cursor);
    let (mut session, open) =
        Session::open(t.source.store(), &req, "restart".into(), t.key.clone()).unwrap();
    resumed.apply_frame(open.event, &open.data, 5).unwrap();
    resumed.challenge([3; 16], 5).unwrap();
    let (frames, answered) = session.poll(t.source.store(), 100, Some([3; 16])).unwrap();
    assert!(answered);
    for f in frames {
        resumed.apply_frame(f.event, &f.data, 6).unwrap();
    }
    let got = resumed.list(&ListReq::default(), 6, 5000).unwrap();
    assert_eq!(got.value.issues[0].title, "later");
    assert_eq!(got.progress.source_tx, t.source.snapshot(None).unwrap().tx);
}

#[test]
fn a_restart_mid_edit_replays_the_whole_transaction_once() {
    let mut t = Tree::new();
    t.prove(1, 1, 2);
    let dir = tempfile::tempdir().unwrap();
    let image = image_of(&t.replica, dir.path());
    let saved = t.replica.stream_request().unwrap().since;
    let list = ListReq::default();
    let before = t.replica.list(&list, 2, 5000).unwrap().value.issues;

    t.session = t.session.with_part_max_len(1024);
    let frames = multipart_edit(&mut t);
    let commit = frames
        .iter()
        .position(|f| f.event == event::TX_COMMIT)
        .unwrap();
    assert_eq!(frames[0].event, event::TX_BEGIN);
    assert_eq!(frames[1].event, event::TX_PART);
    for f in &frames[..commit] {
        assert!(matches!(
            t.replica.apply_frame(f.event, &f.data, 3).unwrap(),
            Outcome::Buffered { .. }
        ));
        assert_eq!(t.replica.applied_source_tx(), Some(saved));
        assert_eq!(t.replica.list(&list, 3, 5000).unwrap().value.issues, before);
    }

    // Only the uninterrupted control receives the rest of this session.
    t.feed(frames.into_iter().skip(commit).collect(), 4);
    t.prove(2, 5, 6);
    let expected = t.replica.list(&list, 6, 5000).unwrap();
    assert_eq!(expected.value.issues.len(), 1);
    assert_eq!(expected.value.issues[0].title, "committed after barrier");
    assert_eq!(expected.value.issues[0].assignee.as_deref(), Some("reader"));
    assert!(t.replica.applied_source_tx().unwrap() > saved);

    t.replica =
        StreamBoard::resume(GRAPH, t.manifest.clone(), &t.binding, &t.public, &image).unwrap();
    let req = t.replica.stream_request().unwrap();
    assert_eq!(req.since, saved);
    assert!(t.replica.list(&list, 7, 5000).is_err());
    let (session, open) =
        Session::open(t.source.store(), &req, "restart".into(), t.key.clone()).unwrap();
    t.session = session.with_part_max_len(1024);
    t.replica.apply_frame(open.event, &open.data, 7).unwrap();
    let (replay, _) = t.session.poll(t.source.store(), 100, None).unwrap();
    let mut applied = 0;
    for f in replay {
        let outcome = t.replica.apply_frame(f.event, &f.data, 8).unwrap();
        if matches!(outcome, Outcome::Applied { .. }) {
            assert_eq!(f.event, event::TX_COMMIT);
            applied += 1;
        }
        assert!(t.replica.list(&list, 8, 5000).is_err());
    }
    assert_eq!(applied, 1);
    t.prove(3, 9, 10);
    let got = t.replica.list(&list, 10, 5000).unwrap();
    assert_eq!(got.progress.source_tx, expected.progress.source_tx);
    assert_eq!(got.value.issues, expected.value.issues);
}

#[test]
fn a_restart_replays_two_edits_but_cannot_serve_until_fresh_proof() {
    let mut t = Tree::new();
    t.prove(1, 1, 2);
    let dir = tempfile::tempdir().unwrap();
    let image = image_of(&t.replica, dir.path());
    let saved = t.replica.stream_request().unwrap().since;

    retitle(&mut t, "intermediate");
    t.prove(2, 3, 4);
    let first = t.replica.stream_request().unwrap().since;
    retitle(&mut t, "final");
    t.prove(3, 5, 6);
    let list = ListReq::default();
    let uninterrupted = t.replica.list(&list, 6, 5000).unwrap();
    assert_eq!(uninterrupted.value.issues[0].title, "final");
    let last = t.replica.stream_request().unwrap().since;
    assert!(saved < first && first < last);

    let mut resumed =
        StreamBoard::resume(GRAPH, t.manifest.clone(), &t.binding, &t.public, &image).unwrap();
    let req = resumed.stream_request().unwrap();
    assert_eq!(req.since, saved);
    assert!(resumed.list(&list, 7, 5000).is_err());
    let (mut session, open) =
        Session::open(t.source.store(), &req, "restart".into(), t.key.clone()).unwrap();
    resumed.apply_frame(open.event, &open.data, 7).unwrap();
    assert!(resumed.list(&list, 7, 5000).is_err());

    let (frames, _) = session.poll(t.source.store(), 100, None).unwrap();
    let mut cursors = vec![saved];
    for f in frames {
        resumed.apply_frame(f.event, &f.data, 8).unwrap();
        assert!(resumed.list(&list, 8, 5000).is_err());
        cursors.push(resumed.applied_source_tx().unwrap());
    }
    cursors.dedup();
    assert_eq!(cursors, [saved, first, last]);

    resumed.challenge([4; 16], 9).unwrap();
    assert!(resumed.list(&list, 9, 5000).is_err());
    let (frames, answered) = session.poll(t.source.store(), 100, Some([4; 16])).unwrap();
    assert!(answered);
    for f in frames {
        resumed.apply_frame(f.event, &f.data, 10).unwrap();
    }
    let got = resumed.list(&list, 10, 5000).unwrap();
    assert_eq!(
        got.value.issues[0].title,
        uninterrupted.value.issues[0].title
    );
    assert_eq!(got.progress.source_tx, uninterrupted.progress.source_tx);
}

#[test]
fn a_snapshot_resumes_only_under_its_own_pin_and_committed_bootstrap() {
    let t = Tree::new();
    let dir = tempfile::tempdir().unwrap();
    let image = image_of(&t.replica, dir.path());
    // Another stream key is another operator pin.
    let doc = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    let other = quipu::signing::public_key_hex(&Ed25519KeyPair::from_pkcs8(doc.as_ref()).unwrap());
    assert!(StreamBoard::resume(GRAPH, t.manifest.clone(), &t.binding, &other, &image).is_err());
    // Not a store image at all.
    let garbage = dir.path().join("garbage");
    std::fs::write(&garbage, b"not a store").unwrap();
    assert!(
        StreamBoard::resume(GRAPH, t.manifest.clone(), &t.binding, &t.public, &garbage).is_err()
    );
    // A missing file is not an empty store.
    let missing = dir.path().join("missing");
    assert!(
        StreamBoard::resume(GRAPH, t.manifest.clone(), &t.binding, &t.public, &missing).is_err()
    );
    assert!(!missing.exists());
    // An empty replica has no committed bootstrap to snapshot or resume.
    let empty = StreamBoard::empty(GRAPH, t.manifest.clone(), &t.binding, &t.public).unwrap();
    let unwritten = dir.path().join("unwritten");
    std::fs::write(&unwritten, b"").unwrap();
    assert!(empty.snapshot(&unwritten).is_err());
    let blank = dir.path().join("blank");
    std::fs::write(
        &blank,
        quipu::Store::open_in_memory()
            .unwrap()
            .serialize_db()
            .unwrap(),
    )
    .unwrap();
    assert!(StreamBoard::resume(GRAPH, t.manifest.clone(), &t.binding, &t.public, &blank).is_err());
}

/// The largest single SQLite allocation since the last call (process-wide).
fn largest_allocation_since_last() -> i64 {
    let (mut current, mut highest) = (0i64, 0i64);
    // SAFETY: plain out-parameters; the status counters are thread-safe.
    let rc = unsafe {
        rusqlite::ffi::sqlite3_status64(
            rusqlite::ffi::SQLITE_STATUS_MALLOC_SIZE,
            &mut current,
            &mut highest,
            1,
        )
    };
    assert_eq!(rc, rusqlite::ffi::SQLITE_OK);
    highest
}

#[test]
fn an_image_larger_than_one_allocation_writes_and_resumes_at_its_cursor() {
    // SQLite refuses any single allocation over about 2 GiB, so a board
    // image must never pass through one buffer. The same cap, lowered so the
    // test stays small: no allocation during a write or a resume may reach
    // CAP, though the image is many times larger.
    const CAP: i64 = 1024 * 1024;
    let t = Tree::new();
    let dir = tempfile::tempdir().unwrap();
    let small = image_of(&t.replica, dir.path());
    let tx = t.replica.applied_source_tx();
    // Grow the image past the cap with rows the board never reads.
    let padding = rusqlite::Connection::open(&small).unwrap();
    padding
        .execute_batch(
            "CREATE TABLE test_padding(b BLOB);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 256)
             INSERT INTO test_padding SELECT randomblob(65536) FROM n;",
        )
        .unwrap();
    drop(padding);
    let len = std::fs::metadata(&small).unwrap().len() as i64;
    assert!(len > 8 * CAP, "image {len} B");

    // Control: the whole-image path allocates the image in one piece.
    let bytes = std::fs::read(&small).unwrap();
    largest_allocation_since_last();
    drop(quipu::Store::open_from_bytes(&bytes).unwrap());
    assert!(largest_allocation_since_last() >= len);
    drop(bytes);

    largest_allocation_since_last();
    let resumed =
        StreamBoard::resume(GRAPH, t.manifest.clone(), &t.binding, &t.public, &small).unwrap();
    assert_eq!(resumed.applied_source_tx(), tx);
    let again = dir.path().join("again.snapshot");
    std::fs::write(&again, b"").unwrap();
    resumed.snapshot(&again).unwrap();
    drop(resumed);
    let twice =
        StreamBoard::resume(GRAPH, t.manifest.clone(), &t.binding, &t.public, &again).unwrap();
    let largest = largest_allocation_since_last();
    assert!(largest < CAP, "one allocation of {largest} B");
    assert_eq!(twice.applied_source_tx(), tx);
    assert!(std::fs::metadata(&again).unwrap().len() as i64 >= len);
}

/// The replica's image, written to a new file in `dir`.
fn image_of(replica: &StreamBoard, dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("replica.snapshot");
    std::fs::write(&path, b"").unwrap();
    replica.snapshot(&path).unwrap();
    path
}
