#![allow(clippy::unwrap_used, clippy::disallowed_methods, dead_code)]
// Two handles on one store file stand in for the reader and a writer.

use quipu::store::{Datum, Store};
use quipu::types::{Op, Value};
use seeds::backend::{Backend, Ctx, SeedQuery};
use seeds::blockers::{self, Blocker, State};
use seeds::engine::{self, CreateReq, Filter, HiddenKindReq, ReadyReq, UpdateReq};
use seeds::quipu_backend::{QuipuBackend, ReadPhase};
use seeds::vocab::{self, term};
use std::cell::Cell;

const GRAPH: &str = "urn:test:one-scan";
const FOREIGN: &str = "urn:test:foreign-work";
const FOREIGN_GRAPH: &str = "urn:test:foreign-project";

thread_local! {
    static SCANS: Cell<usize> = const { Cell::new(0) };
}

fn observe(phase: ReadPhase, begin: bool) {
    if begin && matches!(phase, ReadPhase::SelectionQuery) {
        SCANS.with(|n| n.set(n.get() + 1));
    }
}

fn ctx(n: u32) -> Ctx {
    Ctx {
        now: format!("2026-09-30T00:{:02}:{:02}Z", n / 60, n % 60),
        actor: "tester".into(),
        prefix: "sd".into(),
        claims: Default::default(),
    }
}

fn mk(b: &mut QuipuBackend, n: u32, req: CreateReq) -> String {
    engine::create(b, &ctx(n), &req).unwrap().0.id
}

fn task(title: &str) -> CreateReq {
    CreateReq {
        title: title.into(),
        ..Default::default()
    }
}

/// Current facts no `sd` verb writes: a missing, foreign or repeated status. The
/// shapes refuse them, so only this write skips the check.
fn raw(b: &mut QuipuBackend, graph: &str, iri: &str, facts: Vec<(String, Value)>, op: Op) {
    let store = b.store_mut();
    let g = store.graph_create(graph).unwrap();
    let checked = std::mem::replace(&mut store.shacl_config_mut().validate_on_write, false);
    let entity = store.intern(iri).unwrap();
    let datums: Vec<Datum> = facts
        .into_iter()
        .map(|(attribute, value)| Datum {
            entity,
            attribute: store.intern(&attribute).unwrap(),
            value,
            valid_from: ctx(0).now,
            valid_to: None,
            op,
        })
        .collect();
    store
        .transact_to_graph(&datums, &ctx(0).now, None, None, g)
        .unwrap();
    store.shacl_config_mut().validate_on_write = checked;
}

fn raw_item(b: &mut QuipuBackend, graph: &str, id: &str, kind: &str, statuses: &[&str]) {
    let class = b.store_mut().intern(&term::work_item()).unwrap();
    let mut facts = vec![
        (vocab::RDF_TYPE.to_string(), Value::Ref(class)),
        (term::identifier(), Value::Str(id.into())),
        (term::name(), Value::Str(format!("raw {id}"))),
        (term::issue_type(), Value::Str(kind.into())),
    ];
    facts.extend(
        statuses
            .iter()
            .map(|s| (term::status(), Value::Str((*s).into()))),
    );
    raw(b, graph, &vocab::item_iri(id), facts, Op::Assert);
}

fn foreign_status(b: &mut QuipuBackend, status: &str, op: Op) {
    raw(
        b,
        FOREIGN_GRAPH,
        FOREIGN,
        vec![(term::status(), Value::Str(status.into()))],
        op,
    );
}

struct Board {
    _dir: tempfile::TempDir,
    path: String,
    writer: QuipuBackend,
}

impl Board {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.db").to_str().unwrap().to_string();
        let writer = QuipuBackend::writable(Store::open(&path).unwrap(), GRAPH).unwrap();
        Self {
            _dir: dir,
            path,
            writer,
        }
    }

    /// The push reader's backend: a board-only projection with its read memo.
    fn reader(&self) -> QuipuBackend {
        let mut b = self.uncached();
        b.set_read_memo(true);
        b.set_read_observer(Some(observe));
        b
    }

    fn uncached(&self) -> QuipuBackend {
        let mut b = QuipuBackend::read_only(Store::open(&self.path).unwrap(), GRAPH);
        b.set_board_scope_only(true);
        b
    }
}

