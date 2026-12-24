//! Typed CI waits: a seed whose only open step is CI leaves ready and WIP with
//! an addressable resource, and only matching signed evidence moves it.
#![cfg(feature = "native")]
#![allow(
    clippy::unwrap_used,
    clippy::disallowed_methods,
    clippy::disallowed_types
)]

use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use quipu::store::{Datum, Store};
use quipu::types::{Op, Value};
use seeds::backend::{Backend, Ctx};
use seeds::engine::{self, CountReq, CreateReq, ReadyReq, StatsReq, UpdateReq};
use seeds::error::ErrorKind;
use seeds::quipu_backend::QuipuBackend;
use seeds::vocab;
use seeds::waits::{self, SettleReq, StartReq};

const GRAPH: &str = "https://seeds.local/project/sd";
const FORGE: &str = "urn:test:forge";
const EVENTS: &str = "urn:test:events";
const IDENTITY: &str = "urn:test:identity";
const REPO: &str = "urn:test:repo";
const PR: &str = "urn:test:pr:7";
const RUN: &str = "urn:test:ci:1";
const WORKFLOW: &str = "urn:shuttle:run:change-7";
const CORE: &str = "https://w3id.org/intigraph/camayoc/core/ns#";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

fn head(c: char) -> String {
    c.to_string().repeat(40)
}

fn at(n: u32) -> String {
    format!("2026-09-30T00:{:02}:{:02}Z", n / 60, n % 60)
}

fn ctx(n: u32) -> Ctx {
    Ctx {
        now: at(n),
        actor: "tester".into(),
        prefix: "sd".into(),
        claims: Default::default(),
    }
}

/// Assert string or `<iri>` facts into one foreign graph.
fn put(store: &mut Store, graph: &str, facts: &[(&str, String, &str)]) {
    let graph = store.graph_create(graph).unwrap();
    let data = facts
        .iter()
        .map(|(s, p, o)| Datum {
            entity: store.intern(s).unwrap(),
            attribute: store.intern(p).unwrap(),
            value: match o.strip_prefix('<') {
                Some(iri) => Value::Ref(store.intern(iri.trim_end_matches('>')).unwrap()),
                None => Value::Str((*o).into()),
            },
            valid_from: at(0),
            valid_to: None,
            op: Op::Assert,
        })
        .collect();
    store
        .transact_graph_batches(&[(graph, data)], &at(0), None, None)
        .unwrap();
}

fn aegis(name: &str) -> String {
    format!("{}{name}", vocab::AEGIS)
}

fn iri(value: &str) -> String {
    format!("<{value}>")
}

/// A pull request at `sha` and one CI run on it, queued.
fn forge(store: &mut Store, run: &str, sha: &str, n: u32) {
    let pushed = format!("urn:test:activity:push:{sha}");
    let (repo, pr) = (iri(REPO), iri(PR));
    put(
        store,
        FORGE,
        &[
            (PR, RDF_TYPE.into(), &iri(&aegis("GitHubPullRequest"))),
            (PR, aegis("inGitHubRepository"), &repo),
            (&pushed, aegis("aboutGitHubEntity"), &pr),
            (&pushed, aegis("commitSha"), sha),
            (&pushed, aegis("occurredAt"), &at(n)),
            (&pushed, aegis("githubState"), "open"),
            (run, RDF_TYPE.into(), &iri(&aegis("GitHubWorkflowRun"))),
            (run, aegis("inGitHubRepository"), &repo),
            (run, aegis("commitSha"), sha),
        ],
    );
    activity(store, run, sha, "queued", None, n);
}

fn activity(store: &mut Store, run: &str, sha: &str, status: &str, result: Option<&str>, n: u32) {
    let id = format!("urn:test:activity:{status}:{n}:{run}");
    let about = iri(run);
    let when = at(n);
    let mut facts = vec![
        (id.as_str(), aegis("aboutGitHubEntity"), about.as_str()),
        (&id, aegis("commitSha"), sha),
        (&id, aegis("occurredAt"), &when),
        (&id, aegis("githubStatus"), status),
    ];
    if let Some(result) = result {
        facts.push((&id, aegis("githubConclusion"), result));
    }
    put(store, FORGE, &facts);
}

