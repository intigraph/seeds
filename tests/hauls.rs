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
    haul::start(&mut b, &c, &group.id, "worker").unwrap();
    let actuals=serde_json::json!({"members":[{"id":ids[0],"outcome":"failed"},{"id":ids[1],"outcome":"blocked"}]}).to_string();
    haul::finish(
        &mut b,
        &c,
        &group.id,
        Finish {
            state: State::HandedOff,
            reason: Some(Reason::Failing),
            force: Some("lost"),
            actuals: Some(&actuals),
            ..done()
        },
        std::slice::from_ref(&c.actor),
    )
    .unwrap();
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

use haul::{Finish, Reason, State};

fn done() -> Finish<'static> {
    Finish {
        job: Some("worker"),
        state: State::Done,
        reason: None,
        force: None,
        actuals: None,
    }
}

#[test]
fn owner_transitions_and_retries() {
    let (mut b, c, ids) = members(&["a", "a"]);
    let id = haul::create(&mut b, &c, "group", &ids, &[], plan())
        .unwrap()
        .id;
    assert!(haul::finish(&mut b, &c, &id, done(), &[]).is_err());
    assert!(haul::start(&mut b, &c, &id, " ").is_err());
    let running = haul::start(&mut b, &c, &id, "worker").unwrap();
    let snap = b.snapshot(None).unwrap();
    assert_eq!(haul::start(&mut b, &c, &id, "worker").unwrap(), running);
    assert!(haul::start(&mut b, &c, &id, "other").is_err());
    for bad in [
        Finish {
            job: Some("other"),
            ..done()
        },
        Finish {
            job: None,
            ..done()
        },
        Finish {
            reason: Some(Reason::Context),
            ..done()
        },
        Finish {
            state: State::HandedOff,
            ..done()
        },
        Finish {
            force: Some("lost"),
            ..done()
        },
        Finish {
            state: State::Ready,
            ..done()
        },
    ] {
        assert!(haul::finish(&mut b, &c, &id, bad, &[]).is_err());
    }
    assert_eq!(snap.tx, b.snapshot(None).unwrap().tx);
    let ended = haul::finish(&mut b, &c, &id, done(), &[]).unwrap();
    assert_eq!(ended.state, State::Done);
    let after = b.snapshot(None).unwrap();
    assert_eq!(after.get(&id).unwrap().status, "closed");
    for member in ids {
        assert_eq!(snap.get(&member).unwrap(), after.get(&member).unwrap());
    }
    assert_eq!(ended, haul::finish(&mut b, &c, &id, done(), &[]).unwrap());
    assert!(haul::start(&mut b, &c, &id, "worker").is_err());
    assert!(haul::finish(
        &mut b,
        &c,
        &id,
        Finish {
            state: State::HandedOff,
            reason: Some(Reason::Blocked),
            ..done()
        },
        &[]
    )
    .is_err());
    assert_eq!(after.tx, b.snapshot(None).unwrap().tx);
}

#[test]
fn start_rechecks_members() {
    let (mut b, c, ids) = members(&["a", "a", "a"]);
    let id = haul::create(&mut b, &c, "group", &ids[..2], &[], plan())
        .unwrap()
        .id;
    engine::dep_add(&mut b, &c, &ids[0], &ids[2], "blocks").unwrap();
    assert!(haul::start(&mut b, &c, &id, "worker")
        .unwrap_err()
        .to_string()
        .contains("outside"));
    engine::close(&mut b, &c, &ids[1..], Some("finished"), false).unwrap();
    assert!(haul::start(&mut b, &c, &id, "worker")
        .unwrap_err()
        .to_string()
        .contains("closed"));
    assert_eq!(haul::show(&b, &id).unwrap().state, State::Ready);
}

