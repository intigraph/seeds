//! Scratch benchmark: CPU time (user+system, this thread) of an uncached `ready`.
#![allow(clippy::unwrap_used, clippy::disallowed_methods)]
use quipu::store::{Datum, Store};
use quipu::types::{Op, Value};
use seeds::backend::{Backend, Ctx};
use seeds::blockers;
use seeds::engine::{self, CreateReq, Filter, HiddenKindReq, ListReq, ReadyReq, UpdateReq};
use seeds::quipu_backend::{QuipuBackend, ReadPhase};
use seeds::vocab::{self, term};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

const GRAPH: &str = "urn:test:cpu-board";
const T0: &str = "2026-09-30T00:00:00Z";
const NOW: &str = "2026-12-25T00:00:00Z";

fn ctx(now: &str) -> Ctx {
    Ctx { now: now.into(), actor: "tester".into(), prefix: "sd".into(), claims: Default::default() }
}
fn env(k: &str, d: usize) -> usize {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

/// One engine-made template: every fact of every entity whose IRI names it.
struct Template { id: String, facts: Vec<(String, String, Value, Option<String>)> }

fn template(b: &QuipuBackend, graph: &str, id: &str) -> Template {
    let s = b.store();
    let g = s.lookup(graph).unwrap().unwrap();
    let mut facts = vec![];
    for f in s.current_facts_in_graph(g).unwrap() {
        let e = s.resolve(f.entity).unwrap();
        if !e.contains(id) { continue; }
        let r = match &f.value { Value::Ref(r) => Some(s.resolve(*r).unwrap()), _ => None };
        facts.push((e, s.resolve(f.attribute).unwrap(), f.value.clone(), r));
    }
    assert!(!facts.is_empty(), "{id}");
    Template { id: id.into(), facts }
}

struct Plan<'a> { t: &'a Template, n: usize, edge: Option<String>, history: &'static [&'static str] }

fn write(b: &mut QuipuBackend, graph: &str, plans: &[Plan], tag: &str, sub: &dyn Fn(&str) -> String) -> Vec<String> {
    let store = b.store_mut();
    let g = store.graph_create(graph).unwrap();
    store.shacl_config_mut().validate_on_write = false;
    let status = term::status();
    let mut ids = vec![];
    let mut rounds: Vec<Vec<Datum>> = vec![vec![], vec![], vec![]];
    for p in plans {
        for _ in 0..p.n {
            let id = format!("sd-{tag}{}", ids.len());
            let swap = |s: &str| s.replace(&p.t.id, &id);
            for (e, a, v, r) in &p.t.facts {
                let entity = store.intern(&swap(e)).unwrap();
                let attribute = store.intern(a).unwrap();
                let value = match (v, r) {
                    (_, Some(iri)) => { let t = store.intern(&sub(&swap(iri))).unwrap(); Value::Ref(t) }
                    (Value::Str(s), _) => Value::Str(swap(s)),
                    (v, _) => v.clone(),
                };
                let d = |value: Value, op| Datum { entity, attribute, value, valid_from: T0.into(), valid_to: None, op };
                if *a == status && !p.history.is_empty() {
                    let mut prev: Option<&str> = None;
                    for (i, h) in p.history.iter().enumerate() {
                        if let Some(x) = prev { rounds[i].push(d(Value::Str(x.into()), Op::Retract)); }
                        rounds[i].push(d(Value::Str((*h).into()), Op::Assert));
                        prev = Some(h);
                    }
                    let i = p.history.len();
                    rounds[i].push(d(Value::Str(prev.unwrap().into()), Op::Retract));
                    rounds[i].push(d(value, Op::Assert));
                } else {
                    rounds[0].push(d(value, Op::Assert));
                }
            }
            if let Some(t) = &p.edge {
                let entity = store.intern(&vocab::item_iri(&id)).unwrap();
                let attribute = store.intern(&term::blocked_on()).unwrap();
                let t = store.intern(&vocab::item_iri(t)).unwrap();
                rounds[0].push(Datum { entity, attribute, value: Value::Ref(t), valid_from: T0.into(), valid_to: None, op: Op::Assert });
            }
            ids.push(id);
        }
    }
    for r in rounds {
        for c in r.chunks(20_000) { store.transact_to_graph(c, T0, None, None, g).unwrap(); }
    }
    ids
}