fn key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Register the signer key with the terms of namespace `ns`.
fn register(store: &mut Store, ns: &str) {
    let public = hex(key().verifying_key().as_bytes());
    put(
        store,
        IDENTITY,
        &[
            ("urn:test:registration", format!("{ns}verifier"), "ci"),
            (
                "urn:test:registration",
                format!("{ns}publicKey"),
                public.as_str(),
            ),
        ],
    );
}

/// Export one transition as shuttle does, signed over its canonical message.
fn event(store: &mut Store, id: &str, run: &str, step: &str, to: &str, n: u32) {
    export(store, id, run, step, to, n, "");
}

/// A complete transition whose signature covers other bytes.
fn tampered(store: &mut Store, id: &str) {
    export(store, id, WORKFLOW, "ci-passed", "ci-green", 21, "other");
}

fn export(store: &mut Store, id: &str, run: &str, step: &str, to: &str, n: u32, extra: &str) {
    let when = at(n);
    let message = format!("shuttle-transition-v1|{run}|{step}|pr-open|{to}|{when}|ci{extra}");
    let signature = hex(&key().sign(message.as_bytes()).to_bytes());
    put(
        store,
        EVENTS,
        &[
            (id, format!("{CORE}inRun"), &iri(run)),
            (
                id,
                format!("{CORE}atStep"),
                &format!("<urn:shuttle:workflow:change/step/{step}>"),
            ),
            (id, format!("{CORE}fromState"), "pr-open"),
            (id, format!("{CORE}toState"), to),
            (id, "http://www.w3.org/ns/prov#endedAtTime".into(), &when),
            (id, format!("{CORE}performedBy"), "<urn:shuttle:agent:ci>"),
            (id, format!("{CORE}signature"), &signature),
        ],
    );
}

fn verify(key: &str, signature: &str, message: &[u8]) -> bool {
    let bytes = |s: &str| -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    };
    let key = VerifyingKey::from_bytes(&bytes(key).try_into().unwrap()).unwrap();
    let signature = ed25519_dalek::Signature::from_slice(&bytes(signature)).unwrap();
    key.verify_strict(message, &signature).is_ok()
}

fn backend() -> QuipuBackend {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    // Most registered keys still use the older namespace.
    register(b.store_mut(), vocab::AEGIS);
    forge(b.store_mut(), RUN, &head('a'), 1);
    b
}

fn mk(b: &mut QuipuBackend, title: &str, n: u32) -> String {
    let req = CreateReq {
        title: title.into(),
        ..Default::default()
    };
    engine::create(b, &ctx(n), &req).unwrap().0.id
}

fn update(
    b: &mut QuipuBackend,
    id: &str,
    n: u32,
    f: impl FnOnce(&mut UpdateReq),
) -> seeds::error::Result<()> {
    let mut req = UpdateReq::default();
    f(&mut req);
    engine::update(b, &ctx(n), &[id.to_string()], &req).map(|_| ())
}

fn on(run: &str, sha: &str) -> StartReq {
    StartReq {
        resource: run.into(),
        graph: FORGE.into(),
        pull_request: PR.into(),
        head: sha.into(),
        workflow_run: Some(WORKFLOW.into()),
    }
}

fn wait(b: &mut QuipuBackend, id: &str, n: u32) {
    waits::start(b, &ctx(n), id, &on(RUN, &head('a')))
        .unwrap()
        .unwrap();
}

fn settle(
    b: &mut QuipuBackend,
    id: &str,
    run: &str,
    event: &str,
    n: u32,
) -> seeds::error::Result<waits::SettleReport> {
    let req = SettleReq {
        resource: run.into(),
        event: event.into(),
        event_graph: EVENTS.into(),
        identity_graph: IDENTITY.into(),
    };
    waits::settle(b, &ctx(n), id, &req, &verify)
}

