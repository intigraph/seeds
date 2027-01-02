//! A `ready` after a commit takes what the reader holds along instead of
//! scanning the board again. Its rows and their order must be those of a
//! backend that holds nothing, which still answers through the SPARQL
//! selections, for any board and any commits in between.
// Two handles on one store file stand in for the reader and a writer.
#![cfg(not(target_arch = "wasm32"))]
#![allow(clippy::unwrap_used, clippy::disallowed_methods)]

use quipu::store::{Datum, Store};
use quipu::types::{Op, Value};
use seeds::backend::{Backend, Ctx};
use seeds::engine::{self, CreateReq, Filter, HiddenKindReq, ReadyReq, UpdateReq};
use seeds::error::SdError;
use seeds::quipu_backend::{QuipuBackend, ReadPhase};
use seeds::vocab::{self, term};
use std::cell::Cell;

const GRAPH: &str = "urn:test:after-commits";
/// The label of an item that `ready` never offers.
const RESERVED: &str = "deploy-operation";

thread_local! {
    static SCANS: Cell<usize> = const { Cell::new(0) };
    static FACTS: Cell<usize> = const { Cell::new(0) };
}

fn observe(phase: ReadPhase, begin: bool) {
    match phase {
        ReadPhase::SelectionQuery if begin => SCANS.with(|n| n.set(n.get() + 1)),
        ReadPhase::FactsRead if begin => FACTS.with(|n| n.set(n.get() + 1)),
        _ => {}
    }
}

fn ctx(n: u32) -> Ctx {
    Ctx {
        now: format!(
            "2026-09-30T{:02}:{:02}:{:02}Z",
            n / 3600,
            n / 60 % 60,
            n % 60
        ),
        actor: "tester".into(),
        prefix: "sd".into(),
        claims: Default::default(),
    }
}

fn task(title: &str) -> CreateReq {
    CreateReq {
        title: title.into(),
        ..Default::default()
    }
}

struct Board {
    _dir: tempfile::TempDir,
    path: String,
    writer: QuipuBackend,
    clock: u32,
}

impl Board {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.db").to_str().unwrap().to_string();
        let mut writer = QuipuBackend::writable(Store::open(&path).unwrap(), GRAPH).unwrap();
        // The random boards also hold states that `sd` refuses to write.
        writer.store_mut().shacl_config_mut().validate_on_write = false;
        Self {
            _dir: dir,
            path,
            writer,
            clock: 0,
        }
    }

    fn uncached(&self) -> QuipuBackend {
        let mut b = QuipuBackend::read_only(Store::open(&self.path).unwrap(), GRAPH);
        b.set_board_scope_only(true);
        b
    }

    /// The push reader's backend.
    fn reader(&self) -> QuipuBackend {
        let mut b = self.uncached();
        b.set_read_memo(true);
        b.set_read_observer(Some(observe));
        b
    }

    fn tick(&mut self) -> Ctx {
        self.clock += 1;
        ctx(self.clock)
    }

    fn create(&mut self, req: CreateReq) -> String {
        let now = self.tick();
        engine::create(&mut self.writer, &now, &req).unwrap().0.id
    }

    fn update(&mut self, id: &str, req: UpdateReq) {
        let now = self.tick();
        engine::update(&mut self.writer, &now, &[id.to_string()], &req).unwrap();
    }

    fn title(&mut self, id: &str, title: &str) {
        self.update(
            id,
            UpdateReq {
                title: Some(title.into()),
                ..Default::default()
            },
        );
    }

    /// Facts as a foreign writer may leave them, in one commit.
    fn raw(&mut self, graph: &str, id: &str, facts: Vec<(String, Value)>, op: Op) {
        let now = self.tick().now;
        let store = self.writer.store_mut();
        let g = store.graph_create(graph).unwrap();
        let entity = store.intern(&vocab::item_iri(id)).unwrap();
        let datums: Vec<Datum> = facts
            .into_iter()
            .map(|(attribute, value)| Datum {
                entity,
                attribute: store.intern(&attribute).unwrap(),
                value,
                valid_from: now.clone(),
                valid_to: None,
                op,
            })
            .collect();
        store
            .transact_to_graph(&datums, &now, None, None, g)
            .unwrap();
    }
}

