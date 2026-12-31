//! `sd doctor` on a remote ledger never reads the board unless it is asked to
//! with `--full`, and says which checks it therefore did not run.
use super::*;
use crate::backend::SeedWrite;
use crate::native::{cli::DoctorArgs, config, doctor};
use std::sync::{Arc, Mutex};

const GRAPH: &str = "urn:fixture:doctor-board";
const WHOLE_LEDGER: [&str; 3] = ["ledger.valid", "deps.targets_exist", "deps.no_cycles"];

const PLAIN: DoctorArgs = DoctorArgs {
    quick: false,
    full: false,
    robot_triage: false,
};
const QUICK: DoctorArgs = DoctorArgs {
    quick: true,
    ..PLAIN
};
const FULL: DoctorArgs = DoctorArgs {
    full: true,
    ..PLAIN
};

fn connect(base: &str) -> RemoteBackend {
    RemoteBackend::connect(base, GRAPH, None, None, &[]).unwrap()
}

/// The exit code and the checks, by name, of one doctor run.
fn run(remote: &mut RemoteBackend, args: &DoctorArgs) -> (i32, BTreeMap<String, (String, String)>) {
    let cfg = config::resolve(&config::Inputs {
        cwd: std::env::temp_dir(),
        flag_url: Some(remote.base.clone()),
        flag_graph: Some(remote.graph.clone()),
        ..config::Inputs::default()
    })
    .unwrap();
    let out = doctor(true, &cfg, remote, args).unwrap();
    let v: Json = serde_json::from_str(&out.stdout).unwrap();
    let text = |c: &Json, k: &str| c[k].as_str().unwrap().to_owned();
    let checks = v["checks"].as_array().unwrap();
    let by_name: BTreeMap<_, _> = checks
        .iter()
        .map(|c| (text(c, "name"), (text(c, "status"), text(c, "message"))))
        .collect();
    assert_eq!(by_name.len(), checks.len(), "each check once: {v}");
    (out.code, by_name)
}