fn ready(b: &QuipuBackend) -> Vec<String> {
    let page = engine::ready(b, &ctx(59), &ReadyReq::default(), None).unwrap();
    let mut ids: Vec<String> = page.issues.iter().map(|s| s.id.clone()).collect();
    ids.sort();
    assert_eq!(
        ids,
        engine::ready_by_model(&b.snapshot(None).unwrap(), &at(59))
    );
    ids
}

fn status(b: &QuipuBackend, id: &str) -> String {
    b.snapshot(None).unwrap().get(id).unwrap().status.clone()
}

fn waiters(b: &QuipuBackend, run: &str) -> Vec<String> {
    waits::list(b, Some(run), &at(59))
        .unwrap()
        .iter()
        .map(|w| w["issue_id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_ci_wait_leaves_ready_and_counts_and_is_addressable() {
    let mut b = backend();
    let waiting = mk(&mut b, "only CI is left", 2);
    let sibling = mk(&mut b, "actionable sibling", 3);
    assert_eq!(ready(&b).len(), 2);
    wait(&mut b, &waiting, 10);

    assert_eq!(ready(&b), [sibling]);
    let stats = engine::stats(&b, &ctx(20), StatsReq::default(), None).unwrap();
    assert_eq!((stats.open, stats.in_progress, stats.ready), (1, 0, 1));
    let by = CountReq {
        by: Some("status".into()),
        ..Default::default()
    };
    assert_eq!(
        engine::count(&b, &by, None).unwrap().groups.unwrap(),
        [("in_review".to_string(), 1), ("open".to_string(), 1)]
    );

    let rows = waits::list(&b, None, &at(70)).unwrap();
    assert_eq!(rows.len(), 1);
    for (field, want) in [
        ("issue_id", waiting.as_str()),
        ("status", "in_review"),
        ("reason", "ci"),
        ("resource", RUN),
        ("repository", REPO),
        ("pull_request", PR),
        ("head", &head('a')),
        ("workflow_run", WORKFLOW),
        ("since", &at(10)),
    ] {
        assert_eq!(rows[0][field], want, "{field}");
    }
    assert_eq!(rows[0]["age_seconds"], 60);
    // The edge alone finds the waiters: what an event consumer looks up.
    let seed = b.snapshot(None).unwrap().get(&waiting).unwrap().clone();
    assert!(seed.extra.contains(&(
        "https://seeds.local/ontology/waitsOn".into(),
        seeds::model::Obj::Iri(RUN.into())
    )));
    // Starting the same wait again changes nothing, its age included.
    let again = waits::start(&mut b, &ctx(30), &waiting, &on(RUN, &head('a'))).unwrap();
    assert_eq!(again, None);
}

#[test]
fn a_passed_run_ends_the_wait_for_each_waiter_and_only_once() {
    let mut b = backend();
    let first = mk(&mut b, "first waiter", 2);
    let second = mk(&mut b, "second waiter", 3);
    wait(&mut b, &first, 10);
    wait(&mut b, &second, 11);
    assert_eq!(waiters(&b, RUN), [first.clone(), second.clone()]);
    activity(
        b.store_mut(),
        RUN,
        &head('a'),
        "completed",
        Some("success"),
        20,
    );
    event(
        b.store_mut(),
        "urn:e:1",
        WORKFLOW,
        "ci-passed",
        "ci-green",
        21,
    );

    let done = settle(&mut b, &first, RUN, "urn:e:1", 22).unwrap();
    assert_eq!((done.outcome, done.remaining), ("passed", 0));
    assert_eq!(done.next_state.as_deref(), Some("ci-green"));
    // The pull request is still open, so the seed stays in review, not closed.
    assert_eq!(status(&b, &first), "in_review");
    assert_eq!(waiters(&b, RUN), std::slice::from_ref(&second));

    let before = b.snapshot(None).unwrap().get(&first).unwrap().clone();
    let again = settle(&mut b, &first, RUN, "urn:e:1", 23).unwrap();
    assert_eq!((again.outcome, again.tx), ("duplicate", None));
    assert_eq!(b.snapshot(None).unwrap().get(&first).unwrap(), &before);

    settle(&mut b, &second, RUN, "urn:e:1", 24).unwrap();
    assert!(waiters(&b, RUN).is_empty());
    assert!(ready(&b).is_empty());
}

#[test]
fn a_failed_run_reopens_the_seed_for_a_fix_with_its_owner() {
    let mut b = backend();
    let id = mk(&mut b, "will fail", 2);
    update(&mut b, &id, 3, |r| r.assignee = Some("wu".into())).unwrap();
    forge(b.store_mut(), "urn:test:ci:2", &head('a'), 1);
    wait(&mut b, &id, 10);
    waits::start(&mut b, &ctx(11), &id, &on("urn:test:ci:2", &head('a'))).unwrap();
    activity(
        b.store_mut(),
        RUN,
        &head('a'),
        "completed",
        Some("failure"),
        20,
    );
    // A pass reported by the workflow never settles a failed run.
    event(
        b.store_mut(),
        "urn:e:lie",
        WORKFLOW,
        "ci-passed",
        "ci-green",
        21,
    );
    assert!(settle(&mut b, &id, RUN, "urn:e:lie", 22).is_err());
    assert_eq!(status(&b, &id), "in_review");

    event(
        b.store_mut(),
        "urn:e:red",
        WORKFLOW,
        "ci-failed",
        "working",
        23,
    );
    let done = settle(&mut b, &id, RUN, "urn:e:red", 24).unwrap();
    assert_eq!((done.outcome, done.status.as_str()), ("failed", "open"));
    // The other run on the failed head no longer holds the seed.
    assert_eq!(done.remaining, 0);
    assert_eq!(ready(&b), std::slice::from_ref(&id));
    let snap = b.snapshot(None).unwrap();
    let seed = snap.get(&id).unwrap();
    assert_eq!(seed.assignee.as_deref(), Some("wu"));
    let shown = waits::display(seed, None);
    assert_eq!(shown["settled"][0]["event"], "urn:e:red");
    assert_eq!(shown["settled"][0]["next_state"], "working");
    assert_eq!(shown["settled"][1]["outcome"], "superseded");
}

#[test]
fn a_new_head_supersedes_the_old_wait_and_its_late_event_is_stale() {
    let mut b = backend();
    let id = mk(&mut b, "pushed twice", 2);
    wait(&mut b, &id, 10);
    let (next, sha) = ("urn:test:ci:next", head('b'));
    forge(b.store_mut(), next, &sha, 15);
    // The old head is no longer the pull request's head.
    let other = mk(&mut b, "names an old head", 16);
    assert!(waits::start(&mut b, &ctx(17), &other, &on(RUN, &head('a'))).is_err());
    waits::start(&mut b, &ctx(18), &id, &on(next, &sha)).unwrap();
    assert!(waiters(&b, RUN).is_empty());
    assert_eq!(waiters(&b, next), std::slice::from_ref(&id));

    activity(
        b.store_mut(),
        RUN,
        &head('a'),
        "completed",
        Some("failure"),
        20,
    );
    event(
        b.store_mut(),
        "urn:e:old",
        WORKFLOW,
        "ci-failed",
        "working",
        21,
    );
    let late = settle(&mut b, &id, RUN, "urn:e:old", 22).unwrap();
    assert_eq!((late.outcome, late.tx), ("stale", None));

    // A signed pass that predates the new run's result says nothing about it.
    event(
        b.store_mut(),
        "urn:e:early",
        WORKFLOW,
        "ci-passed",
        "ci-green",
        23,
    );
    activity(b.store_mut(), next, &sha, "completed", Some("success"), 30);
    let early = settle(&mut b, &id, next, "urn:e:early", 31).unwrap();
    assert_eq!((early.outcome, early.tx), ("stale", None));
    assert_eq!(waiters(&b, next), std::slice::from_ref(&id));
}

#[test]
fn unmatched_unsigned_or_pending_evidence_never_moves_a_seed() {
    let mut b = backend();
    let id = mk(&mut b, "waits", 2);
    // Binding is read from the graph: a wrong head or an unknown run refuses.
    for bad in [on(RUN, &head('c')), on("urn:test:ci:unknown", &head('a'))] {
        let err = waits::start(&mut b, &ctx(5), &id, &bad).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Refused);
    }
    assert_eq!(status(&b, &id), "open");
    wait(&mut b, &id, 10);
    let before = b.snapshot(None).unwrap().get(&id).unwrap().clone();

    event(
        b.store_mut(),
        "urn:e:ok",
        WORKFLOW,
        "ci-passed",
        "ci-green",
        21,
    );
    assert!(settle(&mut b, &id, RUN, "urn:e:ok", 22).is_err(), "pending");
    activity(
        b.store_mut(),
        RUN,
        &head('a'),
        "completed",
        Some("success"),
        20,
    );
    event(
        b.store_mut(),
        "urn:e:other",
        "urn:shuttle:run:x",
        "ci-passed",
        "ci-green",
        21,
    );
    event(
        b.store_mut(),
        "urn:e:step",
        WORKFLOW,
        "classify-risk",
        "ci-green",
        21,
    );
    event(
        b.store_mut(),
        "urn:e:forged",
        WORKFLOW,
        "ci-passed",
        "ci-green",
        21,
    );
    // Two signatures on one event leave no single signed transition.
    put(
        b.store_mut(),
        EVENTS,
        &[("urn:e:forged", format!("{CORE}signature"), &"0".repeat(128))],
    );
    for bad in ["urn:e:other", "urn:e:step", "urn:e:forged", "urn:e:absent"] {
        let err = settle(&mut b, &id, RUN, bad, 23).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Refused, "{bad}");
    }
    let no = |_: &str, _: &str, _: &[u8]| false;
    let req = SettleReq {
        resource: RUN.into(),
        event: "urn:e:ok".into(),
        event_graph: EVENTS.into(),
        identity_graph: IDENTITY.into(),
    };
    assert!(waits::settle(&mut b, &ctx(23), &id, &req, &no).is_err());
    let unregistered = SettleReq {
        identity_graph: EVENTS.into(),
        ..req
    };
    assert!(waits::settle(&mut b, &ctx(23), &id, &unregistered, &verify).is_err());
    assert_eq!(b.snapshot(None).unwrap().get(&id).unwrap(), &before);
    assert_eq!(
        settle(&mut b, &id, RUN, "urn:e:ok", 24).unwrap().outcome,
        "passed"
    );
}

