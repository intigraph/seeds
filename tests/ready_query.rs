//! Query equivalence on a fixed RDF cut, including irregular external facts.
#![allow(clippy::unwrap_used)]

#[cfg(target_arch = "wasm32")]
use wasm_bindgen_test::wasm_bindgen_test as test;

use quipu::sparql::query;
use quipu::store::{Datum, Store};
use quipu::types::{Op, Value};
use seeds::vocab;

const GRAPH: &str = "https://example.test/ready";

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
    let mut ids = ordered_ids(store, text);
    ids.sort();
    ids
}

fn ordered_ids(store: &Store, text: &str) -> Vec<String> {
    query(store, text)
        .unwrap()
        .rows()
        .iter()
        .map(|row| match &row["id"] {
            Value::Str(id) => id.clone(),
            other => panic!("unexpected identifier: {other:?}"),
        })
        .collect()
}

fn fixture() -> Store {
    let mut store = Store::open_in_memory().unwrap();
    let action = Value::Ref(store.intern(&vocab::schema("Action")).unwrap());
    let rdf_type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    let status = vocab::seeds("status");
    let identifier = vocab::schema("identifier");
    let blocked_on = vocab::quechua("blockedOn");
    let issue_type = vocab::seeds("issueType");
    for id in [
        "plain",
        "closed",
        "tombstone",
        "missing",
        "active",
        "mixed",
        "two",
        "ops",
        "ask",
        "foreign",
    ] {
        let subject = format!("urn:item:{id}");
        put(
            &mut store,
            GRAPH,
            &[
                (&subject, rdf_type, action.clone()),
                (&subject, &identifier, Value::Str(id.into())),
                (&subject, &status, Value::Str("open".into())),
            ],
        );
    }
    for state in ["in_review", "awaiting_acceptance"] {
        let subject = format!("urn:item:{state}");
        put(
            &mut store,
            GRAPH,
            &[
                (&subject, rdf_type, action.clone()),
                (&subject, &identifier, Value::Str(state.into())),
                (&subject, &status, Value::Str(state.into())),
            ],
        );
    }
    for (id, states) in [
        ("closed", vec!["closed"]),
        ("tombstone", vec!["tombstone"]),
        ("missing", vec![]),
        ("active", vec!["in_progress"]),
        ("mixed", vec!["closed", "open"]),
        ("two", vec!["closed", "tombstone"]),
        ("foreign", vec![]),
    ] {
        let blocker = format!("urn:blocker:{id}");
        let blocker_ref = Value::Ref(store.intern(&blocker).unwrap());
        put(
            &mut store,
            GRAPH,
            &[(&format!("urn:item:{id}"), &blocked_on, blocker_ref)],
        );
        for state in states {
            // Blockers need not themselves be Actions.
            put(
                &mut store,
                GRAPH,
                &[(&blocker, &status, Value::Str(state.into()))],
            );
        }
    }
    for id in ["ops", "ask"] {
        put(
            &mut store,
            GRAPH,
            &[
                (
                    &format!("urn:item:{id}"),
                    &issue_type,
                    Value::Str(id.into()),
                ),
                (
                    &format!("urn:item:{id}"),
                    &issue_type,
                    Value::Str("task".into()),
                ),
            ],
        );
    }
    // Foreign status must not block a source in the selected graph.
    put(
        &mut store,
        "urn:foreign",
        &[("urn:blocker:foreign", &status, Value::Str("open".into()))],
    );
    store
}

#[test]
fn correlated_blockers_preserve_ready_membership_and_multiplicity() {
    assert_ready(
        fixture,
        &["closed", "foreign", "missing", "plain", "tombstone", "two"],
    );
}

fn diamond(shared: &str, extra: &str) -> Store {
    let mut store = Store::open_in_memory().unwrap();
    let action = Value::Ref(store.intern(&vocab::schema("Action")).unwrap());
    let rdf_type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    let status = vocab::seeds("status");
    let identifier = vocab::schema("identifier");
    let blocked_on = vocab::quechua("blockedOn");
    for (id, state) in [
        ("shared", shared),
        ("extra", extra),
        ("both", "open"),
        ("single", "open"),
    ] {
        let subject = format!("urn:item:{id}");
        put(
            &mut store,
            GRAPH,
            &[
                (&subject, rdf_type, action.clone()),
                (&subject, &identifier, Value::Str(id.into())),
                (&subject, &status, Value::Str(state.into())),
            ],
        );
    }
    let shared = Value::Ref(store.intern("urn:item:shared").unwrap());
    let extra = Value::Ref(store.intern("urn:item:extra").unwrap());
    put(
        &mut store,
        GRAPH,
        &[
            ("urn:item:both", &blocked_on, shared.clone()),
            ("urn:item:both", &blocked_on, extra),
            ("urn:item:single", &blocked_on, shared),
        ],
    );
    store
}

