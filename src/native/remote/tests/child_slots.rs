use super::*;

const EMPTY: &str = r#"{"results":{"bindings":[]}}"#;

#[test]
fn child_slots_bound_every_graph_and_subject() {
    let ids: Vec<_> = (1..=128).map(|n| format!("parent.{n}")).collect();
    let (base, seen) = recording_server_with_replies(None, vec![("200 OK", EMPTY); 8]);
    let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
    assert!(remote.occupied_child_ids(&ids).unwrap().is_empty());
    let requests = seen.lock().unwrap();
    let queries: Vec<_> = requests
        .iter()
        .flat_map(|(_, headers)| headers)
        .filter(|(name, _)| name == "test-body")
        .filter_map(|(_, body)| serde_json::from_str::<Json>(body).ok())
        .filter_map(|body| body["query"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(queries.len(), 8);
    for query in &queries {
        assert!(!query.contains("VALUES"));
        assert_eq!(query.matches("GRAPH <").count(), 96);
    }
    // A single arbitrary fact in any family member reserves the slot.
    // Exercise the actual wire queries against the embedded evaluator.
    use quipu::{
        store::Datum,
        types::{Op, Value},
    };
    let mut store = quipu::Store::open_in_memory().unwrap();
    let now = "2026-01-01T00:00:00Z";
    let mut batches = Vec::new();
    for (i, graph) in identity_graphs("urn:g").iter().enumerate() {
        let g = store.graph_create(graph).unwrap();
        let mut facts = Vec::new();
        for id in [&ids[i * 25], &ids[127], "unrelated"] {
            facts.push(Datum {
                entity: store.intern(&vocab::item_iri(id)).unwrap(),
                attribute: store.intern("urn:partial").unwrap(),
                value: Value::Str("occupied".into()),
                valid_from: now.into(),
                valid_to: None,
                op: Op::Assert,
            });
        }
        batches.push((g, facts));
    }
    store
        .transact_graph_batches(&batches, now, None, None)
        .unwrap();
    let hits: usize = queries
        .iter()
        .map(|q| quipu::sparql::query(&store, q).unwrap().rows().len())
        .sum();
    assert_eq!(hits, 7);
    let all = queries.join("\n");
    for graph in identity_graphs("urn:g") {
        for id in &ids {
            let pattern = format!("GRAPH <{graph}> {{ <{}> ?p ?o }}", vocab::item_iri(id));
            assert_eq!(all.matches(&pattern).count(), 1, "{pattern}");
        }
    }
}

#[test]
fn child_slots_refuse_incomplete_or_wrong_batch_answers() {
    let ids: Vec<_> = (1..=17).map(|n| format!("parent.{n}")).collect();
    for reply in [
        ("200 OK", r#"{"results":{"bindings":[]},"truncated":true}"#),
        ("200 OK", r#"{"results":{"bindings":[{}]}}"#),
        (
            "200 OK",
            r#"{"results":{"bindings":[{"s":{"type":"uri","value":"https://seeds.local/item/parent.1"}}]}}"#,
        ),
        ("400 Bad Request", "failed"),
    ] {
        let (base, _) = recording_server_with_replies(None, vec![("200 OK", EMPTY), reply]);
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        assert!(remote.occupied_child_ids(&ids).is_err(), "{reply:?}");
    }
}

#[test]
fn child_slots_merge_hits_across_batches() {
    let ids: Vec<_> = (1..=17).map(|n| format!("parent.{n}")).collect();
    let (base, _) = recording_server_with_replies(
        None,
        vec![
            (
                "200 OK",
                r#"{"results":{"bindings":[{"s":{"type":"uri","value":"https://seeds.local/item/parent.1"}}]}}"#,
            ),
            (
                "200 OK",
                r#"{"results":{"bindings":[{"s":{"type":"uri","value":"https://seeds.local/item/parent.17"}}]}}"#,
            ),
        ],
    );
    let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
    assert_eq!(
        remote.occupied_child_ids(&ids).unwrap(),
        BTreeSet::from([ids[0].clone(), ids[16].clone()])
    );
}