/// Everything a text and a JSON `ready` print from the store.
fn answer(b: &QuipuBackend, now: u32, req: &ReadyReq) -> Result<String, SdError> {
    let page = engine::ready(b, &ctx(now), req, None)?;
    let footer = HiddenKindReq::Ready(req.clone(), ctx(now).now);
    Ok(format!(
        "{}\n{:?}\ntotal={} more={} partial={} hidden={}",
        seeds::output::seeds_json(&page.issues),
        page.issues,
        page.total,
        page.has_more,
        page.directive_partial,
        engine::hidden_kind_count(b, &footer, None)?,
    ))
}

/// A text `ready`, and how many board scans and item reads it took.
fn cost(reader: &QuipuBackend) -> (usize, usize, Vec<String>) {
    SCANS.with(|n| n.set(0));
    FACTS.with(|n| n.set(0));
    reader.sync_read_memo().unwrap();
    let page = engine::ready(reader, &ctx(3600), &ReadyReq::default(), None).unwrap();
    let footer = HiddenKindReq::Ready(ReadyReq::default(), ctx(3600).now);
    engine::hidden_kind_count(reader, &footer, None).unwrap();
    (
        SCANS.with(Cell::get),
        FACTS.with(Cell::get),
        page.issues.into_iter().map(|s| s.title).collect(),
    )
}

/// A small fixed generator, so that a failing board can be run again.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(sides).unwrap()).unwrap()
    }
    fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.roll(of.len())]
    }
}

/// One random commit. A change that `sd` refuses writes nothing.
fn change(board: &mut Board, dice: &mut Dice, ids: &mut Vec<String>) {
    let now = board.tick();
    let n = board.clock;
    let id = dice.pick(ids).clone();
    let other = dice.pick(ids).clone();
    let one = std::slice::from_ref(&id);
    let set = |req: UpdateReq| req;
    match dice.roll(17) {
        0 | 1 => {
            let req = CreateReq {
                issue_type: Some((*dice.pick(&["task", "ops", "bug"])).into()),
                priority: Some(dice.roll(5).to_string()),
                labels: vec![(*dice.pick(&["left", "right"])).into()],
                assignee: (dice.roll(2) == 0).then(|| "someone".into()),
                parent: (dice.roll(3) == 0).then_some(id),
                ephemeral: dice.roll(5) == 0,
                ..task(&format!("item {n}"))
            };
            if let Ok((seed, ..)) = engine::create(&mut board.writer, &now, &req) {
                ids.push(seed.id);
            }
        }
        2 => {
            let _ = engine::close(&mut board.writer, &now, one, Some("done"), true);
        }
        3 => {
            let _ = engine::reopen(&mut board.writer, &now, one, None);
        }
        4 | 5 => {
            let _ = engine::dep_add(&mut board.writer, &now, &id, &other, "blocks");
        }
        6 => {
            let _ = engine::dep_remove(&mut board.writer, &now, &id, &other, "blocks");
        }
        7 => {
            let until = *dice.pick(&[
                "2020-01-01T00:00:00Z",
                "2026-09-30T00:30:00Z",
                "2099-01-01T00:00:00Z",
            ]);
            let _ = engine::defer(&mut board.writer, &now, one, Some(until));
        }
        8 => {
            let _ = engine::undefer(&mut board.writer, &now, one);
        }
        9 => {
            let _ = engine::delete(&mut board.writer, &now, one, "gone", false, true, false);
        }
        10 => {
            let _ = seeds::blockers::engine::gate(
                &mut board.writer,
                &now,
                &id,
                "lead",
                "sign-off",
                Some("2026-09-30T00:30:00Z"),
            );
        }
        11 | 12 => {
            let req = set(UpdateReq {
                title: Some(format!("renamed {n}")),
                priority: Some(dice.roll(5).to_string()),
                ..Default::default()
            });
            let _ = engine::update(&mut board.writer, &now, one, &req);
        }
        13 => {
            let status = *dice.pick(&["open", "in_progress", "blocked", "in_review"]);
            let req = set(UpdateReq {
                status: Some(status.into()),
                ..Default::default()
            });
            let _ = engine::update(&mut board.writer, &now, one, &req);
        }
        14 => {
            // A second status, or the only one gone.
            let status = (*dice.pick(&["open", "closed", "elsewhere", "deferred"])).to_string();
            let op = *dice.pick(&[Op::Assert, Op::Retract]);
            let facts = vec![(term::status(), Value::Str(status))];
            board.raw(GRAPH, &id, facts, op);
        }
        15 => {
            let label = (*dice.pick(&[RESERVED, "stiwi-directive"])).to_string();
            let op = *dice.pick(&[Op::Assert, Op::Retract]);
            board.raw(GRAPH, &id, vec![(term::label(), Value::Str(label))], op);
        }
        _ => {
            // An item of the same id in the ephemeral graph stands before it.
            let class = board.writer.store().intern(&term::work_item()).unwrap();
            let facts = vec![
                (vocab::RDF_TYPE.to_string(), Value::Ref(class)),
                (term::identifier(), Value::Str(id.clone())),
                (term::name(), Value::Str(format!("overlay {n}"))),
                (term::issue_type(), Value::Str("task".into())),
                (term::status(), Value::Str("open".into())),
            ];
            let op = *dice.pick(&[Op::Assert, Op::Retract]);
            board.raw(&vocab::ephemeral_graph(GRAPH), &id, facts, op);
        }
    }
}

