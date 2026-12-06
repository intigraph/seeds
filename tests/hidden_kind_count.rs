//! Hidden-kind notices must not hydrate the comment history on local readers.
#![allow(clippy::unwrap_used)]

use seeds::backend::{Backend, Ctx, WriteBatch};
use seeds::engine::{self, CreateReq, Filter, HiddenKindReq, ListReq, ReadyReq};
use seeds::model::Comment;
use seeds::quipu_backend::{QuipuBackend, ReadPhase};
use std::cell::Cell;

thread_local! {
    static WHOLE_READS: Cell<usize> = const { Cell::new(0) };
}

fn observe(phase: ReadPhase, begin: bool) {
    if begin && matches!(phase, ReadPhase::WholeQuery) {
        WHOLE_READS.with(|n| n.set(n.get() + 1));
    }
}

struct Whole<'a>(&'a QuipuBackend);
impl Backend for Whole<'_> {
    fn snapshot(&self, at: Option<u64>) -> seeds::error::Result<seeds::model::Snapshot> {
        self.0.snapshot(at)
    }
    fn ready_ids(&self, at: Option<u64>) -> seeds::error::Result<Vec<String>> {
        self.0.ready_ids(at)
    }
    fn claims_of(&self, id: &str) -> seeds::error::Result<Vec<(u64, seeds::backend::Claims)>> {
        self.0.claims_of(id)
    }
    fn commit(&mut self, _: &WriteBatch, _: &Ctx) -> seeds::error::Result<u64> {
        unreachable!("read-only oracle")
    }
}

#[test]
fn local_hidden_counts_preserve_model_without_reading_comments() {
    let mut b = QuipuBackend::in_memory("urn:test:hidden-count").unwrap();
    let c = Ctx {
        now: "2026-01-01T00:00:00Z".into(),
        actor: "tester".into(),
        prefix: "sd".into(),
        claims: Default::default(),
    };
    let mut ids = Vec::new();
    for (kind, status, ephemeral, label) in [
        ("ask", "open", false, "selected"),
        ("ops", "open", false, "selected"),
        ("ask", "closed", false, "selected"),
        ("ops", "deferred", false, "selected"),
        ("ask", "open", true, "selected"),
        ("ops", "open", false, "other"),
        ("task", "open", false, "selected"),
    ] {
        ids.push(
            engine::create(
                &mut b,
                &c,
                &CreateReq {
                    title: "count fixture".into(),
                    issue_type: Some(kind.into()),
                    status: (status != "closed").then(|| status.into()),
                    ephemeral,
                    labels: vec![label.into()],
                    default: (kind == "ask").then(|| "Continue".into()),
                    expires_at: (kind == "ask").then(|| "2027-01-01T00:00:00Z".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .0
            .id,
        );
        if status == "closed" {
            engine::close(
                &mut b,
                &c,
                &ids[ids.len() - 1..],
                Some("fixture closed"),
                false,
            )
            .unwrap();
        }
    }
    engine::dep_add(&mut b, &c, &ids[1], &ids[6], "blocks").unwrap();
    engine::dep_add(&mut b, &c, &ids[5], &ids[0], "parent-child").unwrap();
    let historical = b.snapshot(None).unwrap().tx;
    let comments = (1..=128)
        .map(|index| Comment {
            seed: ids[0].clone(),
            index,
            author: c.actor.clone(),
            text: "comment body ".repeat(1024),
            created_at: c.now.clone(),
            extra: Default::default(),
        })
        .collect();
    b.commit(
        &WriteBatch {
            comments,
            source: "test".into(),
            ..Default::default()
        },
        &c,
    )
    .unwrap();
    assert_eq!(b.snapshot(None).unwrap().comments.len(), 128);
    let mut requests = Vec::new();
    for labels in [vec![], vec!["selected".into()], vec!["absent".into()]] {
        let filter = Filter {
            labels,
            ..Default::default()
        };
        for all in [false, true] {
            for deferred in [false, true] {
                requests.push(HiddenKindReq::List(ListReq {
                    filter: filter.clone(),
                    all,
                    deferred,
                    ..Default::default()
                }));
            }
        }
        for include_deferred in [false, true] {
            requests.push(HiddenKindReq::Ready(
                ReadyReq {
                    filter: filter.clone(),
                    include_deferred,
                    ..Default::default()
                },
                c.now.clone(),
            ));
        }
    }
    requests.push(HiddenKindReq::Ready(
        ReadyReq {
            filter: Filter {
                parent: Some(ids[0].clone()),
                ..Default::default()
            },
            recursive: true,
            ..Default::default()
        },
        c.now.clone(),
    ));
    requests.push(HiddenKindReq::List(ListReq {
        filter: Filter {
            status: Some("closed".into()),
            ..Default::default()
        },
        ..Default::default()
    }));
    let expected: Vec<_> = requests
        .iter()
        .map(|r| engine::hidden_kind_count(&Whole(&b), r, None).unwrap())
        .collect();
    WHOLE_READS.with(|n| n.set(0));
    b.set_read_observer(Some(observe));
    let started = std::time::Instant::now();
    for (request, expected) in requests.iter().zip(expected) {
        assert_eq!(
            engine::hidden_kind_count(&b, request, None).unwrap(),
            expected,
            "{request:?}"
        );
    }
    eprintln!(
        "hidden-count requests={} elapsed={:?} whole_graph_reads={}",
        requests.len(),
        started.elapsed(),
        WHOLE_READS.with(Cell::get)
    );
    assert_eq!(
        WHOLE_READS.with(Cell::get),
        0,
        "current hidden count hydrated the whole graph"
    );
    // Historical reads retain the temporal snapshot path.
    assert_eq!(
        engine::hidden_kind_count(&b, &requests[0], Some(historical)).unwrap(),
        engine::hidden_kind_count(&Whole(&b), &requests[0], Some(historical)).unwrap()
    );
    assert!(WHOLE_READS.with(Cell::get) > 0);
}