/// The ids whose readiness the tests name; the rest is compared as a whole.
struct Ids {
    open: String,
    on_open: String,
    on_closed: String,
    lapsed_deferral: String,
    future_deferral: String,
    lapsed_gate: String,
    active_gate: String,
}

fn populated() -> (Board, Ids) {
    let mut board = Board::new();
    let b = &mut board.writer;
    let ids: Vec<String> = [
        "open",
        "on open",
        "on closed",
        "closed",
        "past",
        "future",
        "lapsed",
        "active",
    ]
    .iter()
    .zip(1..)
    .map(|(title, n)| mk(b, n, task(title)))
    .collect();
    engine::dep_add(b, &ctx(20), &ids[1], &ids[0], "blocks").unwrap();
    engine::dep_add(b, &ctx(21), &ids[2], &ids[3], "blocks").unwrap();
    engine::close(b, &ctx(22), &ids[3..4], Some("done"), false).unwrap();
    for (id, until) in [(4, "2020-01-01T00:00:00Z"), (5, "2099-01-01T00:00:00Z")] {
        engine::defer(b, &ctx(23), &ids[id..=id], Some(until)).unwrap();
    }
    for (id, recheck) in [(6, 40), (7, 900)] {
        blockers::engine::gate(
            b,
            &ctx(24),
            &ids[id],
            "lead",
            "sign-off",
            Some(&ctx(recheck).now),
        )
        .unwrap();
    }
    // Hidden kinds for the footer: open, closed, and one that waits.
    let ops = |title: &str| CreateReq {
        issue_type: Some("ops".into()),
        ..task(title)
    };
    mk(b, 30, ops("ops open"));
    let done = mk(b, 31, ops("ops closed"));
    engine::close(b, &ctx(32), &[done], Some("done"), false).unwrap();
    let parked = mk(b, 33, ops("ops parked"));
    engine::defer(b, &ctx(34), &[parked], Some("2020-01-01T00:00:00Z")).unwrap();
    mk(
        b,
        35,
        CreateReq {
            labels: vec!["picked".into()],
            priority: Some("0".into()),
            ..task("labelled")
        },
    );
    // Statuses `sd` never writes, for ordinary items and for a hidden kind.
    raw_item(b, GRAPH, "sd-missing", "task", &[]);
    raw_item(b, GRAPH, "sd-unknown", "task", &["elsewhere"]);
    raw_item(b, GRAPH, "sd-twice", "task", &["blocked", "deferred"]);
    raw_item(b, GRAPH, "sd-ops-missing", "ops", &[]);
    raw_item(b, GRAPH, "sd-ops-unknown", "ops", &["elsewhere"]);
    // The ephemeral graph: its own items, and an overlay of a project item.
    for (title, kind) in [("ephemeral", "task"), ("ephemeral ops", "ops")] {
        mk(
            b,
            36,
            CreateReq {
                ephemeral: true,
                issue_type: Some(kind.into()),
                ..task(title)
            },
        );
    }
    let side = vocab::ephemeral_graph(GRAPH);
    raw_item(b, GRAPH, "sd-overlay", "ops", &["closed"]);
    raw_item(b, &side, "sd-overlay", "ops", &["open"]);
    let mut ids = ids.into_iter();
    let mut next = || ids.next().unwrap();
    let (open, on_open, on_closed, _closed) = (next(), next(), next(), next());
    let ids = Ids {
        open,
        on_open,
        on_closed,
        lapsed_deferral: next(),
        future_deferral: next(),
        lapsed_gate: next(),
        active_gate: next(),
    };
    (board, ids)
}