#[test]
#[ignore]
fn build() {
    let path = std::env::var("BENCH_DB").unwrap();
    let total = env("BENCH_ITEMS", 6000);
    let mut b = QuipuBackend::writable(Store::open(&path).unwrap(), GRAPH).unwrap();
    let c = ctx(T0);
    let mk = |b: &mut QuipuBackend, title: &str, kind: &str, eph: bool| {
        let id = engine::create(b, &c, &CreateReq {
            title: format!("{title}: a realistic work item title of usual length"),
            description: Some("Why this matters, what to do and how to check it. ".repeat(20)),
            acceptance_criteria: Some("A named check passes. ".repeat(8)),
            issue_type: Some(kind.into()),
            assignee: Some("worker".into()),
            labels: vec!["repo:example/one".into(), "area:reader".into(), "sprint:52".into()],
            ephemeral: eph,
            ..Default::default()
        }).unwrap().0.id;
        for n in 0..3 { engine::comment_add(b, &c, &id, &format!("progress note {n}: {}", "text ".repeat(40)), None).unwrap(); }
        id
    };
    let ids: Vec<String> = ["open", "waits", "past", "future", "lapsed", "active", "doing", "closed"]
        .iter().map(|t| mk(&mut b, t, "task", false)).collect();
    let ops = mk(&mut b, "ops open", "ops", false);
    let ops_closed = mk(&mut b, "ops closed", "ops", false);
    let eph = mk(&mut b, "ephemeral", "task", true);
    let eph_ops = mk(&mut b, "ephemeral ops", "ops", true);
    engine::defer(&mut b, &c, &ids[2..3], Some("2026-10-01T00:00:00Z")).unwrap();
    engine::defer(&mut b, &c, &ids[3..4], Some("2099-01-01T00:00:00Z")).unwrap();
    blockers::engine::gate(&mut b, &c, &ids[4], "lead", "sign-off", Some("2026-10-01T00:00:00Z")).unwrap();
    blockers::engine::gate(&mut b, &c, &ids[5], "lead", "sign-off", Some("2099-01-01T00:00:00Z")).unwrap();
    engine::update(&mut b, &c, &ids[6..7], &UpdateReq { status: Some("in_progress".into()), ..Default::default() }).unwrap();
    engine::close(&mut b, &c, &ids[7..8], Some("done"), false).unwrap();
    engine::close(&mut b, &c, std::slice::from_ref(&ops_closed), Some("done"), false).unwrap();
    let t = |b: &QuipuBackend, id: &str| template(b, GRAPH, id);
    let (open, waits, past, future, lapsed, active, doing, closed) = (
        t(&b, &ids[0]), t(&b, &ids[1]), t(&b, &ids[2]), t(&b, &ids[3]),
        t(&b, &ids[4]), t(&b, &ids[5]), t(&b, &ids[6]), t(&b, &ids[7]));
    let (ops, ops_closed) = (t(&b, &ops), t(&b, &ops_closed));
    let side = vocab::ephemeral_graph(GRAPH);
    let (eph, eph_ops) = (template(&b, &side, &eph), template(&b, &side, &eph_ops));
    let keep = |s: &str| s.to_string();
    let hist: &[&str] = &["open", "in_progress"];
    let live = 638 + 350 + 5 + 300 + 5 + 200 + 250 + 120;
    let ops_done = total / 8;
    let plans = [
        Plan { t: &open, n: 638, edge: None, history: &[] },
        Plan { t: &waits, n: 350, edge: Some(ids[0].clone()), history: &[] },
        Plan { t: &past, n: 5, edge: None, history: &[] },
        Plan { t: &future, n: 300, edge: None, history: &["open"] },
        Plan { t: &lapsed, n: 5, edge: None, history: &["open"] },
        Plan { t: &active, n: 200, edge: None, history: &["open"] },
        Plan { t: &doing, n: 250, edge: None, history: &["open"] },
        Plan { t: &ops, n: 120, edge: None, history: &[] },
        Plan { t: &ops_closed, n: ops_done, edge: None, history: hist },
        Plan { t: &closed, n: total - live - ops_done, edge: None, history: hist },
    ];
    write(&mut b, GRAPH, &plans, "m", &keep);
    write(&mut b, &side, &[
        Plan { t: &eph, n: 200, edge: None, history: &[] },
        Plan { t: &eph_ops, n: 40, edge: None, history: &[] },
    ], "e", &keep);
    let g = b.store().lookup(GRAPH).unwrap().unwrap();
    println!("FIXTURE items={total} board_facts={} head={}", b.store().current_facts_in_graph(g).unwrap().len(), b.store().transaction_head().unwrap());
}

