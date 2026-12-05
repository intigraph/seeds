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