#[test]
fn a_rerun_is_pending_until_its_own_result() {
    let mut b = backend();
    let id = mk(&mut b, "rerun", 2);
    wait(&mut b, &id, 10);
    activity(
        b.store_mut(),
        RUN,
        &head('a'),
        "completed",
        Some("cancelled"),
        20,
    );
    event(
        b.store_mut(),
        "urn:e:1",
        WORKFLOW,
        "ci-passed",
        "ci-green",
        21,
    );
    // Cancelled is neither a pass nor a failure.
    assert!(settle(&mut b, &id, RUN, "urn:e:1", 22).is_err());
    assert_eq!(status(&b, &id), "in_review");
    // A completed run has nothing left to wait for.
    let late = mk(&mut b, "late", 23);
    assert!(waits::start(&mut b, &ctx(24), &late, &on(RUN, &head('a'))).is_err());
    assert_eq!(status(&b, &late), "open");
}

#[test]
fn leaving_review_withdraws_waits_and_acceptance_is_untouched() {
    let mut b = backend();
    for next in ["open", "closed", "awaiting_acceptance"] {
        let id = mk(&mut b, next, 2);
        wait(&mut b, &id, 10);
        update(&mut b, &id, 12, |r| r.status = Some(next.into())).unwrap();
        assert!(waiters(&b, RUN).is_empty(), "{next}");
        let seed = b.snapshot(None).unwrap().get(&id).unwrap().clone();
        assert!(!seed.extra.iter().any(|(p, _)| p.ends_with("waitsOn")));
        if next == "awaiting_acceptance" {
            let err = waits::start(&mut b, &ctx(13), &id, &on(RUN, &head('a'))).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Refused);
            assert_eq!(status(&b, &id), next);
            assert!(!ready(&b).contains(&id));
        }
    }
}

