//! The push reader's read memo never serves an answer older than the store.
// Separate handles on one store file stand in for readers and writers.
#![cfg(not(target_arch = "wasm32"))]
#![allow(clippy::unwrap_used, clippy::disallowed_methods)]

use quipu::store::Store;
use seeds::backend::Ctx;
use seeds::engine::{self, CreateReq, Filter, ListReq};
use seeds::quipu_backend::QuipuBackend;

const GRAPH: &str = "urn:test:read-memo";

fn ctx() -> Ctx {
    Ctx {
        now: "2026-01-01T00:00:00Z".into(),
        actor: "tester".into(),
        prefix: "sd".into(),
        claims: Default::default(),
    }
}

fn create(path: &str, title: &str) {
    let mut w = QuipuBackend::writable(Store::open(path).unwrap(), GRAPH).unwrap();
    engine::create(
        &mut w,
        &ctx(),
        &CreateReq {
            title: title.into(),
            ..Default::default()
        },
    )
    .unwrap();
}

fn titles(b: &QuipuBackend) -> Vec<String> {
    b.sync_read_memo().unwrap();
    let req = ListReq {
        filter: Filter::default(),
        ..Default::default()
    };
    let mut out: Vec<String> = engine::list(b, &req, None)
        .unwrap()
        .issues
        .into_iter()
        .map(|s| s.title)
        .collect();
    out.sort();
    out
}

#[test]
fn a_memoized_reader_sees_every_new_transaction_and_answers_like_an_unmemoized_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.db");
    let path = path.to_str().unwrap();
    create(path, "first");

    let mut memo = QuipuBackend::read_only(Store::open(path).unwrap(), GRAPH);
    memo.set_read_memo(true);
    let plain = QuipuBackend::read_only(Store::open(path).unwrap(), GRAPH);
    assert_eq!(titles(&memo), vec!["first"]);
    assert_eq!(
        titles(&memo),
        titles(&plain),
        "a warm memo answers like the store"
    );

    // Another handle commits: the transaction head moves, so the next read
    // starts a fresh memo instead of serving the cached board.
    create(path, "second");
    assert_eq!(titles(&memo), vec!["first", "second"]);
    assert_eq!(titles(&memo), titles(&plain));

    // A mutable store access (how the reader applies a frame) drops it too.
    let _ = memo.store_mut();
    create(path, "third");
    assert_eq!(titles(&memo), vec!["first", "second", "third"]);
}

#[test]
fn memoized_readers_keep_same_id_seeds_in_separate_graphs_after_a_commit() {
    use seeds::engine::UpdateReq;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.db");
    let path = path.to_str().unwrap();
    let writer = |graph| QuipuBackend::writable(Store::open(path).unwrap(), graph).unwrap();
    let seed = |graph, title: &str| {
        // The same run and step mint the same local id regardless of title.
        let req = CreateReq {
            title: title.into(),
            workflow_run: Some("run".into()),
            step: Some("step".into()),
            ..Default::default()
        };
        engine::create(&mut writer(graph), &ctx(), &req).unwrap().0
    };
    let other = "urn:test:read-memo:other";
    let first = seed(GRAPH, "alpha");
    assert_eq!(first.id, seed(other, "beta").id);

    let readers = |graph| {
        let open = || QuipuBackend::read_only(Store::open(path).unwrap(), graph);
        let mut memo = open();
        memo.set_read_memo(true);
        (memo, open())
    };
    let (a, plain_a) = readers(GRAPH);
    let (b, plain_b) = readers(other);
    let check = |expected_a: &str| {
        // Alternate reads twice to exercise both freshly synced and warm memos.
        for _ in 0..2 {
            let left = titles(&a);
            let right = titles(&b);
            assert_eq!(left, titles(&plain_a));
            assert_eq!(right, titles(&plain_b));
            assert!(!left.iter().any(|title| title == "beta"));
            assert!(!right.iter().any(|title| title == expected_a));
            assert_eq!(left, [expected_a]);
            assert_eq!(right, ["beta"]);
        }
    };
    check("alpha");
    engine::update(
        &mut writer(GRAPH),
        &ctx(),
        &[first.id],
        &UpdateReq {
            title: Some("revised".into()),
            ..Default::default()
        },
    )
    .unwrap();
    check("revised");
}

#[test]
fn a_writable_backend_never_memoizes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.db");
    let mut w =
        QuipuBackend::writable(Store::open(path.to_str().unwrap()).unwrap(), GRAPH).unwrap();
    w.set_read_memo(true);
    engine::create(
        &mut w,
        &ctx(),
        &CreateReq {
            title: "one".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(titles(&w), vec!["one"]);
    engine::create(
        &mut w,
        &ctx(),
        &CreateReq {
            title: "two".into(),
            ..Default::default()
        },
    )
    .unwrap();
    // No sync between commit and read on a writer: still exact.
    let req = ListReq::default();
    assert_eq!(engine::list(&w, &req, None).unwrap().issues.len(), 2);
}

#[test]
fn footer_selection_cannot_replace_an_ordinary_selection_with_the_same_statuses() {
    use seeds::backend::{Backend, SeedQuery};
    use seeds::engine::HiddenKindReq;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.db");
    let path = path.to_str().unwrap();
    create(path, "visible");

    let mut reader = QuipuBackend::read_only(Store::open(path).unwrap(), GRAPH);
    reader.set_read_memo(true);
    reader.sync_read_memo().unwrap();
    let footer = HiddenKindReq::List(ListReq {
        all: true,
        ..Default::default()
    });
    assert_eq!(
        engine::hidden_kind_count(&reader, &footer, None).unwrap(),
        0
    );
    let ordinary = reader.snapshot_where(&SeedQuery::default()).unwrap();
    assert_eq!(ordinary.seeds.len(), 1);
}
