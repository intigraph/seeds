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
        compare_status_selection(status, false, false);
    }
}

#[test]
fn labeled_owner_status_selection_keeps_exact_caller_results() {
    for status in ["open", "in_progress", "blocked", "hooked", "deferred"] {
        compare_status_selection(status, true, false);
    }
}

#[test]
fn labeled_owner_closed_and_other_statuses_keep_exact_caller_results() {
    for status in ["closed", "custom"] {
        compare_status_selection(status, true, false);
    }
    compare_status_selection("open", true, true);
}

#[test]
fn hundreds_of_owner_status_matches_keep_exact_caller_results() {
    for (status, other) in [
        ("in_progress", false),
        ("closed", false),
        ("custom", false),
        ("open", true),
    ] {
        compare_status_selection_case(status, true, other, 2048, 510, 1024, false);
    }
}

#[test]
#[ignore = "large synthetic selection timing qualification; run explicitly"]
fn large_labeled_closed_owner_selection() {
    compare_status_selection_case("closed", true, false, 100_000, 510, 1024, false);
}

fn compare_status_selection(wanted: &str, labeled: bool, other_statuses: bool) {
    compare_status_selection_case(wanted, labeled, other_statuses, 1000, 20, 999, true);
}

#[allow(clippy::too_many_arguments)]
fn compare_status_selection_case(
    wanted: &str,
    labeled: bool,
    other_statuses: bool,
    items: usize,
    matching: usize,
    owned: usize,
    legacy_check: bool,
) {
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
    let label = backend.store().intern(&term::label()).unwrap();
    let mut datums = Vec::new();
    for n in 0..items {
        let entity = backend
            .store()
            .intern(&vocab::item_iri(&format!("sd-{n}")))
            .unwrap();
        for (attribute, value) in [
            (ty, Value::Ref(class)),
            (
                status,
                Value::Str(
                    if n < matching || n >= owned {
                        wanted
                    } else if other_statuses && n < matching + 10 {
                        "custom"
                    } else if wanted == "closed" {
                        "open"
                    } else {
                        "closed"
                    }
                    .into(),
                ),
            ),
            (
                owner,
                if n >= owned {
                    Value::Str("foreign".into())
                } else if n % 2 == 0 {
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
        if labeled {
            for (present, value) in [
                (n >= owned || n % 3 != 2, "selected { ?s"),
                (n >= owned || n % 4 < 2, "second"),
            ] {
                if present {
                    datums.push(Datum {
                        entity,
                        attribute: label,
                        value: Value::Str(value.into()),
                        valid_from: "2026-01-01T00:00:00Z".into(),
                        valid_to: None,
                        op: Op::Assert,
                    });
                }
            }
        }
    }
    backend
        .store_mut()
        .transact_to_graph(&datums, "2026-01-01T00:00:00Z", None, None, graph)
        .unwrap();
    let query = SeedQuery {
        assignee: Some("reader".into()),
        statuses: Some([wanted.into()].into()),
        other_statuses,
        labels: if labeled {
            ["selected { ?s".into(), "second".into()].into()
        } else {
            Default::default()
        },
        ..Default::default()
    };
    let old = std::time::Instant::now();
    let legacy = if legacy_check {
        let pattern = vocab::seed_query_pattern(&query).unwrap();
        let sparql = format!("SELECT DISTINCT ?s WHERE {{ GRAPH <urn:board> {{ {pattern} }} }}");
        Some(quipu::sparql::query(backend.store(), &sparql).unwrap())
    } else {
        None
    };
    let before = old.elapsed();
    let new = std::time::Instant::now();
    let selected = backend.snapshot_where(&query).unwrap();
    let after = new.elapsed();
    let eligible = matching + if other_statuses { 10 } else { 0 };
    assert!(eligible <= owned && owned < items);
    let expected = (0..eligible)
        .filter(|n| !labeled || n % 3 != 2 && n % 4 < 2)
        .map(|n| vocab::item_iri(&format!("sd-{n}")))
        .collect::<std::collections::BTreeSet<_>>();
    if let Some(legacy) = legacy {
        let legacy_ids = legacy
            .rows()
            .iter()
            .map(|row| {
                let Value::Ref(entity) = row["s"] else {
                    panic!("subject IRI")
                };
                backend.store().resolve(entity).unwrap()
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(expected, legacy_ids);
    }
    // The status superset remains bounded to the selected owner/status family.
    assert!(selected.seeds.len() <= eligible);
    let actual = selected
        .seeds
        .iter()
        .filter(|(_, seed)| query.matches(seed))
        .map(|(id, _)| vocab::item_iri(id))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(expected, actual);
    eprintln!(
        "synthetic_status_selection status={wanted} labeled={labeled} other_statuses={other_statuses} items={items} matching={matching} owned={owned} legacy_checked={legacy_check} legacy_selection_us={} optimized_snapshot_us={}",
        before.as_micros(),
        after.as_micros()
    );
}

struct ConcurrentWrite {
    writer: Store,
    graph: i64,
    datums: Vec<Datum>,
    calls: usize,
    enabled: bool,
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
            if change.enabled && change.calls == 2 {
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
    compare_concurrent_default(false, true);
}

#[test]
fn labeled_owner_keeps_a_concurrent_default_status_after_the_probe() {
    compare_concurrent_default(true, true);
}

#[test]
fn unchanged_local_cut_keeps_the_indexed_status_selection() {
    compare_concurrent_default(false, false);
}

fn compare_concurrent_default(labeled: bool, concurrent: bool) {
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
    let mut datums = vec![
        datum(late, ty, Value::Ref(class)),
        datum(late, id, Value::Str("sd-late".into())),
    ];
    if labeled {
        datums.push(datum(
            late,
            store.intern(&term::assigned_to()).unwrap(),
            Value::Str("reader".into()),
        ));
        datums.push(datum(
            late,
            store.intern(&term::label()).unwrap(),
            Value::Str("selected".into()),
        ));
    }
    CONCURRENT_WRITE.with(|slot| {
        *slot.borrow_mut() = Some(ConcurrentWrite {
            writer,
            graph,
            datums,
            calls: 0,
            enabled: concurrent,
        })
    });
    let mut backend = QuipuBackend::read_only(store, "urn:board");
    backend.set_read_observer(Some(write_between_probe_and_selection));
    let query = SeedQuery {
        statuses: Some(["open".into()].into()),
        assignee: labeled.then(|| "reader".into()),
        labels: if labeled {
            ["selected".into()].into()
        } else {
            Default::default()
        },
        ..Default::default()
    };
    let selected = backend.snapshot_where(&query).unwrap();
    let change = CONCURRENT_WRITE
        .with(|slot| slot.borrow_mut().take())
        .unwrap();
    if !concurrent {
        assert_eq!(change.calls, 2, "one indexed selection per graph; no retry");
        assert!(selected.seeds.is_empty());
        return;
    }
    if !labeled {
        assert_eq!(change.calls, 4, "two indexed reads and two full selections");
    }
    assert!(
        change.calls >= 3,
        "changed local cut requires a conservative selection"
    );
    assert_eq!(
        selected.seeds.keys().cloned().collect::<Vec<_>>(),
        ["sd-late"]
    );
    assert_eq!(selected.seeds["sd-late"].status, "open");
    assert!(query.matches(&selected.seeds["sd-late"]));
}