#[test]
fn a_question_never_hides_behind_a_wait() {
    let mut b = backend();
    let id = mk(&mut b, "needs an answer", 2);
    update(&mut b, &id, 3, |r| {
        r.add_labels = vec!["blocked:human".into()]
    })
    .unwrap();
    assert!(waits::start(&mut b, &ctx(4), &id, &on(RUN, &head('a'))).is_err());
    assert_eq!(status(&b, &id), "open");
}

#[test]
fn waiting_work_holds_no_owner_wip() {
    let mut b = backend();
    let ids: Vec<String> = (0..4).map(|n| mk(&mut b, &format!("w{n}"), n)).collect();
    let take = |b: &mut QuipuBackend, id: &str| {
        update(b, id, 20, |r| {
            r.lane = Some("now".into());
            r.assignee = Some("wu".into());
        })
    };
    take(&mut b, &ids[0]).unwrap();
    take(&mut b, &ids[1]).unwrap();
    assert!(take(&mut b, &ids[2]).is_err(), "two in progress is the cap");
    wait(&mut b, &ids[0], 21);
    take(&mut b, &ids[2]).unwrap();
    assert!(
        take(&mut b, &ids[3]).is_err(),
        "only the waiting one is free"
    );
    // A failure returns to its owner even when that exceeds the cap.
    activity(
        b.store_mut(),
        RUN,
        &head('a'),
        "completed",
        Some("failure"),
        30,
    );
    event(
        b.store_mut(),
        "urn:e:red",
        WORKFLOW,
        "ci-failed",
        "working",
        31,
    );
    settle(&mut b, &ids[0], RUN, "urn:e:red", 32).unwrap();
    assert!(ready(&b).contains(&ids[0]));
}