/// What a synthetic server holds. A query that is not a one-pattern ASK or
/// the vocabulary probe reads the board, and times out like a large one.
#[derive(Clone, Copy)]
struct Board {
    seeds: bool,
    ephemeral_seeds: bool,
    facts: bool,
    legacy: bool,
    /// The status and graphs `GET /graphs` answers.
    graphs: (&'static str, &'static [&'static str]),
    /// Every query containing this gets this status instead.
    refuse: Option<(&'static str, &'static str)>,
}

const HEALTHY: Board = Board {
    seeds: true,
    ephemeral_seeds: false,
    facts: true,
    legacy: false,
    graphs: ("200 OK", &[GRAPH]),
    refuse: None,
};
const NOTHING: Board = Board {
    seeds: false,
    facts: false,
    ..HEALTHY
};

/// Serve `board`; the requests seen are `GET <path>` or the query text.
fn serve(board: Board) -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream);
            let mut first = String::new();
            if reader.read_line(&mut first).unwrap_or(0) == 0 {
                continue;
            }
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
            let (status, reply) = if first.starts_with("GET /health ") {
                ("200 OK", r#"{"status":"ok"}"#.to_owned())
            } else if first.starts_with("GET /graphs ") {
                log.lock().unwrap().push("GET /graphs".into());
                let rows: Vec<Json> = board.graphs.1.iter().map(|g| json!({"iri": g})).collect();
                (board.graphs.0, json!({"graphs": rows}).to_string())
            } else if first.starts_with("POST /query ") {
                let query = serde_json::from_slice::<Json>(&body).unwrap()["query"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                log.lock().unwrap().push(query.clone());
                answer(board, &query)
            } else {
                log.lock().unwrap().push(first.trim_end().to_owned());
                ("404 Not Found", "{}".into())
            };
            let _ = write!(
                reader.into_inner(),
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    (base, seen)
}

fn answer(board: Board, query: &str) -> (&'static str, String) {
    if let Some((_, status)) = board.refuse.filter(|(text, _)| query.contains(text)) {
        return (status, "refused by the fixture".into());
    }
    if query.contains("?probe") {
        let mut tags = vec!["complete"];
        tags.extend(board.legacy.then_some("main_legacy"));
        let rows: Vec<Json> = tags
            .iter()
            .map(|t| json!({"probe": {"type": "literal", "value": t}}))
            .collect();
        return ("200 OK", json!({"results": {"bindings": rows}}).to_string());
    }
    let in_main = query.contains(&format!("<{GRAPH}>"));
    let yes = if query == ask(&format!("?s a <{}>", term::work_item()), in_main) {
        if in_main {
            board.seeds
        } else {
            board.ephemeral_seeds
        }
    } else if query == ask("?s ?p ?o", true) {
        board.facts
    } else {
        return ("408 Request Timeout", "query timeout".into());
    };
    ("200 OK", json!({"head": {}, "boolean": yes}).to_string())
}

/// The only ASK shape quipu stops at the first match: one triple pattern.
fn ask(pattern: &str, in_main: bool) -> String {
    let graph = if in_main {
        GRAPH.to_owned()
    } else {
        vocab::ephemeral_graph(GRAPH)
    };
    format!("ASK {{ GRAPH <{graph}> {{ {pattern} }} }}")
}

#[test]
fn a_board_too_large_to_read_is_healthy_and_its_whole_ledger_checks_are_skipped() {
    let (base, seen) = serve(HEALTHY);
    // Control: this board cannot be read whole, which is what doctor did.
    let e = connect(&base).snapshot(None).unwrap_err();
    assert!(is_query_timeout(&e), "{e:?}");
    for args in [&PLAIN, &QUICK] {
        seen.lock().unwrap().clear();
        let (code, checks) = run(&mut connect(&base), args);
        assert_eq!(code, 0, "{checks:?}");
        assert_eq!(checks["store.opens"].0, "ok", "{checks:?}");
        assert!(checks["store.opens"].1.contains("not counted"));
        assert_eq!(checks["store.vocabulary"].0, "ok", "{checks:?}");
        for name in WHOLE_LEDGER {
            assert_eq!(checks[name].0, "skipped", "{name}: {checks:?}");
        }
        assert!(checks["deps.no_cycles"].1.contains("sd doctor --full"));
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert_eq!(
            requests[0],
            ask(&format!("?s a <{}>", term::work_item()), true)
        );
        assert!(requests[1].contains("?probe"), "{requests:?}");
    }
}

#[test]
fn full_reads_the_board_and_fails_when_it_cannot() {
    let (base, _) = serve(HEALTHY);
    let (code, checks) = run(&mut connect(&base), &FULL);
    assert_eq!(code, 1);
    // The server is up: the timeout belongs to the checks that needed it.
    assert_eq!(checks["store.opens"].0, "ok", "{checks:?}");
    for name in WHOLE_LEDGER {
        assert_eq!(checks[name].0, "error", "{name}: {checks:?}");
        assert!(checks[name].1.contains("408"), "{checks:?}");
    }
}

#[test]
fn a_graph_without_seeds_says_what_is_known_about_it() {
    let no_list = ("500 Internal Server Error", HEALTHY.graphs.1);
    for (board, status, says) in [
        (NOTHING, "ok", "the graph is empty (0 seeds)"),
        (
            Board {
                graphs: ("200 OK", &["urn:fixture:other"]),
                ..NOTHING
            },
            "warn",
            "does not list the graph",
        ),
        (
            Board {
                graphs: no_list,
                ..NOTHING
            },
            "warn",
            "UNKNOWN whether the graph exists",
        ),
        (
            Board {
                facts: true,
                ..NOTHING
            },
            "warn",
            "other facts and no seeds",
        ),
        (
            Board {
                ephemeral_seeds: true,
                ..NOTHING
            },
            "ok",
            "holds seeds",
        ),
    ] {
        let (base, _) = serve(board);
        let (code, checks) = run(&mut connect(&base), &PLAIN);
        let (got, message) = &checks["store.opens"];
        assert_eq!((got.as_str(), code), (status, 0), "{checks:?}");
        assert!(message.contains(says), "{says}: {message}");
        assert_eq!(checks["deps.no_cycles"].0, "skipped");
    }
}

#[test]
fn a_refused_or_unreadable_first_read_fails_and_nothing_more_is_asked() {
    for status in [
        "401 Unauthorized",
        "403 Forbidden",
        "408 Request Timeout",
        "500 Internal Server Error",
        // Not an ASK answer: the fixture's text is no JSON boolean.
        "200 OK",
    ] {
        let (base, seen) = serve(Board {
            refuse: Some(("ASK", status)),
            ..HEALTHY
        });
        for args in [&PLAIN, &QUICK, &FULL] {
            seen.lock().unwrap().clear();
            let (code, checks) = run(&mut connect(&base), args);
            assert_eq!(code, 1, "{status}");
            assert_eq!(checks["store.opens"].0, "error", "{status}: {checks:?}");
            assert!(
                checks["store.opens"].1.contains(&status[..3])
                    || checks["store.opens"].1.contains("could not be completed"),
                "{status}: {checks:?}"
            );
            for name in ["store.vocabulary", "deps.targets_exist", "deps.no_cycles"] {
                assert_eq!(checks[name].0, "skipped", "{status}: {checks:?}");
                assert!(checks[name].1.starts_with("UNKNOWN"), "{checks:?}");
            }
            assert_eq!(checks["ledger.valid"].0, "skipped", "{checks:?}");
            assert_eq!(seen.lock().unwrap().len(), 1, "{status}: no second read");
        }
    }
}

#[test]
fn old_vocabulary_is_an_error_whether_present_or_unreadable() {
    let unreadable = Board {
        refuse: Some(("?probe", "408 Request Timeout")),
        ..HEALTHY
    };
    let present = Board {
        legacy: true,
        ..HEALTHY
    };
    for (board, says) in [(present, "OLD vocabulary"), (unreadable, "408")] {
        let (base, _) = serve(board);
        let (code, checks) = run(&mut connect(&base), &PLAIN);
        assert_eq!(code, 1);
        assert_eq!(checks["store.opens"].0, "ok", "{checks:?}");
        assert_eq!(checks["store.vocabulary"].0, "error", "{checks:?}");
        assert!(checks["store.vocabulary"].1.contains(says), "{checks:?}");
    }
}

/// The same against a real server: the reads do not grow with the board, and
/// `--full` still finds what only the whole ledger shows.
#[test]
fn a_real_server_answers_with_as_many_reads_for_a_larger_board() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER for the doctor control");
        return;
    };
    let seed = |n: usize, blocked_on: Vec<String>| SeedWrite {
        seed: Seed {
            id: format!("test-{n}"),
            title: format!("Seed {n}"),
            status: "open".into(),
            priority: 2,
            issue_type: "task".into(),
            created_at: "2026-09-30T00:00:00Z".into(),
            updated_at: "2026-09-30T00:00:00Z".into(),
            revision: 1,
            blocked_on: blocked_on.into_iter().collect(),
            ..Seed::default()
        },
        expected_revision: None,
    };
    let mut remote = connect(&server.base);
    let (code, checks) = run(&mut remote, &PLAIN);
    assert_eq!((code, checks["store.opens"].0.as_str()), (0, "warn"));
    assert!(checks["store.opens"].1.contains("does not list"));

    let mut write = |seeds: Vec<SeedWrite>| {
        remote
            .commit(
                &WriteBatch {
                    seeds,
                    source: "test".into(),
                    ..WriteBatch::default()
                },
                &ctx83l(),
            )
            .unwrap();
    };
    let reads = |args: &DoctorArgs| {
        let before = seeds_queries(&server.base);
        let (code, checks) = run(&mut connect(&server.base), args);
        (code, checks, seeds_queries(&server.base) - before)
    };
    write(vec![seed(0, vec![])]);
    let (code, checks, small) = reads(&PLAIN);
    assert_eq!((code, checks["store.opens"].0.as_str()), (0, "ok"));
    write((1..60).map(|n| seed(n, vec![])).collect());
    let (code, _, large) = reads(&PLAIN);
    assert_eq!((code, small, large), (0, 2, 2));
    let (code, checks, _) = reads(&FULL);
    assert_eq!(code, 0, "{checks:?}");
    assert!(WHOLE_LEDGER.iter().all(|c| checks[*c].0 == "ok"));

    // A cycle no verb would write: only the whole ledger shows it.
    write(vec![
        seed(60, vec!["test-61".into()]),
        seed(61, vec!["test-60".into()]),
    ]);
    let (code, checks, _) = reads(&PLAIN);
    assert_eq!((code, checks["deps.no_cycles"].0.as_str()), (0, "skipped"));
    let (code, checks, _) = reads(&FULL);
    assert_eq!((code, checks["deps.no_cycles"].0.as_str()), (1, "error"));

    // A graph of something else is not a healthy empty board.
    let mut other = RemoteBackend::connect(&server.base, "urn:fixture:other", None, None, &[]);
    let other = other.as_mut().unwrap();
    other.create_graph("urn:fixture:other").unwrap();
    assert_eq!(run(other, &PLAIN).1["store.opens"].0, "ok");
    update(
        other,
        "INSERT DATA { GRAPH <urn:fixture:other> { <urn:x> <urn:p> \"v\" } }",
    );
    assert_eq!(run(other, &PLAIN).1["store.opens"].0, "warn");
}