/// Everything a text `ready` prints from the store: the page and its footer.
fn answer(b: &QuipuBackend, now: u32, req: &ReadyReq) -> String {
    let page = engine::ready(b, &ctx(now), req, None).unwrap();
    let footer = HiddenKindReq::Ready(req.clone(), ctx(now).now);
    let hidden = engine::hidden_kind_count(b, &footer, None).unwrap();
    format!(
        "{}\n{:?}\n{:?}\ntotal={} more={} partial={} hidden={hidden}",
        seeds::output::page_text(&page, "ready"),
        page.issues,
        page.dependent_counts,
        page.total,
        page.has_more,
        page.directive_partial,
    )
}

fn ready_ids(b: &QuipuBackend, now: u32) -> Vec<String> {
    engine::ready(b, &ctx(now), &ReadyReq::default(), None)
        .unwrap()
        .issues
        .into_iter()
        .map(|s| s.id)
        .collect()
}

fn with_status(status: &str) -> SeedQuery {
    SeedQuery {
        statuses: Some([status.to_string()].into()),
        ..Default::default()
    }
}

/// The four selections of one text `ready`, and how many board scans they took.
fn scans(b: &QuipuBackend) -> usize {
    b.sync_read_memo().unwrap();
    SCANS.with(|n| n.set(0));
    b.ready_ids(None).unwrap();
    b.snapshot_where(&with_status("deferred")).unwrap();
    b.snapshot_where(&with_status("blocked")).unwrap();
    let footer = HiddenKindReq::Ready(ReadyReq::default(), ctx(60).now);
    b.hidden_kind_count(&footer).unwrap().unwrap();
    SCANS.with(Cell::get)
}

#[allow(dead_code)]
fn an_uncached_ready_scans_each_board_graph_once() {
    let mut board = Board::new();
    mk(&mut board.writer, 1, task("one"));
    let reader = board.reader();
    assert!(board
        .writer
        .store()
        .lookup(&vocab::ephemeral_graph(GRAPH))
        .unwrap()
        .is_none());
    assert_eq!(scans(&reader), 1, "project graph only");
    assert_eq!(scans(&reader), 0, "same transaction head");

    // A second graph is a second scan, however many selections share it.
    mk(
        &mut board.writer,
        2,
        CreateReq {
            ephemeral: true,
            ..task("side")
        },
    );
    assert_eq!(scans(&reader), 2, "project and ephemeral graph");

    // More items, statuses and kinds never add a scan.
    for (n, status) in ["blocked", "deferred", "elsewhere", "closed", "open"]
        .into_iter()
        .enumerate()
    {
        for kind in ["task", "ops"] {
            raw_item(
                &mut board.writer,
                GRAPH,
                &format!("sd-{kind}-{n}"),
                kind,
                &[status],
            );
        }
        assert_eq!(scans(&reader), 2, "after adding {status}");
    }
}

#[allow(dead_code)]
fn a_shared_scan_answers_exactly_like_an_uncached_backend() {
    let (board, ids) = populated();
    let reader = board.reader();
    let plain = board.uncached();
    let filtered = |filter: Filter| ReadyReq {
        filter,
        ..Default::default()
    };
    let requests = [
        ReadyReq::default(),
        ReadyReq {
            include_deferred: true,
            ..Default::default()
        },
        ReadyReq {
            limit: Some(2),
            ..Default::default()
        },
        ReadyReq {
            sort: Some("hybrid".into()),
            ..Default::default()
        },
        ReadyReq {
            sort: Some("oldest".into()),
            ..Default::default()
        },
        filtered(Filter {
            labels: vec!["picked".into()],
            ..Default::default()
        }),
        filtered(Filter {
            issue_type: Some("ops".into()),
            ..Default::default()
        }),
    ];
    // Before and after the short gate's recheck instant, cold and warm.
    for now in [36, 60] {
        for req in &requests {
            let expected = answer(&plain, now, req);
            drop_memo(&reader, &board);
            assert_eq!(answer(&reader, now, req), expected, "cold {now} {req:?}");
            assert_eq!(answer(&reader, now, req), expected, "warm {now} {req:?}");
        }
    }
    let ready = ready_ids(&reader, 60);
    for id in [
        &ids.open,
        &ids.on_closed,
        &ids.lapsed_deferral,
        &ids.lapsed_gate,
    ] {
        assert!(ready.contains(id), "{id} is ready: {ready:?}");
    }
    for id in [&ids.on_open, &ids.future_deferral, &ids.active_gate] {
        assert!(!ready.contains(id), "{id} is not ready: {ready:?}");
    }
    // Lapsing is decided per request, from the SAME cached index.
    assert!(!ready_ids(&reader, 36).contains(&ids.lapsed_gate));

    // Every selection the index can answer, against the uncached scan.
    for status in ["open", "closed", "blocked", "deferred", "elsewhere", "none"] {
        for other_statuses in [false, true] {
            let query = SeedQuery {
                other_statuses,
                ..with_status(status)
            };
            assert_eq!(
                format!("{:?}", reader.snapshot_where(&query).unwrap()),
                format!("{:?}", plain.snapshot_where(&query).unwrap()),
                "{status} other={other_statuses}"
            );
        }
    }
}

