//! Operator evidence includes direct and typed-epic ancestry, never crew rulings.
#![allow(clippy::unwrap_used)]

#[cfg(target_arch = "wasm32")]
use wasm_bindgen_test::wasm_bindgen_test as test;

use quipu::sparql::query;
use quipu::store::{Datum, Store};
use quipu::types::{Op, Value};
use seeds::vocab;

const GRAPH: &str = "urn:project";

fn put(store: &mut Store, graph: &str, facts: &[(&str, &str, Value)]) {
    let graph = store.graph_create(graph).unwrap();
    let data = facts
        .iter()
        .map(|(subject, predicate, value)| Datum {
            entity: store.intern(subject).unwrap(),
            attribute: store.intern(predicate).unwrap(),
            value: value.clone(),
            valid_from: "2026-01-01T00:00:00Z".into(),
            valid_to: None,
            op: Op::Assert,
        })
        .collect();
    store
        .transact_graph_batches(&[(graph, data)], "2026-01-01T00:00:00Z", None, None)
        .unwrap();
}

fn ids(store: &Store, text: &str) -> Vec<String> {
    let mut ids: Vec<_> = query(store, text)
        .unwrap()
        .rows()
        .iter()
        .map(|row| match &row["id"] {
            Value::Str(id) => id.clone(),
            other => panic!("unexpected identifier: {other:?}"),
        })
        .collect();
    ids.sort();
    ids
}

#[test]
fn direct_and_epic_links_require_operator_kind_even_with_a_cycle() {
    let mut store = Store::open_in_memory().unwrap();
    let a = "http://aegis.gastown.local/ontology/";
    let rdf_type = vocab::RDF_TYPE;
    let directive_type = Value::Ref(store.intern(&format!("{a}Directive")).unwrap());
    // ROOT facts: creation via transact_graph_batches with graph id zero.
    let mut root = Vec::new();
    for (name, kind, target) in [
        ("direct", Some("operator"), "direct"),
        ("epic", Some("operator"), "epic"),
        ("admin", Some("admin-ruling"), "admin"),
        ("missing", None, "missing"),
    ] {
        let subject = format!("urn:directive:{name}");
        let target = Value::Ref(store.intern(&format!("{a}{target}")).unwrap());
        for (predicate, value) in [
            (rdf_type.to_string(), directive_type.clone()),
            (format!("{a}trackedBy"), target),
        ] {
            root.push(Datum {
                entity: store.intern(&subject).unwrap(),
                attribute: store.intern(&predicate).unwrap(),
                value,
                valid_from: "2026-01-01T00:00:00Z".into(),
                valid_to: None,
                op: Op::Assert,
            });
        }
        if let Some(kind) = kind {
            root.push(Datum {
                entity: store.intern(&subject).unwrap(),
                attribute: store.intern(&format!("{a}directiveKind")).unwrap(),
                value: Value::Str(kind.into()),
                valid_from: "2026-01-01T00:00:00Z".into(),
                valid_to: None,
                op: Op::Assert,
            });
        }
    }
    store
        .transact_graph_batches(&[(0, root)], "2026-01-01T00:00:00Z", None, None)
        .unwrap();
    let leaf = vocab::item_iri("leaf");
    let epic = vocab::item_iri("epic");
    let leaf_ref = Value::Ref(store.intern(&leaf).unwrap());
    let epic_ref = Value::Ref(store.intern(&epic).unwrap());
    let action = Value::Ref(store.intern(&vocab::term::work_item()).unwrap());
    put(
        &mut store,
        GRAPH,
        &[
            (&epic, vocab::RDF_TYPE, action),
            (&leaf, &vocab::term::child_of(), epic_ref),
            (&epic, &vocab::term::child_of(), leaf_ref),
            (&epic, &vocab::term::issue_type(), Value::Str("epic".into())),
            (&epic, &vocab::term::identifier(), Value::Str("epic".into())),
        ],
    );
    let candidates = ["direct", "leaf", "admin", "missing"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let text = seeds::directive_rank::query(GRAPH, &candidates).unwrap();
    assert_eq!(ids(&store, &text), ["direct", "leaf"]);
    let mutant = text.replace(&format!("<{a}directiveKind> \"operator\" ; "), "");
    assert_eq!(ids(&store, &mutant), ["admin", "direct", "leaf", "missing"]);
    put(
        &mut store,
        &format!("{GRAPH}#seeds-ephemeral"),
        &[(&epic, &vocab::term::issue_type(), Value::Str("task".into()))],
    );
    assert_eq!(ids(&store, &text), ["direct"]);
}