#[test]
fn shared_prerequisite_preserves_ready_multiplicity() {
    assert_ready(|| diamond("open", "open"), &["extra", "shared"]);
    assert_ready(|| diamond("open", "closed"), &["shared"]);
    assert_ready(|| diamond("closed", "open"), &["extra", "single"]);
    assert_ready(|| diamond("closed", "closed"), &["both", "single"]);
}

/// The original one-group ready definition, projecting `select` and joining
/// the `extra` patterns to each ready item.
fn reference_query(select: &str, extra: &str) -> String {
    format!(
        "PREFIX schema: <{}> PREFIX quechua: <{}> PREFIX seeds: <{}>
         SELECT {select} WHERE {{ GRAPH <{GRAPH}> {{
           ?item seeds:status \"open\" .
           ?item a schema:Action ; schema:identifier ?id .
           {extra}
           FILTER NOT EXISTS {{ ?item seeds:issueType \"ops\" }}
           FILTER NOT EXISTS {{ ?item seeds:issueType \"ask\" }}
           FILTER NOT EXISTS {{ ?item quechua:blockedOn ?blocker .
             ?blocker seeds:status ?bs . ?item a schema:Action .
             FILTER(?bs != \"closed\" && ?bs != \"tombstone\") }}
         }} }}",
        vocab::SCHEMA,
        vocab::QUECHUA,
        vocab::SEEDS
    )
}

fn assert_ready(fixture: impl Fn() -> Store, expected: &[&str]) {
    // Separate connections and caches: the reference cannot warm the candidate.
    let store = fixture();
    let old_store = fixture();
    let old = reference_query("?id", "");
    let candidate = format!("{} LIMIT 10000", vocab::ready_query(GRAPH));
    let old = format!("{old} LIMIT 10000");
    #[cfg(not(target_arch = "wasm32"))]
    store.enable_statement_profile();
    #[cfg(not(target_arch = "wasm32"))]
    old_store.enable_statement_profile();
    #[cfg(not(target_arch = "wasm32"))]
    let candidate_span = quipu::statement_profile::Span::arm();
    assert_eq!(ids(&store, &candidate), expected);
    #[cfg(not(target_arch = "wasm32"))]
    let candidate_profile = candidate_span.finish().unwrap();
    #[cfg(not(target_arch = "wasm32"))]
    let old_span = quipu::statement_profile::Span::arm();
    assert_eq!(ids(&old_store, &old), expected);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let old_profile = old_span.finish().unwrap();
        let counts = |profile: &quipu::statement_profile::Totals| -> u64 {
            profile
                .by_sql
                .iter()
                .filter(|(sql, _)| {
                    sql.starts_with(
                        "SELECT COUNT(*) FROM facts WHERE op = 1 AND valid_to IS NULL AND g =",
                    )
                })
                .map(|(_, (count, _))| count)
                .sum()
        };
        assert!(
            counts(&candidate_profile) <= 1,
            "ready must not count the entire graph once per candidate"
        );
        // Quipu 0.19.15 no longer repeats the affordability count for the old
        // query shape either, so it is held to the same bound rather than
        // required to exhibit the per-row regression.
        assert!(
            counts(&old_profile) <= 1,
            "pinned quipu must not count the entire graph once per row"
        );
    }
}

/// A committed priority edit seen through a second connection to a store file.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::disallowed_methods)]
mod priority_edit {
    use super::*;
    use seeds::backend::Ctx;
    use seeds::engine::{self, CreateReq, Filter, ReadyReq, UpdateReq};
    use seeds::quipu_backend::QuipuBackend;

    fn ctx(second: u32) -> Ctx {
        Ctx {
            now: format!("2026-01-01T00:00:{second:02}Z"),
            actor: "tester".into(),
            prefix: "sd".into(),
            claims: Default::default(),
        }
    }

    fn create(b: &mut QuipuBackend, second: u32, priority: &str) -> String {
        let req = CreateReq {
            title: format!("item {second}"),
            priority: Some(priority.into()),
            ..Default::default()
        };
        engine::create(b, &ctx(second), &req).unwrap().0.id
    }

    /// Every read, in order and with repeats kept, equals both the expected
    /// list and the reference query on a fresh connection.
    fn assert_reads(path: &str, cached: &QuipuBackend, cases: &[(Filter, &str, Vec<&str>)]) {
        let reference = Store::open(path).unwrap();
        let uncached = QuipuBackend::read_only(Store::open(path).unwrap(), GRAPH);
        cached.sync_read_memo().unwrap();
        for (filter, bound, expected) in cases {
            let text = reference_query(
                "?id ?priority",
                &format!("?item seeds:priority ?priority . {bound}"),
            );
            let text = format!("{text} ORDER BY ?priority LIMIT 10000");
            assert_eq!(
                &ordered_ids(&reference, &text),
                expected,
                "reference {bound}"
            );
            let req = ReadyReq {
                filter: filter.clone(),
                ..Default::default()
            };
            // The second cached read is answered from what the first one kept.
            for (name, reader) in [
                ("uncached", &uncached),
                ("cached", cached),
                ("warm", cached),
            ] {
                let page = engine::ready(reader, &ctx(30), &req, None).unwrap();
                let got: Vec<_> = page.issues.iter().map(|s| s.id.as_str()).collect();
                assert_eq!(&got, expected, "{name} {bound}");
                assert_eq!(page.total, expected.len(), "{name} {bound}");
                assert!(!page.has_more, "{name} {bound}");
            }
        }
    }

    #[test]
    fn dependents_of_a_closed_prerequisite_reorder_without_loss_or_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ready.db").to_str().unwrap().to_string();
        let mut writer = QuipuBackend::writable(Store::open(&path).unwrap(), GRAPH).unwrap();
        let shared = create(&mut writer, 1, "2");
        let steady = create(&mut writer, 2, "1");
        let moved = create(&mut writer, 3, "3");
        for (second, id) in [(4, &steady), (5, &moved)] {
            engine::dep_add(&mut writer, &ctx(second), id, &shared, "blocks").unwrap();
        }
        let mut cached = QuipuBackend::read_only(Store::open(&path).unwrap(), GRAPH);
        cached.set_read_memo(true);
        let (steady, moved) = (steady.as_str(), moved.as_str());

        let exact = |p: &str| Filter {
            priority: Some(p.into()),
            ..Default::default()
        };
        let at_most = |p: &str| Filter {
            priority_max: Some(p.into()),
            ..Default::default()
        };
        let at_least = |p: &str| Filter {
            priority_min: Some(p.into()),
            ..Default::default()
        };
        // Unfiltered, each exact priority the edit touches, and both bounds.
        let cases = |[all, p0, p1, p3, max1, min1]: [Vec<&'static str>; 6]| {
            let id = |name: &str| if name == "steady" { steady } else { moved };
            let ids = |names: Vec<&str>| names.into_iter().map(id).collect::<Vec<_>>();
            [
                (Filter::default(), "", ids(all)),
                (exact("0"), "FILTER(?priority = 0)", ids(p0)),
                (exact("1"), "FILTER(?priority = 1)", ids(p1)),
                (exact("3"), "FILTER(?priority = 3)", ids(p3)),
                (at_most("1"), "FILTER(?priority <= 1)", ids(max1)),
                (at_least("1"), "FILTER(?priority >= 1)", ids(min1)),
            ]
        };

        // While the prerequisite is open, neither dependent is ready.
        let only_shared = [(Filter::default(), "", vec![shared.as_str()])];
        assert_reads(&path, &cached, &only_shared);

        engine::close(
            &mut writer,
            &ctx(6),
            std::slice::from_ref(&shared),
            Some("done"),
            false,
        )
        .unwrap();
        let before = cases([
            vec!["steady", "moved"],
            vec![],
            vec!["steady"],
            vec!["moved"],
            vec!["steady"],
            vec!["steady", "moved"],
        ]);
        assert_reads(&path, &cached, &before);

        let head = cached.store().transaction_head().unwrap();
        let edit = UpdateReq {
            priority: Some("0".into()),
            ..Default::default()
        };
        engine::update(&mut writer, &ctx(7), &[moved.to_string()], &edit).unwrap();
        assert!(cached.store().transaction_head().unwrap() > head);
        let after = cases([
            vec!["moved", "steady"],
            vec!["moved"],
            vec!["steady"],
            vec![],
            vec!["moved", "steady"],
            vec!["steady"],
        ]);
        assert_reads(&path, &cached, &after);
    }
}
