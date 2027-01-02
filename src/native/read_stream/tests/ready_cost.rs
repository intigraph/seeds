//! Where the time of one `ready` goes, on made-up boards, and what a commit
//! costs the next one. The measurement is ignored: it checks nothing but equal
//! answers. Run it optimised:
//! `cargo test --release --lib ready_cost -- --ignored --nocapture`.
use super::*;
use crate::model::{Comment, Fact, Obj, Seed};
use quipu::{Datum, Op, Value as QValue};

/// The shape of a made-up board.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shape {
    pub closed: usize,
    pub open: usize,
    /// In progress and in review: read by no `ready`, scanned by every one.
    pub held: usize,
    pub deferred: usize,
    pub blocked: usize,
    /// `blocks` edges, spread over the open items.
    pub edges: usize,
}

pub(super) fn seed(n: usize, status: &str) -> Seed {
    Seed {
        id: format!("sd-load-{n:05}"),
        title: format!("Made-up item {n}"),
        description: Some("A made-up description line. ".repeat(50)),
        notes: Some("A made-up note. ".repeat(40)),
        acceptance_criteria: Some("Made-up criterion. ".repeat(20)),
        status: status.into(),
        priority: (n % 5) as u8,
        issue_type: if n.is_multiple_of(23) { "ops" } else { "task" }.into(),
        assignee: n.is_multiple_of(3).then(|| format!("worker-{}", n % 17)),
        labels: [
            format!("group-{}", n % 8),
            format!("repo:made/up-{}", n % 30),
        ]
        .into(),
        created_at: format!("2026-09-{:02}T00:00:{:02}Z", 1 + n % 28, n % 60),
        created_by: Some("maker".into()),
        updated_at: "2026-10-01T00:00:00Z".into(),
        closed_at: (status == "closed").then(|| "2026-10-01T00:00:00Z".into()),
        close_reason: (status == "closed").then(|| "done".into()),
        defer_until: (status == "deferred").then(|| "2027-10-01".into()),
        parent: (n % 4 == 1).then(|| format!("sd-load-{:05}", n / 50)),
        revision: 1,
        ..Seed::default()
    }
}

fn datums(store: &quipu::Store, iri: &str, facts: &[Fact]) -> Vec<Datum> {
    let entity = store.intern(iri).unwrap();
    facts
        .iter()
        .map(|(p, o)| Datum {
            entity,
            attribute: store.intern(p).unwrap(),
            value: match o {
                Obj::Iri(i) => QValue::Ref(store.intern(i).unwrap()),
                Obj::Str(s) => QValue::Str(s.clone()),
                Obj::Int(n) => QValue::Int(*n),
                Obj::Lang { lexical, lang } => QValue::Lang {
                    lexical: lexical.clone(),
                    lang: lang.clone(),
                },
                Obj::Typed { lexical, datatype } => QValue::Typed {
                    lexical: lexical.clone(),
                    datatype: datatype.clone(),
                },
            },
            valid_from: context().now,
            valid_to: None,
            op: Op::Assert,
        })
        .collect()
}

/// Apply everything the source has, and prove it, at a time `now` that only
/// moves forward.
pub(super) fn follow(f: &mut Fixture, now: &mut u64) {
    *now += super::CHALLENGE_INTERVAL_MS;
    f.challenge_calls += 1;
    let nonce = u128::from(f.challenge_calls).to_be_bytes();
    f.board.challenge(nonce, *now - 1).unwrap();
    let (frames, answered) = f.session.poll(f.source.store(), 1000, Some(nonce)).unwrap();
    assert!(answered);
    for frame in frames {
        f.board.apply_frame(frame.event, &frame.data, *now).unwrap();
    }
}

/// Fill the source with `shape` and follow it through the signed stream.
/// Returns the ids of the open items.
pub(super) fn fill(f: &mut Fixture, now: &mut u64, shape: Shape) -> Vec<String> {
    let graph = f.source.store().lookup(GRAPH).unwrap().unwrap();
    let mut open = Vec::new();
    let mut batch = Vec::new();
    let statuses = [
        ("closed", shape.closed),
        ("open", shape.open),
        ("in_progress", shape.held),
        ("deferred", shape.deferred),
        ("blocked", shape.blocked),
    ];
    let mut n = 0;
    let first_open = shape.closed;
    for (status, count) in statuses {
        for k in 0..count {
            let mut s = seed(n, status);
            if status == "open" {
                // Half the edges point at closed items, half at open ones.
                for e in (k..shape.edges).step_by(shape.open.max(1)) {
                    // A target is always written before the item it blocks.
                    let to = if k == 0 || e % 2 == 0 && shape.closed > 0 {
                        e % shape.closed
                    } else {
                        first_open + k - 1 - (e / shape.open) % k
                    };
                    s.blocked_on.insert(format!("sd-load-{to:05}"));
                }
                open.push(s.id.clone());
            }
            batch.extend(datums(
                f.source.store(),
                &vocab::item_iri(&s.id),
                &s.facts(),
            ));
            for index in 1..=2 {
                let c = Comment {
                    seed: s.id.clone(),
                    index,
                    author: "maker".into(),
                    text: "Made-up comment text. ".repeat(20),
                    created_at: context().now,
                    extra: Default::default(),
                };
                batch.extend(datums(
                    f.source.store(),
                    &vocab::comment_iri(&c.seed, index),
                    &c.facts(),
                ));
            }
            n += 1;
            if batch.len() >= 5000 {
                let full = std::mem::take(&mut batch);
                f.source
                    .store_mut()
                    .transact_to_graph(&full, &context().now, None, None, graph)
                    .unwrap();
                follow(f, now);
            }
        }
    }
    if !batch.is_empty() {
        f.source
            .store_mut()
            .transact_to_graph(&batch, &context().now, None, None, graph)
            .unwrap();
    }
    follow(f, now);
    open
}