#[test]
fn forced_handoff_is_audited_and_releases_members() {
    let (mut b, c, ids) = members(&["a", "a"]);
    let id = haul::create(&mut b, &c, "group", &ids, &[], plan())
        .unwrap()
        .id;
    haul::start(&mut b, &c, &id, "worker").unwrap();
    let lead = Ctx {
        actor: "supervisor".into(),
        ..c.clone()
    };
    let leads = [lead.actor.clone()];
    let forced = Finish {
        job: None,
        state: State::HandedOff,
        reason: Some(Reason::Failing),
        force: Some("runner lost"),
        actuals: None,
    };
    assert!(haul::finish(&mut b, &c, &id, forced, &leads).is_err());
    assert!(haul::finish(
        &mut b,
        &lead,
        &id,
        Finish {
            reason: Some(Reason::Yield),
            ..forced
        },
        &leads
    )
    .is_err());
    assert!(haul::finish(
        &mut b,
        &lead,
        &id,
        Finish {
            force: Some(" "),
            ..forced
        },
        &leads
    )
    .is_err());
    let before = b.snapshot(None).unwrap();
    let ended = haul::finish(&mut b, &lead, &id, forced, &leads).unwrap();
    assert_eq!(ended.forced_by.as_deref(), Some("supervisor"));
    assert_eq!(ended.force.as_deref(), Some("runner lost"));
    let after = b.snapshot(None).unwrap();
    assert_eq!(after.get(&id).unwrap().status, "closed");
    for member in &ids {
        assert_eq!(before.get(member).unwrap(), after.get(member).unwrap());
    }
    assert_eq!(
        ended,
        haul::finish(&mut b, &lead, &id, forced, &leads).unwrap()
    );
    haul::create(&mut b, &c, "again", &ids, &[], plan()).unwrap();
    assert_eq!(ended, haul::show(&b, &id).unwrap());
}

#[test]
fn racing_start_checks_revision_without_board_reads() {
    struct Race(QuipuBackend, Option<String>);
    impl Backend for Race {
        fn snapshot(&self, _: Option<u64>) -> Result<Snapshot> {
            panic!("whole board")
        }
        fn snapshot_seeds(&self, ids: &[String]) -> Result<Snapshot> {
            self.0.snapshot_seeds(ids)
        }
        fn snapshot_dependents(&self, ids: &[String]) -> Result<Snapshot> {
            self.0.snapshot_dependents(ids)
        }
        fn ready_ids(&self, _: Option<u64>) -> Result<Vec<String>> {
            unreachable!()
        }
        fn claims_of(&self, _: &str) -> Result<Vec<(u64, seeds::backend::Claims)>> {
            unreachable!()
        }
        fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> Result<u64> {
            let winner = Ctx {
                actor: "another".into(),
                ..ctx.clone()
            };
            if let Some(member) = &self.1 {
                engine::close(
                    &mut self.0,
                    &winner,
                    std::slice::from_ref(member),
                    Some("finished"),
                    false,
                )
                .unwrap();
            } else {
                haul::start(&mut self.0, &winner, &batch.seeds[0].seed.id, "first").unwrap();
            }
            self.0.commit(batch, ctx)
        }
    }
    let (mut b, c, ids) = members(&["a", "a"]);
    let id = haul::create(&mut b, &c, "group", &ids, &[], plan())
        .unwrap()
        .id;
    let mut race = Race(b, None);
    assert_eq!(
        haul::start(&mut race, &c, &id, "second").unwrap_err().kind,
        seeds::error::ErrorKind::Conflict
    );
    assert_eq!(
        haul::show(&race, &id).unwrap().job.as_deref(),
        Some("first")
    );
    haul::finish(
        &mut race.0,
        &c,
        &id,
        Finish {
            job: Some("first"),
            ..done()
        },
        &[],
    )
    .unwrap();
    let next = haul::create(&mut race.0, &c, "next", &ids, &[], plan())
        .unwrap()
        .id;
    race.1 = Some(ids[0].clone());
    assert_eq!(
        haul::start(&mut race, &c, &next, "third").unwrap_err().kind,
        seeds::error::ErrorKind::Conflict
    );
    assert_eq!(haul::show(&race, &next).unwrap().state, State::Ready);
}

