//! A labelled selection binds the label first and checks every other
//! constraint on that bound subject, and still selects exactly the subjects
//! the independent-group join selected (`sd list --all --label X`).
#![cfg(not(target_arch = "wasm32"))]
#![allow(clippy::unwrap_used)]
use std::collections::BTreeSet;

use quipu::{Datum, Op, Store, Value};
use seeds::{
    backend::{Backend, SeedQuery},
    model::STATUSES,
    quipu_backend::QuipuBackend,
    vocab::{self, term},
};

const GRAPH: &str = "urn:board";

/// (id, typed as a seed, status, labels). `None` status: no status fact.
type Row = (
    &'static str,
    bool,
    Option<&'static str>,
    &'static [&'static str],
);

const ROWS: &[Row] = &[
    ("open", true, Some("open"), &["want"]),
    ("closed", true, Some("closed"), &["want"]),
    ("deferred", true, Some("deferred"), &["want", "second"]),
    ("custom", true, Some("custom"), &["want"]),
    ("missing", true, None, &["want"]),
    ("tombstone", true, Some("tombstone"), &["want"]),
    ("untyped", false, Some("open"), &["want"]),
    ("untyped-missing", false, None, &["want"]),
    ("unlabelled", true, Some("open"), &["other"]),
    ("second-only", true, Some("closed"), &["second"]),
];

fn board() -> QuipuBackend {
    let mut backend = QuipuBackend::read_only(Store::open_in_memory().unwrap(), GRAPH);
    let graph = backend.store_mut().graph_create(GRAPH).unwrap();
    let store = backend.store();
    let ty = store.intern(vocab::RDF_TYPE).unwrap();
    let class = store.intern(&term::work_item()).unwrap();
    let status = store.intern(&term::status()).unwrap();
    let id = store.intern(&term::identifier()).unwrap();
    let label = store.intern(&term::label()).unwrap();
    let mut datums = Vec::new();
    for (name, typed, state, labels) in ROWS {
        let entity = store.intern(&vocab::item_iri(name)).unwrap();
        let mut facts = vec![(id, Value::Str((*name).into()))];
        if *typed {
            facts.push((ty, Value::Ref(class)));
        }
        if let Some(state) = state {
            facts.push((status, Value::Str((*state).into())));
        }
        facts.extend(labels.iter().map(|l| (label, Value::Str((*l).into()))));
        datums.extend(facts.into_iter().map(|(attribute, value)| Datum {
            entity,
            attribute,
            value,
            valid_from: "2026-01-01T00:00:00Z".into(),
            valid_to: None,
            op: Op::Assert,
        }));
    }
    backend
        .store_mut()
        .transact_to_graph(&datums, "2026-01-01T00:00:00Z", None, None, graph)
        .unwrap();
    backend
}

fn select(backend: &QuipuBackend, pattern: &str) -> BTreeSet<String> {
    let sparql = format!("SELECT DISTINCT ?s WHERE {{ GRAPH <{GRAPH}> {{ {pattern} }} }}");
    let result = quipu::sparql::query(backend.store(), &sparql).unwrap();
    result
        .rows()
        .iter()
        .map(|row| {
            let Value::Ref(entity) = row["s"] else {
                panic!("subject IRI")
            };
            vocab::item_id(&backend.store().resolve(entity).unwrap()).unwrap()
        })
        .collect()
}

/// `sd list --all`: every status but the tombstone, plus missing and others.
fn all_statuses(labels: &[&str]) -> SeedQuery {
    SeedQuery {
        statuses: Some(
            STATUSES
                .iter()
                .filter(|s| **s != "tombstone")
                .map(|s| s.to_string())
                .collect(),
        ),
        other_statuses: true,
        labels: labels.iter().map(|l| l.to_string()).collect(),
        ..Default::default()
    }
}

#[test]
fn the_label_is_bound_first_and_other_constraints_are_correlated() {
    let pattern = vocab::seed_query_pattern(&all_statuses(&["want"])).unwrap();
    let anchor = format!(
        "{{ ?s <{}> \"want\" . ?s a <{}> . FILTER EXISTS {{ ",
        term::label(),
        term::work_item()
    );
    assert!(pattern.starts_with(&anchor), "{pattern}");
    // No independent group is joined beside the anchor.
    assert!(!pattern.contains("} {"), "{pattern}");
}

#[test]
fn labelled_all_status_selection_keeps_exact_subjects() {
    let backend = board();
    for (labels, expected) in [
        (
            &["want"][..],
            &["closed", "custom", "deferred", "missing", "open"][..],
        ),
        (&["want", "second"][..], &["deferred"][..]),
        (&["second"][..], &["deferred", "second-only"][..]),
        (&["absent"][..], &[][..]),
    ] {
        let query = all_statuses(labels);
        let pattern = vocab::seed_query_pattern(&query).unwrap();
        let expected = expected.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            select(&backend, &pattern),
            expected,
            "{labels:?}: {pattern}"
        );
        // The backend's own selection agrees after its seed filter.
        let snapshot = backend.snapshot_where(&query).unwrap();
        let matched: BTreeSet<String> = snapshot
            .seeds
            .values()
            .filter(|seed| query.matches(seed))
            .map(|seed| seed.id.clone())
            .collect();
        assert_eq!(matched, expected, "{labels:?}");
    }
}

#[test]
fn labelled_open_selection_keeps_the_missing_status_default() {
    let backend = board();
    let query = SeedQuery {
        statuses: Some(["open".to_string()].into()),
        labels: ["want".to_string()].into(),
        ..Default::default()
    };
    let pattern = vocab::seed_query_pattern(&query).unwrap();
    let expected: BTreeSet<String> = ["missing", "open"].iter().map(|s| s.to_string()).collect();
    assert_eq!(select(&backend, &pattern), expected, "{pattern}");
}
