//! An uncached `ready` on the push reader reads each board graph ONCE. The
//! candidate, deferred, blocked and text-footer selections share that scan, and
//! the answer equals an uncached backend's on the same store.
// Two handles on one store file stand in for the reader and a writer.
#![cfg(not(target_arch = "wasm32"))]
#![allow(clippy::unwrap_used, clippy::disallowed_methods)]

use quipu::store::{Datum, Store};
use quipu::types::{Op, Value};
use seeds::backend::{Backend, Ctx, SeedQuery};
use seeds::blockers::{self, Blocker, State};
use seeds::engine::{self, CreateReq, Filter, HiddenKindReq, ListReq, ReadyReq, UpdateReq};
use seeds::quipu_backend::{QuipuBackend, ReadPhase};
use seeds::vocab::{self, term};
use std::cell::Cell;
use std::collections::BTreeMap;

const GRAPH: &str = "urn:test:one-scan";
const FOREIGN: &str = "urn:test:foreign-work";
const FOREIGN_GRAPH: &str = "urn:test:foreign-project";

thread_local! {
    static SCANS: Cell<usize> = const { Cell::new(0) };
    static QUERIES: Cell<usize> = const { Cell::new(0) };
}

fn observe(phase: ReadPhase, begin: bool) {
    if begin && matches!(phase, ReadPhase::SelectionQuery) {
        SCANS.with(|n| n.set(n.get() + 1));
    }
    if begin && matches!(phase, ReadPhase::SelectionQuery | ReadPhase::WholeQuery) {
        QUERIES.with(|n| n.set(n.get() + 1));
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
        "{}\n{}\n{:?}\ntotal={} more={} partial={} hidden={hidden}",
        seeds::output::page_text(&page, "ready"),
        seeds::output::seeds_json(&page.issues),
        page.issues,
        page.total,
        page.has_more,
        page.directive_partial,
    )
}

fn ready_ids(b: &QuipuBackend, now: u32) -> Vec<String> {
    filtered_ready_ids(b, now, &ReadyReq::default())
}