/// One ordinary commit on the board: a new title for one item.
pub(super) fn touch(f: &mut Fixture, id: &str, title: &str) {
    engine::update(
        &mut f.source,
        &context(),
        &[id.to_owned()],
        &UpdateReq {
            title: Some(title.into()),
            ..Default::default()
        },
    )
    .unwrap();
}

/// This thread's time on a CPU and its wait for one, in ms (Linux).
fn scheduled() -> (f64, f64) {
    let text = fs::read_to_string("/proc/thread-self/schedstat").unwrap_or_default();
    let mut ns = text
        .split_whitespace()
        .filter_map(|v| v.parse::<f64>().ok());
    (
        ns.next().unwrap_or(0.0) / 1e6,
        ns.next().unwrap_or(0.0) / 1e6,
    )
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// One read as the serving loop does it, with the encoded reply's size.
fn once(f: &mut Fixture, args: &[&str], now: u64) -> (serde_json::Map<String, Value>, String) {
    let mut request = f.request(args);
    request.json = args.contains(&"--json");
    f.board.debug_phases(true);
    let capture = debug_phases::Capture::new();
    let (cpu, queue) = scheduled();
    let started = Instant::now();
    let reply = render(&mut f.board, &f.config, &f.cfg, request, now).unwrap();
    let wall = started.elapsed();
    let (cpu_after, queue_after) = scheduled();
    let phases = capture.finish(Duration::ZERO, Duration::ZERO, wall, Duration::ZERO);
    f.board.debug_phases(false);
    assert_eq!(reply.result.code, 0);
    let sending = Instant::now();
    let bytes = encode(&Ok::<_, String>(&reply)).unwrap().len();
    let mut row = serde_json::to_value(phases)
        .unwrap()
        .as_object()
        .unwrap()
        .clone();
    row.insert("wall_ms".into(), json!(wall.as_secs_f64() * 1e3));
    row.insert("cpu_ms".into(), json!(cpu_after - cpu));
    row.insert("cpu_wait_ms".into(), json!(queue_after - queue));
    row.insert(
        "encode_ms".into(),
        json!(sending.elapsed().as_secs_f64() * 1e3),
    );
    row.insert("reply_kib".into(), json!(bytes / 1024));
    (row, reply.result.stdout)
}

fn report(name: &str, rows: &[serde_json::Map<String, Value>]) {
    let mut line = format!("{name}:");
    for key in [
        "wall_ms",
        "cpu_ms",
        "cpu_wait_ms",
        "selection_ms",
        "hydration_ms",
        "snapshot_build_ms",
        "render_ms",
        "proof_check_ms",
        "encode_ms",
        "reply_kib",
    ] {
        let values = rows.iter().map(|r| r[key].as_f64().unwrap()).collect();
        line.push_str(&format!(" {key}={:.1}", median(values)));
    }
    eprintln!("{line}");
}

#[test]
#[ignore = "a measurement on boards up to the live size; run optimised"]
fn ready_cost() {
    let number = |name: &str, or: usize| {
        std::env::var(name)
            .ok()
            .map_or(or, |v| v.parse::<usize>().unwrap())
    };
    let rounds = number("READY_ROUNDS", 9);
    let full = Shape {
        closed: number("READY_CLOSED", 20_450),
        open: number("READY_OPEN", 1_230),
        held: number("READY_HELD", 470),
        deferred: number("READY_DEFERRED", 81),
        blocked: number("READY_BLOCKED", 24),
        edges: number("READY_EDGES", 900),
    };
    let by = number("READY_DIVIDE", 1);
    let shape = Shape {
        closed: full.closed / by,
        open: full.open / by,
        held: full.held / by,
        deferred: full.deferred / by,
        blocked: full.blocked / by,
        edges: full.edges / by,
    };
    let mut f = Fixture::new();
    let mut now = 4;
    let open = fill(&mut f, &mut now, shape);
    let commits = number("READY_COMMITS", 0);
    for n in 0..commits {
        touch(&mut f, &open[n % open.len()], &format!("earlier {n}"));
        if n % 50 == 49 {
            follow(&mut f, &mut now);
        }
    }
    follow(&mut f, &mut now);
    eprintln!("{shape:?} commits={commits}");
    let cases = [
        &["sd", "--json", "ready"][..],
        &["sd", "ready"][..],
        &["sd", "--json", "ready", "--assignee", "worker-3"][..],
        &["sd", "--json", "ready", "--label", "group-3"][..],
        &["sd", "--json", "list"][..],
    ];
    for args in &cases[..number("READY_CASES", cases.len())] {
        let (mut scan, mut carried, mut warm) = (Vec::new(), Vec::new(), Vec::new());
        let mut apply = Vec::new();
        once(&mut f, args, now);
        for n in 0..rounds {
            touch(&mut f, &open[n % open.len()], &format!("{args:?} {n}"));
            let started = Instant::now();
            follow(&mut f, &mut now);
            apply.push(started.elapsed().as_secs_f64() * 1e3);
            let first = once(&mut f, args, now);
            let second = once(&mut f, args, now);
            // Nothing held, as every read after a commit was before.
            f.board.drop_read_memo();
            let third = once(&mut f, args, now);
            assert_eq!(first.1, second.1);
            assert_eq!(first.1, third.1);
            carried.push(first.0);
            warm.push(second.0);
            scan.push(third.0);
        }
        let name = args[1..].join(" ");
        report(&format!("{name} | nothing held  "), &scan);
        report(&format!("{name} | after a commit"), &carried);
        report(&format!("{name} | same commit   "), &warm);
        eprintln!("{name} | apply+prove ms={:.1}", median(apply));
    }
    eprintln!(
        "{}",
        memory_line(&fs::read_to_string("/proc/self/status").unwrap())
    );
}

#[test]
fn a_ready_after_signed_commits_reads_what_they_touched_and_never_an_old_state() {
    use crate::quipu_backend::ReadPhase;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static READS: AtomicUsize = AtomicUsize::new(0);
    static SCANS: AtomicUsize = AtomicUsize::new(0);
    let mut f = Fixture::new();
    let mut now = 4;
    let shape = Shape {
        closed: 20,
        open: 12,
        held: 3,
        deferred: 2,
        blocked: 1,
        edges: 9,
    };
    let open = fill(&mut f, &mut now, shape);
    f.board
        .read(now, MAX_FRESH_MS, |backend, _| {
            backend.set_read_observer(Some(|phase, begin| {
                if begin && matches!(phase, ReadPhase::FactsRead) {
                    READS.fetch_add(1, Ordering::Relaxed);
                }
                if begin && matches!(phase, ReadPhase::SelectionQuery) {
                    SCANS.fetch_add(1, Ordering::Relaxed);
                }
            }));
            Ok(())
        })
        .unwrap();
    let args = ["sd", "--json", "ready"];
    let ready = |f: &mut Fixture, now| {
        let request = f.request(&args);
        render(&mut f.board, &f.config, &f.cfg, request, now).map(|r| r.result.stdout)
    };
    let check = |f: &mut Fixture, now| {
        let got = ready(f, now).unwrap();
        let cli = Cli::try_parse_from(args).unwrap();
        let want = super::super::super::dispatch(&cli, &f.cfg, &context(), &mut f.source).unwrap();
        assert_eq!(unmark_partial(&cli, &got), want.stdout);
        got
    };
    check(&mut f, now);
    assert!(READS.swap(0, Ordering::Relaxed) >= shape.open);
    assert!(SCANS.swap(0, Ordering::Relaxed) > 0);

    // The caller's own write, proven before its read.
    touch(&mut f, &open[0], "my own write");
    follow(&mut f, &mut now);
    assert!(check(&mut f, now).contains("my own write"));
    assert!(
        READS.swap(0, Ordering::Relaxed) <= 2,
        "one item in two graphs"
    );
    assert_eq!(SCANS.load(Ordering::Relaxed), 0, "no scan after a commit");

    // A read given up half way, and one whose proof ran out: no answer at all,
    // and nothing left behind for the next read.
    touch(&mut f, &open[9], "second write");
    follow(&mut f, &mut now);
    let given_up = f.board.read(now, MAX_FRESH_MS, |backend, _| {
        backend.ready_ids(None)?;
        Err::<(), _>(unknown("given up"))
    });
    assert!(given_up.is_err());
    touch(&mut f, &open[10], "third write");
    let late = now + MAX_FRESH_MS + 1;
    let refused = ready(&mut f, late).unwrap_err();
    assert_eq!(refused.kind, crate::error::ErrorKind::Refused);
    assert_eq!(refused.kind.exit_code(), 5);
    now = late;
    follow(&mut f, &mut now);
    let page = check(&mut f, now);
    assert!(page.contains("second write") && page.contains("third write"));
    assert_eq!(SCANS.load(Ordering::Relaxed), 0);
}