#[test]
fn actuals_are_bounded_and_part_of_finish_identity() {
    use serde_json::json;
    let (mut b, c, ids) = members(&["a", "a"]);
    let id = haul::create(&mut b, &c, "group", &ids, &[], plan())
        .unwrap()
        .id;
    haul::start(&mut b, &c, &id, "worker").unwrap();
    let members = json!([{"id":ids[0],"outcome":"done"},{"id":ids[1],"outcome":"blocked"}]);
    let before = b.snapshot(None).unwrap();
    for bad in [
        json!({"members":[]}),
        json!({"members":[members[0],members[0]]}),
        json!({"members":[members[0],{"id":"outside","outcome":"failed"}]}),
        json!({"members":[members[0],{"id":ids[1],"outcome":"other"}]}),
        json!({"members":[members[0],{"id":ids[1],"outcome":"failed","context_before":-1}]}),
        json!({"members":members,"wall_seconds":4294967296u64}),
        json!({"members":members,"pr_urls":["file:///path"]}),
        json!({"members":members,"unknown":0}),
    ] {
        assert!(
            haul::finish(
                &mut b,
                &c,
                &id,
                Finish {
                    actuals: Some(&bad.to_string()),
                    ..done()
                },
                &[]
            )
            .is_err(),
            "{bad}"
        );
    }
    assert_eq!(before.tx, b.snapshot(None).unwrap().tx);
    let input = json!({"members":members}).to_string();
    let request = Finish {
        actuals: Some(&input),
        state: State::HandedOff,
        reason: Some(Reason::Context),
        ..done()
    };
    let ended = haul::finish(&mut b, &c, &id, request, &[]).unwrap();
    assert_eq!(ended, haul::show(&b, &id).unwrap());
    assert!(haul::finish(
        &mut b,
        &c,
        &id,
        Finish {
            actuals: None,
            ..request
        },
        &[]
    )
    .is_err());
    assert!(haul::finish(
        &mut b,
        &c,
        &id,
        Finish {
            reason: Some(Reason::Oversize),
            ..request
        },
        &[]
    )
    .is_err());
    haul::create(&mut b, &c, "next", &ids, &[], plan()).unwrap();
}

#[test]
fn ready_hauls_active_and_historical_membership() {
    let (mut b, c, ids) = members(&["a", "a", "a"]);
    let group = haul::create(&mut b, &c, "Group", &ids[..2], &[], plan()).unwrap();
    let read = |b: &QuipuBackend| engine::ready_hauls(b, &c, &Default::default(), None).unwrap();
    assert_eq!(read(&b).0.total, 2);
    haul::start(&mut b, &c, &group.id, "worker").unwrap();
    let (page, bound) = read(&b);
    assert!(bound.is_empty());
    assert_eq!(page.total, 1);
    assert_eq!(page.issues[0].id, ids[2]);
    haul::finish(
        &mut b,
        &c,
        &group.id,
        Finish {
            job: Some("worker"),
            ..done()
        },
        &[],
    )
    .unwrap();
    assert_eq!(read(&b).0.total, 3);
    let next = haul::create(&mut b, &c, "Next", &ids[..2], &[], plan()).unwrap();
    assert!(read(&b).1.contains_key(&next.id));
    engine::dep_add(&mut b, &c, &ids[0], &ids[2], "blocks").unwrap();
    let (page, bound) = read(&b);
    assert_eq!(page.total, 1);
    assert!(bound.is_empty());
    assert_eq!(page.issues[0].id, ids[2]);
}

