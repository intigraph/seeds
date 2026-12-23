use seeds::backend::{Backend, Ctx, SeedWrite, WriteBatch};
use seeds::engine::{self, CreateReq};
use seeds::quipu_backend::QuipuBackend;

fn board() -> (QuipuBackend, Ctx) {
    (
        QuipuBackend::in_memory("urn:test:hauls").unwrap(),
        Ctx {
            now: "2026-12-01T00:00:00Z".into(),
            actor: "tester".into(),
            prefix: "sd".into(),
            claims: Default::default(),
        },
    )
}

#[cfg(feature = "shacl")]
#[test]
fn remote_gate_accepts_haul_plan_and_membership() {
    let (mut b, c, ids) = members(&["a", "a"]);
    let group = haul::create(&mut b, &c, "Group", &ids, &[40], plan()).unwrap();
    let snapshot = b.snapshot(None).unwrap();
    let mut data = String::new();
    for id in ids.iter().chain([&group.id]) {
        let seed = snapshot.get(id).unwrap();
        seeds::validate::push_ntriples(&mut data, &seeds::vocab::item_iri(id), &seed.facts());
    }
    let gate = include_str!("../shapes/quipu-gate.shapes.ttl");
    assert!(quipu::validate_shapes(gate, &data).unwrap().conforms);
}

#[test]
fn membership_round_trip_preserves_board_and_readiness() {
    let (mut b, c, member_ids) = members(&["a", "a"]);
    let ids = |b: &QuipuBackend| {
        let list = engine::list(b, &Default::default(), None).unwrap();
        let ready = engine::ready(b, &c, &Default::default(), None).unwrap();
        let count = engine::count(b, &Default::default(), None).unwrap();
        (
            seeds::output::list_json(&list),
            seeds::output::list_json(&ready),
            count.total,
        )
    };
    let mut before = ids(&b);
    assert_eq!(before.2, 2);
    let haul = haul::create(&mut b, &c, "Group", &member_ids, &[], plan()).unwrap();
    assert!(engine::dep_remove(&mut b, &c, &member_ids[0], &haul.id, "in-haul").is_err());
    let snap = b
        .snapshot_dependents(std::slice::from_ref(&haul.id))
        .unwrap();
    let read = snap.get(&member_ids[0]).unwrap();
    assert!(read.has_dep(&haul.id, "in-haul"));
    assert_eq!(read.parent, None);
    assert!(read.blocked_on.is_empty());
    for output in [&mut before.0, &mut before.1] {
        for issue in output["issues"].as_array_mut().unwrap() {
            issue["dependency_count"] = 1.into();
            issue["revision"] = 2.into();
        }
    }
    assert_eq!(ids(&b), before);
}

use seeds::error::Result;
use seeds::haul::{self, Config, Edit, Harness, Plan};
use seeds::model::{Obj, Snapshot};

fn members(repos: &[&str]) -> (QuipuBackend, Ctx, Vec<String>) {
    let (mut b, c) = board();
    let ids = repos
        .iter()
        .enumerate()
        .map(|(i, r)| {
            engine::create(
                &mut b,
                &c,
                &CreateReq {
                    title: format!("member {i}"),
                    labels: if r.is_empty() {
                        vec![]
                    } else {
                        vec![format!("repo:example/{r}")]
                    },
                    priority: Some(i.to_string()),
                    ..Default::default()
                },
            )
            .unwrap()
            .0
            .id
        })
        .collect();
    (b, c, ids)
}

fn plan() -> Plan {
    Config::default().plan()
}

fn refused(b: &mut QuipuBackend, c: &Ctx, ids: &[String], plan: Plan, reason: &str) {
    let before = b.snapshot(None).unwrap();
    let err = haul::create(b, c, "Title", ids, &[], plan).unwrap_err();
    assert!(err.to_string().contains(reason), "{err}");
    let after = b.snapshot(None).unwrap();
    assert_eq!(before.seeds, after.seeds);
    assert_eq!(before.tx, after.tx);
}

#[test]
fn closed_member() {
    let (mut b, c, ids) = members(&["a", "a"]);
    engine::close(&mut b, &c, &ids[..1], Some("finished"), false).unwrap();
    refused(&mut b, &c, &ids, plan(), "closed");
}

#[test]
fn already_in_an_open_haul() {
    let (mut b, c, ids) = members(&["a", "a", "a"]);
    haul::create(&mut b, &c, "One", &ids[..2], &[], plan()).unwrap();
    refused(&mut b, &c, &ids[1..], plan(), "already belongs");
}