fn questions() -> Vec<ReadyReq> {
    let filter = |filter: Filter| ReadyReq {
        filter,
        ..Default::default()
    };
    vec![
        ReadyReq::default(),
        ReadyReq {
            include_deferred: true,
            sort: Some("hybrid".into()),
            ..Default::default()
        },
        ReadyReq {
            sort: Some("oldest".into()),
            limit: Some(3),
            ..Default::default()
        },
        filter(Filter {
            labels: vec!["left".into()],
            ..Default::default()
        }),
        filter(Filter {
            assignee: Some("someone".into()),
            ..Default::default()
        }),
    ]
}

/// Boards `from..to`, each with reads between random commits.
fn compare(from: u64, to: u64) {
    let mut carried = 0;
    let mut rows = 0;
    for number in from..to {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15 ^ (number + 1));
        let mut board = Board::new();
        let mut ids: Vec<String> = (0..6)
            .map(|n| board.create(task(&format!("first {n}"))))
            .collect();
        let reader = board.reader();
        let plain = board.uncached();
        for step in 0..14 {
            for _ in 0..dice.roll(4) {
                change(&mut board, &mut dice, &mut ids);
            }
            // Time also passes without a commit, in both directions.
            let now = *dice.pick(&[60, 1799, 1801, 3600]);
            SCANS.with(|n| n.set(0));
            reader.sync_read_memo().unwrap();
            for (q, req) in questions().iter().enumerate() {
                let got = answer(&reader, now, req).map_err(|e| e.message);
                let want = answer(&plain, now, req).map_err(|e| e.message);
                assert_eq!(got, want, "board {number}, step {step}, question {q}");
                rows += want.map_or(0, |w| w.matches("\"id\"").count());
                if q == 0 && step > 0 && SCANS.with(Cell::get) == 0 {
                    carried += 1;
                }
            }
        }
    }
    // Not a comparison of empty pages, nor of two scans.
    let reads = (to - from) * 13;
    assert!(rows > 50, "{rows} rows");
    assert!(carried * 10 > reads * 7, "{carried} of {reads} carried");
}

macro_rules! boards {
    ($($name:ident: $from:literal..$to:literal;)*) => {$(
        #[test]
        fn $name() {
            compare($from, $to);
        }
    )*};
}
// Apart, so that they run beside each other.
boards! {
    a_ready_after_commits_equals_an_uncached_one_on_boards_0_to_4: 0..4;
    a_ready_after_commits_equals_an_uncached_one_on_boards_4_to_8: 4..8;
    a_ready_after_commits_equals_an_uncached_one_on_boards_8_to_12: 8..12;
    a_ready_after_commits_equals_an_uncached_one_on_boards_12_to_16: 12..16;
}

