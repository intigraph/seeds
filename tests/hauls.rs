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

#[test]
fn membership_round_trip_preserves_board_and_readiness() {
    let (mut b, c) = board();
    let (mut seed, _) = engine::create(
        &mut b,
        &c,
        &CreateReq {
            title: "Member".into(),
            ..Default::default()
        },
    )
    .unwrap();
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
    assert_eq!(before.2, 1);
    let (haul, _) = engine::create(
        &mut b,
        &c,
        &CreateReq {
            title: "Group".into(),
            issue_type: Some("haul".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(engine::dep_add(&mut b, &c, &seed.id, &haul.id, "in-haul").is_err());
    seed.add_dep(&haul.id, "in-haul");
    seed.revision += 1;
    b.commit(
        &WriteBatch {
            seeds: vec![SeedWrite {
                seed: seed.clone(),
                expected_revision: Some(1),
            }],
            source: "test".into(),
            ..Default::default()
        },
        &c,
    )
    .unwrap();
    let snap = b
        .snapshot_dependents(std::slice::from_ref(&haul.id))
        .unwrap();
    let read = snap.get(&seed.id).unwrap();
    assert!(read.has_dep(&haul.id, "in-haul"));
    assert_eq!(read.parent, None);
    assert!(read.blocked_on.is_empty());
    for output in [&mut before.0, &mut before.1] {
        output["issues"][0]["dependency_count"] = 1.into();
        output["issues"][0]["revision"] = 2.into();
    }
    assert_eq!(ids(&b), before);
}
