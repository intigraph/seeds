//! The push reader's read memo never serves an answer older than the store.
// Two handles on one store file stand in for the reader and a writer.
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