#[test]
fn ready_hauls_refuse_incomplete_or_inconsistent_reads() {
    use seeds::backend::{Claims, SeedQuery};
    use seeds::error::SdError;

    #[derive(Clone, Copy)]
    enum Fault {
        None,
        Missing,
        Truncated,
        Unavailable,
        Stale,
        Slot,
        Unproven,
    }
    struct Scoped<'a> {
        board: &'a QuipuBackend,
        group: &'a str,
        tail: &'a str,
        fault: Fault,
    }
    impl Backend for Scoped<'_> {
        fn scoped_reads(&self) -> bool {
            true
        }
        fn snapshot(&self, _: Option<u64>) -> Result<Snapshot> {
            panic!("whole board read")
        }
        fn snapshot_seeds(&self, ids: &[String]) -> Result<Snapshot> {
            let mut snap = self.board.snapshot_seeds(ids)?;
            if matches!(self.fault, Fault::Missing) {
                snap.seeds.remove(self.group);
            }
            if matches!(self.fault, Fault::Slot) {
                if let Some(s) = snap.seeds.get_mut(self.tail) {
                    s.extra
                        .retain(|(p, _)| p != &seeds::vocab::seeds("haulSlot"));
                }
            }
            Ok(snap)
        }
        fn snapshot_where(&self, q: &SeedQuery) -> Result<Snapshot> {
            assert!(q.statuses.is_some());
            self.board.snapshot_where(q)
        }
        fn snapshot_dependents(&self, ids: &[String]) -> Result<Snapshot> {
            let mut snap = self.board.snapshot_dependents(ids)?;
            if ids.iter().any(|id| id == self.group) {
                match self.fault {
                    Fault::Truncated => {
                        snap.seeds.remove(self.tail);
                    }
                    Fault::Unavailable => return Err(SdError::failed("membership unavailable")),
                    Fault::Stale => snap.seeds.get_mut(self.tail).unwrap().revision += 1,
                    Fault::Slot => snap
                        .seeds
                        .get_mut(self.tail)
                        .unwrap()
                        .extra
                        .retain(|(p, _)| p != &seeds::vocab::seeds("haulSlot")),
                    _ => (),
                }
            }
            Ok(snap)
        }
        fn haul_member_edges(
            &self,
            ids: &[String],
        ) -> Result<std::collections::BTreeSet<(String, String)>> {
            if matches!(self.fault, Fault::Unproven) {
                return Err(SdError::failed("membership proof unavailable"));
            }
            self.board.haul_member_edges(ids)
        }
        fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
            self.board.ready_ids(at)
        }
        fn claims_of(&self, _: &str) -> Result<Vec<(u64, Claims)>> {
            unreachable!()
        }
        fn commit(&mut self, _: &WriteBatch, _: &Ctx) -> Result<u64> {
            unreachable!()
        }
    }
    let (mut b, c, ids) = members(&["a", "a", "a"]);
    let group = haul::create(&mut b, &c, "Group", &ids[..2], &[], plan()).unwrap();
    let req = engine::ReadyReq {
        filter: engine::Filter {
            issue_type: Some("task".into()),
            ..Default::default()
        },
        limit: Some(1),
        ..Default::default()
    };
    let read = |fault| {
        engine::ready_hauls(
            &Scoped {
                board: &b,
                group: &group.id,
                tail: &ids[1],
                fault,
            },
            &c,
            &req,
            None,
        )
    };
    let (page, bound) = read(Fault::None).unwrap();
    assert_eq!(page.issues[0].id, ids[2]);
    assert!(bound.is_empty());
    for fault in [
        Fault::Missing,
        Fault::Truncated,
        Fault::Unavailable,
        Fault::Stale,
        Fault::Slot,
        Fault::Unproven,
    ] {
        assert!(read(fault).is_err());
    }

    // A blocked tail is no ready candidate, so only the stored edges can show
    // that a truncated read left a valid-looking prefix behind.
    for size in [2, 3] {
        let (mut b, c, ids) = members(&["a", "a", "a", "a"]);
        let (outside, tail) = (&ids[size], &ids[size - 1]);
        let group = haul::create(&mut b, &c, "Group", &ids[..size], &[], plan()).unwrap();
        engine::dep_add(&mut b, &c, tail, outside, "blocks").unwrap();
        let read = |fault| {
            let board = Scoped {
                board: &b,
                group: &group.id,
                tail,
                fault,
            };
            engine::ready_hauls(&board, &c, &Default::default(), None)
        };
        let (page, bound) = read(Fault::None).unwrap();
        assert!(bound.is_empty());
        let rows: Vec<_> = page.issues.iter().map(|s| &s.id).collect();
        assert_eq!(rows, ids[size..].iter().collect::<Vec<_>>());
        let err = read(Fault::Truncated).unwrap_err();
        assert!(
            err.to_string().contains("membership is incomplete"),
            "{size}: {err}"
        );
    }
}

#[test]
fn ready_hauls_withdraws_and_restores_group_when_second_member_is_blocked() {
    let (mut b, c, ids) = members(&["a", "a", "a"]);
    let group = haul::create(&mut b, &c, "Group", &ids[..2], &[], plan()).unwrap();
    let read = |b: &QuipuBackend| engine::ready_hauls(b, &c, &Default::default(), None).unwrap();
    let (_, initial) = read(&b);

    engine::dep_add(&mut b, &c, &ids[1], &ids[2], "blocks").unwrap();
    let (page, bound) = read(&b);
    assert!(bound.is_empty());
    assert_eq!(page.total, 1);
    assert_eq!(page.issues.len(), 1);
    assert_eq!(page.issues[0].id, ids[2]);

    engine::dep_remove(&mut b, &c, &ids[1], &ids[2], "blocks").unwrap();
    let (page, bound) = read(&b);
    assert_eq!(page.total, 2);
    assert_eq!(page.issues.len(), 2);
    assert_eq!(page.issues[0].id, group.id);
    assert_eq!(page.issues[1].id, ids[2]);
    assert_eq!(bound.len(), 1);
    let restored = &bound[&group.id];
    assert_eq!(restored.len(), 2);
    let current = b.snapshot(None).unwrap();
    for (member, id) in restored.iter().zip(&ids[..2]) {
        assert_eq!(&member.id, id);
        assert_eq!(member.revision, current.seeds[id].revision);
    }
    assert!(restored[1].revision > initial[&group.id][1].revision);
}