thread_local! {
    static OPEN: Cell<(usize, u64)> = const { Cell::new((0, 0)) };
    static SEL: Cell<(usize, u64)> = const { Cell::new((0, 0)) };
}
/// CPU inside the selection phases; the outermost one counts.
fn observe(phase: ReadPhase, begin: bool) {
    if !matches!(phase, ReadPhase::SelectionQuery | ReadPhase::SelectionDecode) { return; }
    if begin {
        let (d, s) = OPEN.get();
        OPEN.set((d + 1, if d == 0 { cpu() } else { s }));
        if matches!(phase, ReadPhase::SelectionQuery) { let (n, t) = SEL.get(); SEL.set((n + 1, t)); }
    } else {
        let (d, s) = OPEN.get();
        OPEN.set((d - 1, s));
        if d == 1 { let (n, t) = SEL.get(); SEL.set((n, t + cpu() - s)); }
    }
}
/// user + system CPU of this thread, in microseconds.
fn cpu() -> u64 {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut u) }, 0);
    let t = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
    t(u.ru_utime) + t(u.ru_stime)
}

/// The reader's store: the image copied into a named shared-cache memory
/// database, as StreamBoard's replica_db does.
fn reader(memo: bool) -> (QuipuBackend, rusqlite::Connection) {
    let uri = format!("file:bench-{}-{memo}?mode=memory&cache=shared", std::process::id());
    let mut to = rusqlite::Connection::open(&uri).unwrap();
    let from = rusqlite::Connection::open(std::env::var("BENCH_DB").unwrap()).unwrap();
    rusqlite::backup::Backup::new(&from, &mut to).unwrap()
        .run_to_completion(4096, std::time::Duration::ZERO, None).unwrap();
    let mut b = QuipuBackend::read_only(Store::open(&uri).unwrap(), GRAPH);
    b.set_board_scope_only(true);
    if memo { b.set_read_memo(true); }
    (b, to)
}