#[test]
fn a_commit_costs_the_next_ready_only_what_it_touched() {
    let mut board = Board::new();
    let ids: Vec<String> = (0..30)
        .map(|n| board.create(task(&format!("item {n}"))))
        .collect();
    let reader = board.reader();
    let (scans, facts, _) = cost(&reader);
    assert!(scans > 0 && facts >= 30, "{scans} scans, {facts} facts");
    assert_eq!(cost(&reader).1, 0, "same transaction");

    board.title(&ids[4], "renamed");
    let (scans, facts, titles) = cost(&reader);
    assert_eq!((scans, facts), (0, 1));
    assert!(titles.contains(&"renamed".to_string()));
    assert!(!titles.contains(&"item 4".to_string()));
}

#[test]
fn a_blocker_that_closes_or_opens_changes_items_the_commit_did_not_touch() {
    let mut board = Board::new();
    let gate = board.create(task("gate"));
    let waits = board.create(task("waits"));
    let now = board.tick();
    engine::dep_add(&mut board.writer, &now, &waits, &gate, "blocks").unwrap();
    let reader = board.reader();
    assert_eq!(cost(&reader).2, ["gate"]);

    let now = board.tick();
    let one = std::slice::from_ref(&gate);
    engine::close(&mut board.writer, &now, one, Some("done"), false).unwrap();
    let (scans, _, titles) = cost(&reader);
    assert_eq!((scans, titles), (0, vec!["waits".to_string()]));

    let now = board.tick();
    engine::reopen(&mut board.writer, &now, one, None).unwrap();
    let (scans, _, titles) = cost(&reader);
    assert_eq!((scans, titles), (0, vec!["gate".to_string()]));
}

/// Past the limit the reader scans again, and the answer is as good.
#[test]
fn too_many_commits_between_two_reads_start_a_new_scan() {
    let mut board = Board::new();
    let id = board.create(task("one"));
    board.create(task("two"));
    let reader = board.reader();
    cost(&reader);
    let rename = |board: &mut Board, n: usize| {
        let (old, new) = (format!("t{}", n.wrapping_sub(1)), format!("t{n}"));
        for (title, op) in [(old, Op::Retract), (new, Op::Assert)] {
            board.raw(GRAPH, &id, vec![(term::name(), Value::Str(title))], op);
        }
    };
    board.raw(
        GRAPH,
        &id,
        vec![(term::name(), Value::Str("one".into()))],
        Op::Retract,
    );
    // 1 + 2 * 127 = 255 commits are taken along, 2 * 129 = 258 are not.
    for n in 0..127 {
        rename(&mut board, n);
    }
    let (scans, _, titles) = cost(&reader);
    assert_eq!(scans, 0);
    assert!(titles.contains(&"t126".to_string()), "{titles:?}");
    for n in 127..256 {
        rename(&mut board, n);
    }
    let (scans, _, titles) = cost(&reader);
    assert!(scans > 0, "258 commits are read anew");
    assert!(titles.contains(&"t255".to_string()), "{titles:?}");
    assert_eq!(titles.len(), 2);
}

#[test]
fn one_very_large_commit_starts_a_new_scan() {
    let mut board = Board::new();
    let id = board.create(CreateReq {
        labels: vec!["first".into()],
        ..task("one")
    });
    let reader = board.reader();
    cost(&reader);
    let labels = |range: std::ops::Range<u32>| -> Vec<(String, Value)> {
        range
            .map(|n| (term::label(), Value::Str(format!("l{n}"))))
            .collect()
    };
    board.raw(GRAPH, &id, labels(0..4_096), Op::Assert);
    assert_eq!(cost(&reader).0, 0);
    board.raw(GRAPH, &id, labels(5_000..9_097), Op::Assert);
    assert!(cost(&reader).0 > 0);
    let page = engine::ready(&reader, &ctx(3600), &ReadyReq::default(), None).unwrap();
    assert_eq!(page.issues[0].labels.len(), 8_194);
}