/// Start the next read cold: another handle commits a fact outside the board.
fn drop_memo(reader: &QuipuBackend, board: &Board) {
    let mut other =
        QuipuBackend::writable(Store::open(&board.path).unwrap(), "urn:test:unrelated").unwrap();
    mk(&mut other, 1, task("elsewhere"));
    reader.sync_read_memo().unwrap();
}

#[allow(dead_code)]
fn a_commit_is_never_answered_from_the_previous_scan() {
    let mut board = Board::new();
    let id = mk(&mut board.writer, 1, task("moves"));
    mk(&mut board.writer, 2, task("stays"));
    let reader = board.reader();
    assert!(scans(&reader) > 0);
    let update = |board: &mut Board, n, status: &str| {
        engine::update(
            &mut board.writer,
            &ctx(n),
            std::slice::from_ref(&id),
            &UpdateReq {
                status: Some(status.into()),
                ..Default::default()
            },
        )
        .unwrap();
    };
    // Even before the next read starts, a selection this index has not answered
    // yet sees the commit: an index of an older head is not used.
    update(&mut board, 3, "in_progress");
    let moved = reader.snapshot_where(&with_status("in_progress")).unwrap();
    assert!(moved.seeds.contains_key(&id), "{moved:?}");

    // A new read rebuilds the scan and agrees with an uncached backend.
    let plain = board.uncached();
    for (n, status) in [(4, "open"), (5, "in_progress"), (6, "open")] {
        update(&mut board, n, status);
        assert_eq!(scans(&reader), 1, "{status}");
        let req = ReadyReq::default();
        assert_eq!(answer(&reader, 60, &req), answer(&plain, 60, &req));
        assert_eq!(ready_ids(&reader, 60).contains(&id), status == "open");
    }
}

#[allow(dead_code)]
fn an_external_blocker_is_still_evaluated_on_every_ready() {
    let mut board = Board::new();
    let b = &mut board.writer;
    let id = mk(b, 1, task("external prerequisite"));
    foreign_status(b, "open", Op::Assert);
    blockers::engine::add(
        b,
        &ctx(3),
        &id,
        Blocker {
            iri: FOREIGN.into(),
            graph: Some(FOREIGN_GRAPH.into()),
            ask: blockers::condition::ask_for(FOREIGN, "closed").unwrap(),
            condition: "closed".into(),
            state: State::Unknown,
            observed_at: None,
            actor: "tester".into(),
            created_at: ctx(3).now,
        },
    )
    .unwrap();
    foreign_status(b, "closed", Op::Assert);
    assert!(blockers::engine::reconcile(b, &ctx(6), &id)
        .unwrap()
        .is_some());
    let reader = board.reader();
    let plain = board.uncached();
    reader.sync_read_memo().unwrap();
    assert_eq!(ready_ids(&reader, 60), std::slice::from_ref(&id));
    assert_eq!(ready_ids(&plain, 60), std::slice::from_ref(&id));

    // The recorded state still says done and the item still says open. Only a
    // fresh look at the condition can hold it back, and it must, even in a
    // read whose memo and shared index were filled before the change.
    foreign_status(&mut board.writer, "closed", Op::Retract);
    assert!(ready_ids(&plain, 60).is_empty());
    assert!(ready_ids(&reader, 60).is_empty(), "before the memo syncs");
    reader.sync_read_memo().unwrap();
    assert!(ready_ids(&reader, 60).is_empty(), "after the memo syncs");
}