/// The shipped binary, with its own signature check, on a local store file.
#[test]
fn the_cli_starts_lists_shows_and_settles_a_wait() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("board.db");
    let sd = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_sd"))
            .args(["--store", file.to_str().unwrap(), "--json"])
            .args(args)
            .current_dir(dir.path())
            .env_clear()
            .env("HOME", dir.path())
            .env("SEEDS_ACTOR", "tester")
            .output()
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        (out.status.code().unwrap(), value)
    };
    let id = sd(&["create", "waits on CI"]).1["id"]
        .as_str()
        .unwrap()
        .to_string();
    let seed = |f: &dyn Fn(&mut Store)| f(&mut Store::open(file.to_str().unwrap()).unwrap());
    seed(&|s| {
        register(s, CORE);
        forge(s, RUN, &head('a'), 1);
    });
    let sha = head('a');
    let start = [
        "waits",
        "start",
        &id,
        "--resource",
        RUN,
        "--pr",
        PR,
        "--head",
        &sha,
        "--resource-graph",
        FORGE,
        "--workflow-run",
        "change-7",
    ];
    assert_eq!(sd(&start).1["started"], true);
    assert_eq!(sd(&start).1["started"], false);
    let listed = sd(&["waits", "list", "--resource", RUN]).1;
    assert_eq!(listed["waits"][0]["issue_id"], id);
    let shown = sd(&["show", &id]).1;
    assert_eq!(shown[0]["status"], "in_review");
    assert_eq!(shown[0]["waits"]["active"][0]["resource"], RUN);
    assert!(shown[0]["waits"]["active"][0]["age_seconds"].is_u64());

    seed(&|s| {
        activity(s, RUN, &head('a'), "completed", Some("success"), 20);
        event(s, "urn:e:1", WORKFLOW, "ci-passed", "ci-green", 21);
        // Complete, but its signature covers another event's bytes.
        tampered(s, "urn:e:bad");
    });
    let settle = [
        "waits",
        "settle",
        &id,
        "--resource",
        RUN,
        "--event",
        "urn:e:1",
        "--event-graph",
        EVENTS,
        "--identity-graph",
        IDENTITY,
    ];
    let mut bad = settle;
    bad[6] = "urn:e:bad";
    let (code, refused) = sd(&bad);
    assert_eq!(code, 5, "{refused}");
    let (code, done) = sd(&settle);
    assert_eq!((code, &done["outcome"]), (0, &"passed".into()), "{done}");
    assert_eq!(sd(&settle).1["outcome"], "duplicate");
}