/// What `sd ready` prints: page and footer as text, or the rows with `--json`.
fn render(b: &QuipuBackend, now: &str, req: &ReadyReq, text: bool) -> (String, usize) {
    let p = engine::ready(b, &ctx(now), req, None).unwrap();
    let out = if text {
        let n = engine::hidden_kind_count(b, &HiddenKindReq::Ready(req.clone(), now.into()), None).unwrap();
        format!("{}\n{n} hidden", seeds::output::page_text(&p, "ready"))
    } else {
        seeds::output::seeds_json(&p.issues).to_string()
    };
    (out, p.issues.len())
}
fn both(b: &QuipuBackend, now: &str, req: &ReadyReq) -> String {
    format!("{}\n{}", render(b, now, req, true).0, render(b, now, req, false).0)
}
fn list(b: &QuipuBackend, req: &ListReq) -> String {
    let p = engine::list(b, req, None).unwrap();
    let n = engine::hidden_kind_count(b, &HiddenKindReq::List(req.clone()), None).unwrap();
    format!("{}{}{n}", seeds::output::page_text(&p, "list"), seeds::output::list_json(&p))
}
/// `sd blocked` as text and JSON; it still counts dependents.
fn blocked(b: &QuipuBackend) -> String {
    let req = engine::BlockedReq { limit: Some(0), now: Some(NOW.into()), ..Default::default() };
    let p = engine::blocked(b, &req, None).unwrap();
    format!("{}{}", seeds::output::blocked_text(&p, true), seeds::output::blocked_json(&p))
}
fn hash(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

#[test]
#[ignore]
fn bench() {
    let (mut b, _keep) = reader(true);
    b.set_read_observer(Some(observe));
    let runs = env("BENCH_RUNS", 5);
    for (mode, text) in [("text", true), ("json", false)] {
        for run in 0..=runs {
            let _ = b.store_mut(); // drops the memo
            SEL.set((0, 0));
            let start = cpu();
            b.sync_read_memo().unwrap();
            let (out, n) = render(&b, NOW, &ReadyReq::default(), text);
            let used = cpu() - start;
            let (scans, sel) = SEL.get();
            let kind = if run == 0 { "WARMUP" } else { "RUN" };
            println!("{kind} {mode} cpu_us={used} selection_us={sel} scans={scans} rows={n} hash={:x}", hash(&out));
        }
    }
}

/// Hashes of every answer: equal files mean old and new answer alike.
#[test]
#[ignore]
fn parity() {
    let (mut b, _keep) = reader(true);
    let (plain, _keep2) = reader(false);
    let f = |filter: Filter| ReadyReq { filter, ..Default::default() };
    let reqs = [
        ("default", ReadyReq::default()),
        ("deferred", ReadyReq { include_deferred: true, ..Default::default() }),
        ("limit", ReadyReq { limit: Some(20), ..Default::default() }),
        ("hybrid", ReadyReq { sort: Some("hybrid".into()), ..Default::default() }),
        ("ops", f(Filter { issue_type: Some("ops".into()), ..Default::default() })),
        ("label", f(Filter { labels: vec!["area:reader".into()], ..Default::default() })),
        ("assignee", f(Filter { assignee: Some("worker".into()), ..Default::default() })),
    ];
    let lists = [
        ("list", ListReq::default()),
        ("list-all", ListReq { all: true, ..Default::default() }),
        ("list-deferred", ListReq { filter: Filter { status: Some("deferred".into()), ..Default::default() }, ..Default::default() }),
    ];
    let mut plain_out = BTreeMap::new();
    for now in ["2026-09-30T12:00:00Z", NOW, "2100-01-01T00:00:00Z"] {
        for (name, req) in &reqs {
            let expected = both(&plain, now, req);
            let _ = b.store_mut();
            b.sync_read_memo().unwrap();
            assert_eq!(both(&b, now, req), expected, "cold {name} {now}");
            assert_eq!(both(&b, now, req), expected, "warm {name} {now}");
            println!("PARITY ready-{name} {now} {:x} len={}", hash(&expected), expected.len());
        }
    }
    let expected = blocked(&plain);
    let _ = b.store_mut();
    b.sync_read_memo().unwrap();
    render(&b, NOW, &ReadyReq::default(), true);
    assert_eq!(blocked(&b), expected, "blocked after ready");
    println!("PARITY blocked {:x} len={}", hash(&expected), expected.len());
    for (name, req) in &lists {
        // Alone (cold), then after a ready in the same transaction.
        let expected = plain_out.entry(*name).or_insert_with(|| list(&plain, req)).clone();
        let _ = b.store_mut();
        b.sync_read_memo().unwrap();
        assert_eq!(list(&b, req), expected, "{name} alone");
        let _ = b.store_mut();
        b.sync_read_memo().unwrap();
        render(&b, NOW, &ReadyReq::default(), true);
        assert_eq!(list(&b, req), expected, "{name} after ready");
        println!("PARITY {name} {:x} len={}", hash(&expected), expected.len());
    }
}