// ---- differential walk: random commits, memoized reader against plain ----
struct Rng(u64);
impl Rng {
    fn n(&mut self, k: u64) -> u64 {
        self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17;
        self.0 % k
    }
}
thread_local! {
    static HOOK: std::cell::RefCell<Option<(usize, String)>> = const { std::cell::RefCell::new(None) };
    static FIRED: Cell<usize> = const { Cell::new(0) };
}
/// Commits from another handle in the middle of a read, at the n-th phase edge.
fn intrude(phase: ReadPhase, _begin: bool) {
    if !matches!(phase, ReadPhase::SelectionQuery | ReadPhase::SelectionDecode) { return; }
    let path = HOOK.with(|h| {
        let mut h = h.borrow_mut();
        match h.as_mut() {
            Some((0, _)) => h.take().map(|(_, p)| p),
            Some((n, _)) => { *n -= 1; None }
            None => None,
        }
    });
    if let Some(path) = path {
        let mut w = QuipuBackend::writable(Store::open(&path).unwrap(), GRAPH).unwrap();
        let n = FIRED.get() as u32;
        FIRED.set(FIRED.get() + 1);
        let id = mk(&mut w, 100 + n % 1000, task(&format!("intruder {n}")));
        if n % 2 == 0 { engine::defer(&mut w, &ctx(23), &[id], Some("2020-01-01T00:00:00Z")).unwrap(); }
    }
}
/// Text and JSON of a ready, and of a list.
fn printed(b: &QuipuBackend, now: u32, req: &ReadyReq) -> String {
    let page = engine::ready(b, &ctx(now), req, None).unwrap();
    format!("{}\n{}", answer(b, now, req), seeds::output::seeds_json(&page.issues))
}
fn listing(b: &QuipuBackend, all: bool) -> String {
    let req = engine::ListReq { all, ..Default::default() };
    let p = engine::list(b, &req, None).unwrap();
    let n = engine::hidden_kind_count(b, &HiddenKindReq::List(req), None).unwrap();
    format!("{}\n{}\n{n}", seeds::output::page_text(&p, "list"), seeds::output::list_json(&p))
}

/// One item that waits on work in a foreign graph; its recorded state is done.
fn external_item(b: &mut QuipuBackend) -> String {
    let id = mk(b, 1, task("external prerequisite"));
    foreign_status(b, "open", Op::Assert);
    let blocker = Blocker {
        iri: FOREIGN.into(),
        graph: Some(FOREIGN_GRAPH.into()),
        ask: blockers::condition::ask_for(FOREIGN, "closed").unwrap(),
        condition: "closed".into(),
        state: State::Unknown,
        observed_at: None,
        actor: "tester".into(),
        created_at: ctx(3).now,
    };
    blockers::engine::add(b, &ctx(3), &id, blocker).unwrap();
    foreign_status(b, "closed", Op::Assert);
    assert!(blockers::engine::reconcile(b, &ctx(6), &id).unwrap().is_some());
    id
}
fn digest(h: &mut std::collections::hash_map::DefaultHasher, s: &str) {
    std::hash::Hash::hash(s, h);
}

