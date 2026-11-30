//! Synthetic selection parity and an informational wall-time comparison.
#![cfg(not(target_arch = "wasm32"))]
#![allow(clippy::unwrap_used)]
// Native-only fixture timing; the portable backend never reads this clock.
#![allow(clippy::disallowed_methods)]
use quipu::{Datum, Op, Store, Value};
use seeds::{
    backend::{Backend, SeedQuery},
    quipu_backend::QuipuBackend,
    vocab::{self, term},
};

#[test]
fn explicit_status_board_keeps_results_without_correlated_default_scan() {
    for status in ["open", "in_progress", "blocked", "hooked", "deferred"] {
        compare_status_selection(status);
    }
}

fn compare_status_selection(wanted: &str) {
    let mut backend = QuipuBackend::read_only(Store::open_in_memory().unwrap(), "urn:board");
    let graph = backend.store_mut().graph_create("urn:board").unwrap();
    let ty = backend.store().intern(vocab::RDF_TYPE).unwrap();
    let class = backend.store().intern(&term::work_item()).unwrap();
    let status = backend.store().intern(&term::status()).unwrap();
    let owner = backend.store().intern(&term::assigned_to()).unwrap();
    let reader = backend
        .store()
        .intern(&vocab::principal_iri("reader"))
        .unwrap();
    let id = backend.store().intern(&term::identifier()).unwrap();
    let mut datums = Vec::new();
    for n in 0..1000 {
        let entity = backend
            .store()
            .intern(&vocab::item_iri(&format!("sd-{n}")))
            .unwrap();
        for (attribute, value) in [
            (ty, Value::Ref(class)),
            (
                status,
                Value::Str(if n < 20 { wanted } else { "closed" }.into()),
            ),
            (
                owner,
                if n % 2 == 0 {
                    Value::Str("reader".into())
                } else {
                    Value::Ref(reader)
                },
            ),
            (id, Value::Str(format!("sd-{n}"))),
        ] {
            datums.push(Datum {
                entity,
                attribute,
                value,
                valid_from: "2026-01-01T00:00:00Z".into(),
                valid_to: None,
                op: Op::Assert,
            });
        }
    }
    backend
        .store_mut()
        .transact_to_graph(&datums, "2026-01-01T00:00:00Z", None, None, graph)
        .unwrap();
    let query = SeedQuery {
        assignee: Some("reader".into()),
        statuses: Some([wanted.into()].into()),
        ..Default::default()
    };
    let old = std::time::Instant::now();
    let pattern = vocab::seed_query_pattern(&query).unwrap();
    let sparql = format!("SELECT DISTINCT ?s WHERE {{ GRAPH <urn:board> {{ {pattern} }} }}");
    let legacy = quipu::sparql::query(backend.store(), &sparql).unwrap();
    let before = old.elapsed();
    let new = std::time::Instant::now();
    let selected = backend.snapshot_where(&query).unwrap();
    let after = new.elapsed();
    assert_eq!(legacy.rows().len(), 20);
    assert_eq!(selected.seeds.len(), 20);
    assert!(selected.seeds.values().all(|s| query.matches(s)));
    let expected = legacy
        .rows()
        .iter()
        .map(|row| {
            let Value::Ref(entity) = row["s"] else {
                panic!("subject IRI")
            };
            backend.store().resolve(entity).unwrap()
        })
        .collect::<std::collections::BTreeSet<_>>();
    let actual = selected
        .seeds
        .keys()
        .map(|id| vocab::item_iri(id))
        .collect();
    assert_eq!(expected, actual);
    eprintln!(
        "synthetic_status_selection status={wanted} items=1000 legacy_selection_us={} optimized_snapshot_us={}",
        before.as_micros(),
        after.as_micros()
    );
}

struct ConcurrentWrite {
    writer: Store,
    graph: i64,
    datums: Vec<Datum>,
    calls: usize,
}

thread_local! {
    static CONCURRENT_WRITE: std::cell::RefCell<Option<ConcurrentWrite>> = const { std::cell::RefCell::new(None) };
}

fn write_between_probe_and_selection(phase: seeds::quipu_backend::ReadPhase, begin: bool) {
    if !begin || !matches!(phase, seeds::quipu_backend::ReadPhase::SelectionQuery) {
        return;
    }
    CONCURRENT_WRITE.with(|slot| {
        if let Some(change) = slot.borrow_mut().as_mut() {
            change.calls += 1;
            if change.calls == 2 {
                change
                    .writer
                    .transact_to_graph(
                        &change.datums,
                        "2026-01-01T00:00:01Z",
                        None,
                        None,
                        change.graph,
                    )
                    .unwrap();
            }
        }
    });
}

#[test]
fn a_concurrent_external_default_status_is_not_lost_after_the_probe() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    let mut store = Store::open(path.to_str().unwrap()).unwrap();
    let graph = store.graph_create("urn:board").unwrap();
    let ty = store.intern(vocab::RDF_TYPE).unwrap();
    let class = store.intern(&term::work_item()).unwrap();
    let status = store.intern(&term::status()).unwrap();
    let id = store.intern(&term::identifier()).unwrap();
    let closed = store.intern(&vocab::item_iri("sd-closed")).unwrap();
    let datum = |entity, attribute, value| Datum {
        entity,
        attribute,
        value,
        valid_from: "2026-01-01T00:00:00Z".into(),
        valid_to: None,
        op: Op::Assert,
    };
    store
        .transact_to_graph(
            &[
                datum(closed, ty, Value::Ref(class)),
                datum(closed, status, Value::Str("closed".into())),
                datum(closed, id, Value::Str("sd-closed".into())),
            ],
            "2026-01-01T00:00:00Z",
            None,
            None,
            graph,
        )
        .unwrap();
    let writer = Store::open(path.to_str().unwrap()).unwrap();
    let late = writer.intern(&vocab::item_iri("sd-late")).unwrap();
    let datums = vec![
        datum(late, ty, Value::Ref(class)),
        datum(late, id, Value::Str("sd-late".into())),
    ];
    CONCURRENT_WRITE.with(|slot| {
        *slot.borrow_mut() = Some(ConcurrentWrite {
            writer,
            graph,
            datums,
            calls: 0,
        })
    });
    let mut backend = QuipuBackend::read_only(store, "urn:board");
    backend.set_read_observer(Some(write_between_probe_and_selection));
    let query = SeedQuery {
        statuses: Some(["open".into()].into()),
        ..Default::default()
    };
    let selected = backend.snapshot_where(&query).unwrap();
    let change = CONCURRENT_WRITE
        .with(|slot| slot.borrow_mut().take())
        .unwrap();
    assert!(
        change.calls >= 3,
        "changed local cut requires a conservative selection"
    );
    assert_eq!(
        selected.seeds.keys().cloned().collect::<Vec<_>>(),
        ["sd-late"]
    );
    assert_eq!(selected.seeds["sd-late"].status, "open");
}