#[test]
fn ready_hauls_pages_two_groups_without_splitting_members() {
    let (mut b, c, ids) = members(&["a"; 5]);
    // Both tails sort before their heads, and the loose item falls between the heads.
    for (id, rank) in ids.iter().zip(["3", "1", "5", "2", "4"]) {
        engine::update(
            &mut b,
            &c,
            std::slice::from_ref(id),
            &engine::UpdateReq {
                priority: Some("2".into()),
                rank: Some(rank.into()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let first = haul::create(&mut b, &c, "First", &ids[..2], &[], plan()).unwrap();
    let second = haul::create(&mut b, &c, "Second", &ids[2..4], &[], plan()).unwrap();
    let read = |limit, filter| {
        let req = engine::ReadyReq {
            limit,
            filter,
            ..Default::default()
        };
        engine::ready_hauls(&b, &c, &req, None).unwrap()
    };
    let (all, groups) = read(None, Default::default());
    assert_eq!(all.total, 3);
    assert_eq!(all.issues.len(), 3);
    assert_eq!(all.issues[0].id, first.id);
    assert_eq!(all.issues[1].id, ids[4]);
    assert_eq!(all.issues[2].id, second.id);
    assert_eq!(groups.len(), 2);
    for (group, pair) in [(&first, &ids[..2]), (&second, &ids[2..4])] {
        let members = &groups[&group.id];
        assert_eq!(members.len(), 2);
        assert_eq!(members[0].id, pair[0]);
        assert_eq!(members[1].id, pair[1]);
    }

    for limit in 1..=3 {
        let (page, bound) = read(Some(limit), Default::default());
        assert_eq!(page.total, all.total);
        assert_eq!(page.issues, all.issues[..limit]);
        assert_eq!(bound[&first.id], groups[&first.id]);
        if limit < 3 {
            assert_eq!(bound.len(), 1);
        } else {
            assert_eq!(bound, groups);
        }
    }

    let mut eligible = ids.clone();
    eligible.remove(3);
    let (page, bound) = read(
        None,
        engine::Filter {
            ids: eligible,
            ..Default::default()
        },
    );
    assert_eq!(page.total, 2);
    assert_eq!(page.issues, all.issues[..2]);
    assert_eq!(bound.len(), 1);
    assert_eq!(bound[&first.id], groups[&first.id]);
}

#[test]
fn ready_hauls_keep_bound_order_when_member_ranks_cross_after_binding() {
    let (mut b, c, ids) = members(&["a", "a", "a"]);
    let (head, tail, loose) = (&ids[0], &ids[1], &ids[2]);
    let rank = |b: &mut QuipuBackend, ranks: [&str; 3]| {
        for (id, rank) in ids.iter().zip(ranks) {
            let req = engine::UpdateReq {
                priority: Some("2".into()),
                rank: Some(rank.into()),
                ..Default::default()
            };
            engine::update(b, &c, std::slice::from_ref(id), &req).unwrap();
        }
    };
    rank(&mut b, ["1", "3", "2"]);
    let group = haul::create(&mut b, &c, "Group", &ids[..2], &[], plan()).unwrap();
    let stored = b.snapshot(None).unwrap().seeds[&group.id].clone();

    // The loose item sits between the members, so only the head's rank can
    // decide which side of it the group lands on.
    for (ranks, board, view) in [
        (["1", "3", "2"], [head, loose, tail], [&group.id, loose]),
        (["3", "1", "2"], [tail, loose, head], [loose, &group.id]),
        (["1", "3", "2"], [head, loose, tail], [&group.id, loose]),
    ] {
        rank(&mut b, ranks);
        let ordinary = engine::ready(&b, &c, &Default::default(), None).unwrap();
        let rows: Vec<_> = ordinary.issues.iter().map(|s| &s.id).collect();
        assert_eq!(rows, board, "{ranks:?}");

        let (page, bound) = engine::ready_hauls(&b, &c, &Default::default(), None).unwrap();
        let rows: Vec<_> = page.issues.iter().map(|s| &s.id).collect();
        assert_eq!(rows, view, "{ranks:?}");
        assert_eq!(page.total, 2);
        let row = page.issues.iter().find(|s| s.id == group.id).unwrap();
        assert_eq!(row.rank.as_deref(), Some(ranks[0]));

        // Members are the current board rows, still in the order they were bound.
        let current = b.snapshot(None).unwrap();
        assert_eq!(bound.len(), 1);
        assert_eq!(
            bound[&group.id],
            [current.seeds[head].clone(), current.seeds[tail].clone()]
        );
        assert_eq!(current.seeds[&group.id], stored);
        assert_eq!(haul::show(&b, &group.id).unwrap(), group);
    }
}