fn filtered_ready_ids(b: &QuipuBackend, now: u32, req: &ReadyReq) -> Vec<String> {
    engine::ready(b, &ctx(now), req, None)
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

#[test]
fn an_uncached_ready_scans_each_board_graph_once() {
    let mut board = Board::new();
    mk(&mut board.writer, 1, task("one"));
    let reader = board.reader();
    assert!(
        board
            .writer
            .store()
            .lookup(&vocab::ephemeral_graph(GRAPH))
            .unwrap()
            .is_none()
    );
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

#[test]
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

#[test]
fn a_shared_ready_scan_stays_neutral_across_filters() {
    let (board, ids) = populated();
    let reader = board.reader();
    let plain = board.uncached();
    let head = reader.store().transaction_head().unwrap();
    // Priority bounds apply after selection. An exact priority would also
    // count scoped deferred and blocked queries as SelectionQuery phases.
    let bounded = |filter| ReadyReq {
        filter,
        ..Default::default()
    };
    let regular = bounded(Filter {
        priority_min: Some("2".into()),
        ..Default::default()
    });
    let urgent = bounded(Filter {
        priority_max: Some("1".into()),
        ..Default::default()
    });
    let all = ReadyReq::default();
    let regular_ids = filtered_ready_ids(&plain, 60, &regular);
    let urgent_ids = filtered_ready_ids(&plain, 60, &urgent);
    let all_ids = filtered_ready_ids(&plain, 60, &all);
    assert!(regular_ids.contains(&ids.open));
    assert!(!urgent_ids.is_empty());
    assert!(urgent_ids.iter().all(|id| !regular_ids.contains(id)));
    assert!(
        regular_ids
            .iter()
            .chain(&urgent_ids)
            .all(|id| all_ids.contains(id))
    );

    for (req, expected, scans) in [
        (&regular, &regular_ids, 2),
        (&urgent, &urgent_ids, 0),
        (&all, &all_ids, 0),
        (&regular, &regular_ids, 0),
    ] {
        SCANS.with(|n| n.set(0));
        reader.sync_read_memo().unwrap();
        assert_eq!(&filtered_ready_ids(&reader, 60, req), expected, "{req:?}");
        assert_eq!(SCANS.with(Cell::get), scans, "{req:?}");
        assert_eq!(reader.store().transaction_head().unwrap(), head);
    }
}

#[test]
fn a_warm_ready_index_rechecks_gates_in_both_time_directions() {
    let (board, ids) = populated();
    let reader = board.reader();
    let plain = board.uncached();
    let head = reader.store().transaction_head().unwrap();
    let req = ReadyReq {
        sort: Some("oldest".into()),
        limit: Some(2),
        ..Default::default()
    };

    assert_eq!(scans(&reader), 2, "prime both board graphs");
    for (now, lapsed) in [(39, false), (40, true), (41, true), (39, false)] {
        reader.sync_read_memo().unwrap();
        assert_eq!(
            answer(&reader, now, &req),
            answer(&plain, now, &req),
            "{now}"
        );

        // Check membership independently of where the page ends.
        let ready = ready_ids(&reader, now);
        assert_eq!(
            ready.contains(&ids.lapsed_gate),
            lapsed,
            "short gate at {now}"
        );
        assert!(!ready.contains(&ids.active_gate), "long gate at {now}");
        assert_eq!(reader.store().transaction_head().unwrap(), head);
        assert_eq!(scans(&reader), 0, "warm selections at {now}");
    }
}

/// Start the next read cold: another handle commits a fact outside the board.
fn drop_memo(reader: &QuipuBackend, board: &Board) {
    let mut other =
        QuipuBackend::writable(Store::open(&board.path).unwrap(), "urn:test:unrelated").unwrap();
    mk(&mut other, 1, task("elsewhere"));
    reader.sync_read_memo().unwrap();
}

#[test]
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

fn require_foreign_closed(b: &mut QuipuBackend, id: &str, n: u32) {
    blockers::engine::add(
        b,
        &ctx(n),
        id,
        Blocker {
            iri: FOREIGN.into(),
            graph: Some(FOREIGN_GRAPH.into()),
            ask: blockers::condition::ask_for(FOREIGN, "closed").unwrap(),
            condition: "closed".into(),
            state: State::Unknown,
            observed_at: None,
            actor: "tester".into(),
            created_at: ctx(n).now,
        },
    )
    .unwrap();
}

#[test]
fn an_external_blocker_is_still_evaluated_on_every_ready() {
    let mut board = Board::new();
    let b = &mut board.writer;
    let id = mk(b, 1, task("external prerequisite"));
    foreign_status(b, "open", Op::Assert);
    require_foreign_closed(b, &id, 3);
    foreign_status(b, "closed", Op::Assert);
    assert!(
        blockers::engine::reconcile(b, &ctx(6), &id)
            .unwrap()
            .is_some()
    );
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

#[test]
fn a_shared_foreign_condition_only_gates_its_two_dependents() {
    let mut board = Board::new();
    let b = &mut board.writer;
    let first = mk(b, 1, task("first dependent"));
    let second = mk(b, 2, task("second dependent"));
    let independent = mk(b, 3, task("independent"));
    foreign_status(b, "closed", Op::Assert);
    require_foreign_closed(b, &first, 4);
    require_foreign_closed(b, &second, 5);

    let reader = board.reader();
    let plain = board.uncached();
    let mut all = vec![first, second, independent.clone()];
    all.sort();
    let check = |expected: &[String]| {
        let mut ids = ready_ids(&reader, 60);
        assert_eq!(ids, ready_ids(&plain, 60));
        ids.sort();
        assert_eq!(ids, expected);
    };

    reader.sync_read_memo().unwrap();
    check(&all);
    // Keep the same memo across both changes to the foreign graph.
    foreign_status(&mut board.writer, "closed", Op::Retract);
    check(std::slice::from_ref(&independent));
    foreign_status(&mut board.writer, "closed", Op::Assert);
    check(&all);
}

/// Ready items that others depend on, one per dependency type in turn.
fn add_ready_with_dependents(b: &mut QuipuBackend, from: u32, count: u32) {
    let kinds = ["blocks", "parent-child", "related", "discovered-from"];
    for n in from..from + count {
        let target = mk(b, n, task(&format!("target {n}")));
        let source = mk(b, n, task(&format!("source {n}")));
        let kind = kinds[n as usize % kinds.len()];
        engine::dep_add(b, &ctx(n), &source, &target, kind).unwrap();
    }
}

/// Queries one uncached `ready` sends, as text (with its footer) or as JSON.
fn ready_queries(reader: &QuipuBackend, board: &Board, text: bool) -> (usize, usize) {
    drop_memo(reader, board);
    QUERIES.with(|n| n.set(0));
    let req = ReadyReq::default();
    let page = engine::ready(reader, &ctx(900), &req, None).unwrap();
    if text {
        let footer = HiddenKindReq::Ready(req, ctx(900).now);
        engine::hidden_kind_count(reader, &footer, None).unwrap();
    }
    (QUERIES.with(Cell::get), page.issues.len())
}

#[test]
fn the_queries_of_an_uncached_ready_do_not_grow_with_the_ready_items() {
    let mut board = Board::new();
    // Both board graphs exist from the start, so only the items grow.
    mk(
        &mut board.writer,
        1,
        CreateReq {
            ephemeral: true,
            ..task("side")
        },
    );
    add_ready_with_dependents(&mut board.writer, 2, 4);
    let reader = board.reader();
    let small = [true, false].map(|text| ready_queries(&reader, &board, text));
    add_ready_with_dependents(&mut board.writer, 6, 60);
    let large = [true, false].map(|text| ready_queries(&reader, &board, text));
    for ((few, before), (many, after)) in small.into_iter().zip(large) {
        assert!(few > 0, "the observer counts queries");
        assert!(after >= before + 60, "{before} -> {after} ready items");
        assert_eq!(many, few, "{before} -> {after} ready items");
    }
}

/// `list` still counts what `ready` leaves out, also from the same memo, and a
/// `ready --json` row is the `list --json` row without that one key.
#[test]
fn only_list_prints_dependent_counts() {
    let mut board = Board::new();
    add_ready_with_dependents(&mut board.writer, 1, 12);
    let reader = board.reader();
    let all = ListReq {
        limit: Some(0),
        ..Default::default()
    };
    let list = |b: &QuipuBackend| {
        let page = engine::list(b, &all, None).unwrap();
        seeds::output::list_json(&page)
    };
    let expected = list(&board.uncached());
    drop_memo(&reader, &board);
    let page = engine::ready(&reader, &ctx(900), &ReadyReq::default(), None).unwrap();
    assert!(page.dependent_counts.is_empty());
    assert_eq!(list(&reader), expected, "list after ready");

    let mut listed: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    let mut counted = 0;
    for row in expected["issues"].as_array().unwrap() {
        let mut row = row.clone();
        let count = row.as_object_mut().unwrap().remove("dependent_count");
        counted += count.unwrap().as_u64().unwrap();
        listed.insert(row["id"].as_str().unwrap().to_string(), row);
    }
    assert_eq!(counted, 12, "one dependent for each target");
    let rows = seeds::output::seeds_json(&page.issues);
    let rows = rows.as_array().unwrap();
    // Three of the twelve sources wait on their target.
    assert_eq!(rows.len(), 21);
    for row in rows {
        assert_eq!(row, &listed[row["id"].as_str().unwrap()]);
    }
}

mod census {
    use super::*;
    use seeds::backend::{SeedWrite, WriteBatch};
    use seeds::model::Seed;
    use std::time::Instant;

    fn population(name: &str, default: usize) -> usize {
        match std::env::var(name) {
            Ok(value) => value.parse().unwrap(),
            Err(std::env::VarError::NotPresent) => default,
            Err(error) => panic!("{name} {error}"),
        }
    }

    fn id(index: usize) -> String {
        format!("sd-{index:08}")
    }

    fn fixture(active: usize, blocked: usize, closed: usize) -> Board {
        assert!(active > 0, "the first active seed is the prerequisite");
        let mut board = Board::new();
        let at = ctx(1);
        let total = active + blocked + closed;
        for start in (0..total).step_by(500) {
            let mut batch = WriteBatch {
                source: "seeds:fixture".into(),
                ..Default::default()
            };
            for i in start..total.min(start + 500) {
                let done = i >= active + blocked;
                let mut seed = Seed {
                    id: id(i),
                    title: format!("Synthetic task {i}"),
                    issue_type: "task".into(),
                    priority: (i % 5) as u8,
                    status: if done { "closed" } else { "open" }.into(),
                    created_at: at.now.clone(),
                    updated_at: at.now.clone(),
                    closed_at: done.then(|| at.now.clone()),
                    revision: 1,
                    ..Default::default()
                };
                if i >= active && !done {
                    seed.blocked_on.insert(id(0));
                }
                batch.seeds.push(SeedWrite {
                    seed,
                    expected_revision: None,
                });
            }
            board.writer.commit(&batch, &at).unwrap();
        }
        board
    }

    fn measure(reader: &QuipuBackend, phase: &str, expected_title: Option<&str>) -> Vec<String> {
        SCANS.with(|n| n.set(0));
        QUERIES.with(|n| n.set(0));
        let start = Instant::now();
        reader.sync_read_memo().unwrap();
        let page = engine::ready(reader, &ctx(60), &ReadyReq::default(), None).unwrap();
        let rows = seeds::output::seeds_json(&page.issues);
        let render = start.elapsed();
        let start = Instant::now();
        let json = rows.to_string();
        let serialize = start.elapsed();
        eprintln!(
            "{phase} rows={} bytes={} scans={} queries={} render={render:?} serialize={serialize:?}",
            page.issues.len(),
            json.len(),
            SCANS.with(Cell::get),
            QUERIES.with(Cell::get)
        );
        assert!(!page.has_more && page.issues.len() == page.total);
        // Decode outside the measured intervals to check the actual wire order.
        let decoded: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        if let Some(title) = expected_title {
            let prerequisite = id(0);
            let row = decoded
                .iter()
                .find(|row| row["id"] == prerequisite)
                .unwrap();
            assert_eq!(row["title"], title, "{phase} prerequisite title");
        }
        decoded
            .into_iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// SEEDS_ACTIVE=30000 SEEDS_BLOCKED=10000 SEEDS_CLOSED=10000 cargo test --release --test ready_one_scan ready_census -- --ignored --nocapture
    #[test]
    #[ignore = "synthetic unlimited ready JSON benchmark"]
    fn ready_census() {
        let active = population("SEEDS_ACTIVE", 12);
        let blocked = population("SEEDS_BLOCKED", 4);
        let closed = population("SEEDS_CLOSED", 4);
        let start = Instant::now();
        let mut board = fixture(active, blocked, closed);
        let reader = board.reader();
        eprintln!(
            "active={active} blocked={blocked} closed={closed} setup={:?}",
            start.elapsed()
        );

        let cold = measure(&reader, "cold", None);
        let warm = measure(&reader, "warm", None);
        let reference = ready_ids(&board.uncached(), 60);
        assert_eq!(reference.len(), active);
        assert!(cold == reference, "cold ready IDs or order differ");
        assert!(warm == reference, "warm ready IDs or order differ");

        let prerequisite = [id(0)];
        let title = "Renamed prerequisite";
        engine::update(
            &mut board.writer,
            &ctx(2),
            &prerequisite,
            &UpdateReq {
                title: Some(title.into()),
                ..Default::default()
            },
        )
        .unwrap();
        let mut edited = measure(&reader, "metadata", Some(title));
        assert!(
            edited == ready_ids(&board.uncached(), 60),
            "metadata ready IDs or order differ"
        );
        let mut expected = cold;
        expected.sort_unstable();
        edited.sort_unstable();
        assert!(edited == expected, "title edit changed membership");

        engine::close(&mut board.writer, &ctx(3), &prerequisite, None, false).unwrap();
        let mut released = measure(&reader, "closed", None);
        assert!(
            released == ready_ids(&board.uncached(), 60),
            "closed ready IDs or order differ"
        );
        released.sort_unstable();
        assert!(
            released != expected,
            "closing prerequisite left membership unchanged"
        );
        assert!(
            released.into_iter().eq((1..active + blocked).map(id)),
            "expected the remaining active seeds and every released dependent"
        );
    }
}
