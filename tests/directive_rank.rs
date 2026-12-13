//! Directive ranking before pagination, using the actual embedded query engine.
#![allow(clippy::unwrap_used)]
use seeds::backend::{Backend, Ctx, WriteBatch};
use seeds::engine::{self, CreateReq, ReadyReq};
use seeds::quipu_backend::QuipuBackend;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen_test::wasm_bindgen_test as test;

const GRAPH: &str = "https://seeds.local/project/test";
fn ctx(n: u32) -> Ctx {
    Ctx {
        now: format!("2026-12-01T00:00:{n:02}Z"),
        actor: "tester".into(),
        prefix: "test".into(),
        claims: Default::default(),
    }
}
fn create(b: &mut QuipuBackend, n: u32, directive: bool, epic: bool) -> String {
    engine::create(
        b,
        &ctx(n),
        &CreateReq {
            title: format!("work {n}"),
            labels: if directive {
                vec!["stiwi-directive".into()]
            } else {
                vec![]
            },
            issue_type: Some(if epic { "epic".into() } else { "task".into() }),
            ..Default::default()
        },
    )
    .unwrap()
    .0
    .id
}
#[test]
fn directive_label_wins_before_limit_but_alternate_sort_keeps_age() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let old = create(&mut b, 1, false, false);
    let linked = create(&mut b, 2, true, false);
    let req = ReadyReq {
        limit: Some(1),
        ..Default::default()
    };
    assert_eq!(
        engine::ready(&b, &ctx(3), &req, None).unwrap().issues[0].id,
        linked
    );
    let req = ReadyReq {
        sort: Some("oldest".into()),
        ..req
    };
    assert_eq!(
        engine::ready(&b, &ctx(3), &req, None).unwrap().issues[0].id,
        old
    );
}
#[test]
fn label_on_explicit_parent_outside_candidate_filter_is_inherited() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let _old = create(&mut b, 1, false, false);
    let parent = create(&mut b, 2, true, true);
    let child = create(&mut b, 3, false, false);
    engine::dep_add(&mut b, &ctx(4), &child, &parent, "parent-child").unwrap();
    let mut req = ReadyReq {
        limit: Some(1),
        ..Default::default()
    };
    req.filter.issue_type = Some("task".into());
    assert_eq!(
        engine::ready(&b, &ctx(5), &req, None).unwrap().issues[0].id,
        child
    );
}
struct Unavailable {
    inner: QuipuBackend,
    reads: std::cell::Cell<usize>,
}
impl Backend for Unavailable {
    fn snapshot(&self, at: Option<u64>) -> seeds::error::Result<seeds::model::Snapshot> {
        self.inner.snapshot(at)
    }
    fn ready_ids(&self, at: Option<u64>) -> seeds::error::Result<Vec<String>> {
        self.inner.ready_ids(at)
    }
    fn claims_of(&self, id: &str) -> seeds::error::Result<Vec<(u64, seeds::backend::Claims)>> {
        self.inner.claims_of(id)
    }
    fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> seeds::error::Result<u64> {
        self.inner.commit(batch, ctx)
    }
    fn directive_rank_evidence(
        &self,
    ) -> seeds::error::Result<Option<seeds::directive_rank::Evidence>> {
        self.reads.set(self.reads.get() + 1);
        Err(seeds::error::SdError::failed("unavailable"))
    }
}
#[test]
fn evidence_error_keeps_ready_successful_and_ordinary_order() {
    let mut inner = QuipuBackend::in_memory(GRAPH).unwrap();
    let old = create(&mut inner, 1, false, false);
    let _new = create(&mut inner, 2, true, false);
    let b = Unavailable {
        inner,
        reads: std::cell::Cell::new(0),
    };
    let page = engine::ready(&b, &ctx(3), &ReadyReq::default(), None).unwrap();
    assert_eq!(page.issues[0].id, old);
    assert_eq!(b.reads.get(), 1);
}
#[test]
fn alternate_sort_does_not_request_current_directive_evidence() {
    let b = Unavailable {
        inner: QuipuBackend::in_memory(GRAPH).unwrap(),
        reads: std::cell::Cell::new(0),
    };
    engine::ready(
        &b,
        &ctx(3),
        &ReadyReq {
            sort: Some("oldest".into()),
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(b.reads.get(), 0);
}

/// A typed operator Directive tracking `id`, written outside the board graph
/// (the root graph here; a camayoc plane in production).
fn typed_directive(b: &mut QuipuBackend, id: &str) {
    use quipu::{Datum, Op, Value};
    let aegis = seeds::vocab::AEGIS;
    let store = b.store_mut();
    let term = |iri: String| store.intern(&iri).unwrap();
    let directive = term(format!("{aegis}stiwi-directive-test-typed"));
    let rdf_type = term("http://www.w3.org/1999/02/22-rdf-syntax-ns#type".into());
    let class = term(format!("{aegis}Directive"));
    let tracked_by = term(format!("{aegis}trackedBy"));
    let target = term(format!("{aegis}{id}"));
    let fact = |attribute, value| Datum {
        entity: directive,
        attribute,
        value: Value::Ref(value),
        valid_from: "2026-12-01T00:00:00Z".into(),
        valid_to: None,
        op: Op::Assert,
    };
    store
        .transact_to_graph(
            &[fact(rdf_type, class), fact(tracked_by, target)],
            "2026-12-01T00:00:00Z",
            None,
            None,
            0,
        )
        .unwrap();
}

fn ids(page: &engine::Page) -> Vec<String> {
    page.issues.iter().map(|s| s.id.clone()).collect()
}

#[test]
fn typed_links_rank_on_a_full_store_and_are_unknown_on_a_board_projection() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let old = create(&mut b, 1, false, false);
    let labelled = create(&mut b, 2, true, false);
    let typed = create(&mut b, 3, false, false);
    typed_directive(&mut b, &typed);

    // Positive control: a store holding every graph sees the typed link.
    let evidence = b.directive_rank_evidence().unwrap().unwrap();
    assert!(!evidence.typed_unknown);
    assert!(evidence.targets.contains(&typed));
    let page = engine::ready(&b, &ctx(4), &ReadyReq::default(), None).unwrap();
    assert_eq!(
        ids(&page),
        vec![labelled.clone(), typed.clone(), old.clone()]
    );
    assert!(!page.directive_partial);

    // A board-only projection cannot see typed links: UNKNOWN, never empty.
    // Known label evidence still orders; the typed-only seed falls back.
    b.set_board_scope_only(true);
    let evidence = b.directive_rank_evidence().unwrap().unwrap();
    assert!(evidence.typed_unknown);
    assert!(!evidence.targets.contains(&typed));
    let page = engine::ready(&b, &ctx(4), &ReadyReq::default(), None).unwrap();
    assert_eq!(ids(&page), vec![labelled, old, typed]);
    assert!(page.directive_partial);
}

#[test]
fn an_alternate_sort_is_never_marked_partial() {
    let mut inner = QuipuBackend::in_memory(GRAPH).unwrap();
    let _ = create(&mut inner, 1, true, false);
    inner.set_board_scope_only(true);
    // An alternate sort never reads directive evidence, so it is not partial.
    let req = ReadyReq {
        sort: Some("oldest".into()),
        ..Default::default()
    };
    assert!(
        !engine::ready(&inner, &ctx(2), &req, None)
            .unwrap()
            .directive_partial
    );
}

#[test]
fn a_board_projection_ranks_typed_links_a_client_hands_it() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let old = create(&mut b, 1, false, false);
    let labelled = create(&mut b, 2, true, false);
    let typed = create(&mut b, 3, false, false);
    b.set_board_scope_only(true);
    b.set_typed_directive(Some(([typed.clone()].into_iter().collect(), 42)));
    let page = engine::ready(&b, &ctx(4), &ReadyReq::default(), None).unwrap();
    assert_eq!(
        ids(&page),
        vec![labelled.clone(), typed.clone(), old.clone()]
    );
    assert!(!page.directive_partial);
    assert_eq!(page.directive_typed_age_s, Some(42));
    // Cleared again, typed is UNKNOWN: label-only and partial.
    b.set_typed_directive(None);
    let page = engine::ready(&b, &ctx(4), &ReadyReq::default(), None).unwrap();
    assert_eq!(ids(&page), vec![labelled, old, typed]);
    assert!(page.directive_partial);
    assert_eq!(page.directive_typed_age_s, None);
}

#[test]
fn packed_board_rows_decode_exact_items_only() {
    let mut e = seeds::directive_rank::Evidence::default();
    e.add_board("l sd-1").unwrap();
    e.add_board("l a%20b").unwrap();
    e.add_board("l ").unwrap(); // a target outside the item namespace
    e.add_board("p sd-1.2 sd-1").unwrap();
    e.add_board("p  sd-1").unwrap();
    assert_eq!(
        e.targets.iter().cloned().collect::<Vec<_>>(),
        vec!["a b".to_string(), "sd-1".to_string()]
    );
    assert_eq!(e.parents.len(), 1);
    assert!(e.parents["sd-1.2"].contains("sd-1"));
    for bad in ["", "x sd-1", "l a b", "p a", "p a b c"] {
        assert!(e.add_board(bad).is_err(), "{bad:?}");
    }
    e.add_typed("http://aegis.gastown.local/ontology/aegis-7vw8");
    e.add_typed("http://example.org/not-an-item");
    assert!(e.targets.contains("aegis-7vw8"));
    assert_eq!(e.targets.len(), 3);
}