#[test]
fn different_repositories() {
    let (mut b, c, ids) = members(&["a", "b"]);
    refused(&mut b, &c, &ids, plan(), "multiple repositories");
}

#[test]
fn missing_repository() {
    let (mut b, c, ids) = members(&["a", ""]);
    refused(&mut b, &c, &ids, plan(), "no repository");
}

#[test]
fn outside_blocker() {
    let (mut b, c, ids) = members(&["a", "a", "a"]);
    engine::dep_add(&mut b, &c, &ids[0], &ids[2], "blocks").unwrap();
    refused(&mut b, &c, &ids[..2], plan(), "outside the haul");
    engine::close(&mut b, &c, &ids[2..], Some("finished"), false).unwrap();
    haul::create(&mut b, &c, "Unblocked", &ids[..2], &[], plan()).unwrap();
}

#[test]
fn reversed_blockers() {
    let (mut b, c, mut ids) = members(&["a", "a"]);
    engine::dep_add(&mut b, &c, &ids[0], &ids[1], "blocks").unwrap();
    refused(&mut b, &c, &ids, plan(), "must precede");
    ids.reverse();
    haul::create(&mut b, &c, "In order", &ids, &[], plan()).unwrap();
}

#[test]
fn one_member() {
    let (mut b, c, ids) = members(&["a"]);
    refused(&mut b, &c, &ids, plan(), "at least two");
}

#[test]
fn duplicate_member() {
    let (mut b, c, mut ids) = members(&["a"]);
    ids.push(ids[0].clone());
    refused(&mut b, &c, &ids, plan(), "duplicate member");
}

#[test]
fn harness_ceiling() {
    let (mut b, c, ids) = members(&["a", "a", "a", "a"]);
    let claude = Config {
        harness: Harness::Claude,
        ..Default::default()
    }
    .plan();
    refused(&mut b, &c, &ids[..3], claude.clone(), "ceiling of 2");
    refused(&mut b, &c, &ids, plan(), "ceiling of 3");
    haul::create(&mut b, &c, "Fits", &ids[..2], &[], claude).unwrap();
}

#[test]
fn reserve_inside_budget() {
    let (mut b, c, ids) = members(&["a", "a"]);
    refused(
        &mut b,
        &c,
        &ids,
        Plan {
            window_k: 180,
            ..plan()
        },
        "by 1000 tokens",
    );
}

#[test]
fn order_and_estimate_round_trip_and_running_is_sealed() {
    let (mut b, c, mut ids) = members(&["a", "a", "a"]);
    ids.sort();
    ids.reverse();
    let group = haul::create(&mut b, &c, "Group", &ids[..2], &[40], plan()).unwrap();
    assert_eq!(group, haul::show(&b, &group.id).unwrap());
    assert_eq!(group.members[0].id, ids[0]);
    assert!(!group.members[0].defaulted);
    assert!(group.members[1].defaulted);
    let mut h = b.snapshot(None).unwrap().get(&group.id).unwrap().clone();
    let pred = seeds::vocab::seeds("haulState");
    h.extra.retain(|(p, _)| p != &pred);
    h.extra.insert((pred, Obj::Str("running".into())));
    h.revision += 1;
    b.commit(
        &WriteBatch {
            seeds: vec![SeedWrite {
                seed: h,
                expected_revision: Some(1),
            }],
            source: "test".into(),
            ..Default::default()
        },
        &c,
    )
    .unwrap();
    let err = haul::edit(&mut b, &c, &group.id, Edit::Add(&ids[2], None)).unwrap_err();
    assert!(err.to_string().contains("running"));
    assert_eq!(haul::show(&b, &group.id).unwrap().members, group.members);
}

#[test]
fn lost_revision_race_leaves_no_partial_haul() {
    struct Race(QuipuBackend);
    impl Backend for Race {
        fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
            self.0.snapshot(at)
        }
        fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
            self.0.ready_ids(at)
        }
        fn claims_of(&self, id: &str) -> Result<Vec<(u64, seeds::backend::Claims)>> {
            self.0.claims_of(id)
        }
        fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> Result<u64> {
            assert_eq!(batch.seeds.len(), 3);
            let mut stale = batch.clone();
            stale.seeds[2].expected_revision = Some(99);
            self.0.commit(&stale, ctx)
        }
    }
    let (b, c, ids) = members(&["a", "a"]);
    let before = b.snapshot(None).unwrap();
    let mut race = Race(b);
    let err = haul::create(&mut race, &c, "Group", &ids, &[], plan()).unwrap_err();
    assert_eq!(err.kind, seeds::error::ErrorKind::Conflict);
    assert_eq!(race.snapshot(None).unwrap().seeds, before.seeds);
}