/// The first ephemeral item creates its graph after the scan; the first label
/// interns a term that the scan did not know.
#[test]
fn a_graph_and_a_term_that_are_newer_than_the_scan_are_seen() {
    let mut board = Board::new();
    let id = board.create(task("one"));
    let reader = board.reader();
    let plain = board.uncached();
    cost(&reader);
    let check = |step: &str| {
        reader.sync_read_memo().unwrap();
        for req in questions() {
            assert_eq!(
                answer(&reader, 3600, &req).unwrap(),
                answer(&plain, 3600, &req).unwrap(),
                "{step}"
            );
        }
    };
    for kind in ["task", "ops"] {
        let side = board.create(CreateReq {
            ephemeral: true,
            issue_type: Some(kind.into()),
            ..task("side")
        });
        let now = board.tick();
        let until = Some("2020-01-01T00:00:00Z");
        engine::defer(&mut board.writer, &now, &[side], until).unwrap();
    }
    check("new graph");
    let reserved = Value::Str(RESERVED.into());
    board.raw(GRAPH, &id, vec![(term::label(), reserved)], Op::Assert);
    check("new term");
    assert!(cost(&reader).2.is_empty(), "a reserved item is never ready");
}

/// Answers that come from a query, not from an index: a filtered selection of
/// deferred items, and which items stand under a labelled parent.
#[test]
fn a_commit_is_seen_by_the_selections_that_are_queries() {
    let mut board = Board::new();
    let parent = board.create(task("parent"));
    let child = |board: &mut Board, title: &str, parent: Option<&String>| {
        board.create(CreateReq {
            parent: parent.cloned(),
            assignee: Some("someone".into()),
            priority: Some("2".into()),
            ..task(title)
        })
    };
    child(&mut board, "plain", None);
    let under = child(&mut board, "under", Some(&parent));
    let now = board.tick();
    let one = [parent.clone()];
    engine::close(&mut board.writer, &now, &one, Some("done"), true).unwrap();
    let reader = board.reader();
    let titles = |now| -> Vec<String> {
        reader.sync_read_memo().unwrap();
        let req = questions().pop().unwrap();
        let page = engine::ready(&reader, &ctx(now), &req, None).unwrap();
        page.issues.into_iter().map(|s| s.title).collect()
    };
    assert_eq!(titles(3600), ["plain", "under"]);

    let directive = vec![(term::label(), Value::Str("stiwi-directive".into()))];
    board.raw(GRAPH, &parent, directive.clone(), Op::Assert);
    assert_eq!(titles(3600), ["under", "plain"]);
    board.raw(GRAPH, &parent, directive, Op::Retract);
    assert_eq!(titles(3600), ["plain", "under"]);

    let now = board.tick();
    let until = Some("2026-09-30T00:30:00Z");
    engine::defer(&mut board.writer, &now, &[under], until).unwrap();
    assert_eq!(titles(1799), ["plain"]);
    assert_eq!(titles(1801), ["plain", "under"]);
}

/// A read that ends early leaves nothing half done for the next one.
#[test]
fn a_read_that_was_given_up_does_not_change_the_next_answer() {
    let mut board = Board::new();
    let ids: Vec<String> = (0..5)
        .map(|n| board.create(task(&format!("item {n}"))))
        .collect();
    let reader = board.reader();
    let plain = board.uncached();
    cost(&reader);
    for round in 0..4 {
        board.title(&ids[round], &format!("round {round}"));
        // Given up after the memo moved, after the ids, and during the sort.
        reader.sync_read_memo().unwrap();
        match round {
            0 => {}
            1 => drop(reader.ready_ids(None).unwrap()),
            _ => {
                let bad = ReadyReq {
                    filter: Filter {
                        parent: Some("sd-nowhere".into()),
                        ..Default::default()
                    },
                    recursive: true,
                    ..Default::default()
                };
                assert!(engine::ready(&reader, &ctx(3600), &bad, None).is_err());
            }
        }
        board.title(&ids[4], &format!("after {round}"));
        reader.sync_read_memo().unwrap();
        for req in questions() {
            assert_eq!(
                answer(&reader, 3600, &req).unwrap(),
                answer(&plain, 3600, &req).unwrap(),
                "round {round}"
            );
        }
    }
}