#[test]
fn random_commits_never_leave_a_stale_index() {
    let seeds: u64 = std::env::var("FUZZ_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
    // Without commits inside a read the walk is the same for every build, so
    // two builds that answer alike print the same digest.
    let quiet = std::env::var("FUZZ_QUIET").is_ok();
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    let (mut checks, mut rounds, mut held, mut free) = (0, 0, 0, 0);
    for seed in 1..=seeds {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let (mut board, _) = populated();
        let external = external_item(&mut board.writer);
        let mut done = true;
        let mut reader = board.reader();
        reader.set_read_observer(Some(intrude));
        let plain = board.uncached();
        let mut ids: Vec<String> = vec![];
        for step in 0..40u32 {
            rounds += 1;
            for _ in 0..r.n(3) {
                let n = 100 + step;
                let kind = ["task", "ops", "ask"][r.n(2) as usize];
                let b = &mut board.writer;
                match r.n(7) {
                    0 | 1 => ids.push(mk(b, n, CreateReq { issue_type: Some(kind.into()), ephemeral: r.n(3) == 0, ..task(&format!("w{seed}-{step}-{}", ids.len())) })),
                    2 if !ids.is_empty() => {
                        let id = ids[r.n(ids.len() as u64) as usize].clone();
                        let to = ["open", "in_progress", "blocked", "deferred"][r.n(4) as usize];
                        let _ = engine::update(b, &ctx(n), &[id], &UpdateReq { status: Some(to.into()), ..Default::default() });
                    }
                    3 if !ids.is_empty() => {
                        let id = ids[r.n(ids.len() as u64) as usize].clone();
                        let until = ["2026-09-30T00:00:50Z", "2020-01-01T00:00:00Z", "2099-01-01T00:00:00Z"][r.n(3) as usize];
                        let _ = engine::defer(b, &ctx(n), &[id], Some(until));
                    }
                    4 if !ids.is_empty() => {
                        let id = ids[r.n(ids.len() as u64) as usize].clone();
                        let _ = blockers::engine::gate(b, &ctx(n), &id, "lead", "ok", Some(&ctx(50).now));
                    }
                    5 if ids.len() > 1 => {
                        let a = ids[r.n(ids.len() as u64) as usize].clone();
                        let c = ids[r.n(ids.len() as u64) as usize].clone();
                        let _ = engine::dep_add(b, &ctx(n), &a, &c, "blocks");
                    }
                    6 if !ids.is_empty() => {
                        let id = ids[r.n(ids.len() as u64) as usize].clone();
                        let _ = engine::close(b, &ctx(n), &[id], Some("x"), false);
                    }
                    _ => {
                        foreign_status(b, "closed", if done { Op::Retract } else { Op::Assert });
                        done = !done;
                    }
                }
            }
            // Sometimes a commit lands inside the read; that answer may mix cuts
            // (as before), but it must not poison the next one.
            if r.n(3) == 0 && !quiet {
                HOOK.with(|h| *h.borrow_mut() = Some((r.n(14) as usize, board.path.clone())));
                reader.sync_read_memo().unwrap();
                let _ = engine::ready(&reader, &ctx(60), &ReadyReq::default(), None);
                HOOK.with(|h| *h.borrow_mut() = None);
            }
            reader.sync_read_memo().unwrap();
            let req = ReadyReq { include_deferred: r.n(2) == 0, ..Default::default() };
            // Before and after the 00:00:50 deferral and gate instants, one memo.
            for now in [40, 60] {
                if r.n(2) == 0 { assert_eq!(listing(&reader, false), listing(&plain, false), "list {seed}/{step}"); }
                let got = printed(&reader, now, &req);
                assert_eq!(got, printed(&plain, now, &req), "ready {seed}/{step}/{now}");
                let listed = listing(&reader, now == 40);
                assert_eq!(listed, listing(&plain, now == 40), "list after ready {seed}/{step}");
                digest(&mut hash, &got);
                digest(&mut hash, &listed);
                assert_eq!(ready_ids(&reader, now).contains(&external), done, "external {seed}/{step}");
                if done { free += 1 } else { held += 1 }
                checks += 2;
            }
        }
    }
    let digest = std::hash::Hasher::finish(&hash);
    println!("FUZZ quiet={quiet} seeds={seeds} rounds={rounds} checks={checks} external_done={free} external_open={held} intrusions={} digest={digest:x}", FIRED.get());
    assert_eq!(FIRED.get() > 0, !quiet);
    assert!(free > 0 && held > 0);
}
