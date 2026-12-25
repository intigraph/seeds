//! Creates against a stand-in server whose `/resolve` no longer covers a graph
//! that moved to its own store: it names the graph, or refuses.
use super::*;
use crate::native::cli::Cli;
use clap::Parser as _;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

const BOARD: &str = "urn:test:board";
const UNCHECKED: &str = "duplicate check UNKNOWN (resolver not queried: this board moved";

/// What the server answers to `/resolve`.
type Answer = (u16, Json);

fn empty() -> Json {
    json!({"has_matches":false,"candidates":[],"count":0,"vector_scope":{"kind":"whole_store"}})
}

/// An answer that leaves `graph` out and says so.
fn without(graph: &str) -> Answer {
    let mut body = empty();
    body["complete"] = json!(false);
    body["search_scope"] = json!({"complete":false,"moved_graphs":["urn:test:other", graph]});
    (200, body)
}

/// The typed refusal. `padding` makes the message longer than sd repeats.
fn refusal(graph: &str, padding: usize) -> Answer {
    let reason = "require_complete cannot be met";
    let error = format!("{reason}: graph {graph} {}", "x".repeat(padding));
    let body = json!({"error":error,"code":"graph_moved","graph":graph,"reason":reason});
    (400, body)
}

/// Both forms in which the server says it did not cover the board. A refusal
/// searched nothing, whichever moved graph it names.
fn uncovered() -> Vec<Answer> {
    vec![
        without(BOARD),
        refusal(BOARD, 0),
        refusal(BOARD, 600),
        refusal("urn:test:other", 0),
    ]
}

fn reply(path: &str, body: &str, resolve: &Answer) -> Answer {
    let reply = match path {
        "/health" => json!({"ok":true}),
        "/resolve" => return resolve.clone(),
        "/hybrid_search" => json!({"count":0,"results":[]}),
        "/stats" => json!({"store_id":"urn:test:store"}),
        "/graphs" => json!({"graphs":[]}),
        "/graph/create" => json!({"ok":true}),
        "/query" if body.contains("?probe") => {
            json!({"results":{"bindings":[{"probe":{"type":"literal","value":"complete"}}]}})
        }
        "/query" if body.contains("ASK {") => json!({"boolean":false}),
        "/query" if body.contains("COUNT(") => {
            json!({"results":{"bindings":[{"n":{"type":"literal","datatype":"http://www.w3.org/2001/XMLSchema#integer","value":"0"}}]}})
        }
        "/query" => json!({"results":{"bindings":[]}}),
        "/update" => json!({"asserted":1,"retracted":0,"tx":7}),
        _ => panic!("unexpected {path}"),
    };
    (200, reply)
}

/// Serve an empty board until `done`; returns how many writes arrived.
fn serve(listener: &std::net::TcpListener, done: &AtomicBool, resolve: &Answer) -> usize {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut writes = 0;
    while let Some((stream, _)) =
        crate::native::test_tcp::accept_until(listener, deadline, || done.load(Ordering::Acquire))
            .unwrap()
    {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = n.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let path = first.split_whitespace().nth(1).unwrap();
        writes += usize::from(path == "/update");
        let (code, body) = reply(path, &String::from_utf8(body).unwrap(), resolve);
        let body = body.to_string();
        write!(
            reader.get_mut(),
            "HTTP/1.1 {code} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }
    writes
}

/// Run one command; returns its result and the number of writes sent.
fn sd(args: &[&str], resolve: &Answer) -> (Result<crate::native::Outcome>, usize) {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = crate::native::config::resolve(&crate::native::config::Inputs {
        cwd: tmp.path().into(),
        ..Default::default()
    })
    .unwrap();
    let ctx = Ctx {
        now: "2026-12-25T00:00:00Z".into(),
        actor: "tester".into(),
        prefix: "test".into(),
        claims: Default::default(),
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let server = scope.spawn(|| serve(&listener, &done, resolve));
        let cli = Cli::try_parse_from(args).unwrap();
        let outcome = RemoteBackend::connect(&base, BOARD, None, None, &[])
            .and_then(|mut remote| crate::native::run_connected(&cli, &cfg, &ctx, &mut remote));
        done.store(true, Ordering::Release);
        (outcome, server.join().unwrap())
    })
}

fn create(resolve: &Answer) -> (Result<crate::native::Outcome>, usize) {
    sd(&["sd", "create", "Requests hang under load"], resolve)
}
fn strict(resolve: &Answer) -> (Result<crate::native::Outcome>, usize) {
    sd(
        &["sd", "create", "Requests hang under load", "--strict"],
        resolve,
    )
}
fn quick(resolve: &Answer) -> (Result<crate::native::Outcome>, usize) {
    sd(&["sd", "q", "Requests hang under load"], resolve)
}
fn bulk(resolve: &Answer) -> (Result<crate::native::Outcome>, usize) {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("bulk.md");
    std::fs::write(
        &file,
        "## Rotate the backup keys\n\n## Tune the cache size\n",
    )
    .unwrap();
    sd(&["sd", "create", "--file", file.to_str().unwrap()], resolve)
}

fn warns_once_and_creates(run: fn(&Answer) -> (Result<crate::native::Outcome>, usize)) {
    for answer in uncovered() {
        let (outcome, writes) = run(&answer);
        let outcome = outcome.unwrap_or_else(|e| panic!("{answer:?}: {}", e.message));
        assert_eq!(outcome.code, 0, "{answer:?}");
        assert_eq!(
            outcome.stderr.matches(UNCHECKED).count(),
            1,
            "{answer:?}: {}",
            outcome.stderr
        );
        assert_eq!(writes, 1, "{answer:?}");
    }
}

#[test]
fn create_warns_that_the_moved_board_was_not_checked() {
    warns_once_and_creates(create);
}

#[test]
fn quick_create_warns_that_the_moved_board_was_not_checked() {
    warns_once_and_creates(quick);
}

#[test]
fn bulk_create_warns_that_the_moved_board_was_not_checked() {
    warns_once_and_creates(bulk);
}

#[test]
fn strict_create_refuses_when_the_moved_board_was_not_checked() {
    for answer in uncovered() {
        let (outcome, writes) = strict(&answer);
        let error = outcome.err().unwrap_or_else(|| panic!("{answer:?}"));
        assert_eq!(error.exit_code(), 5, "{answer:?}");
        assert!(error.message.contains(UNCHECKED), "{}", error.message);
        assert_eq!(writes, 0, "{answer:?}");
    }
}

#[test]
fn a_server_without_moved_graphs_or_with_only_others_moved_was_asked() {
    for answer in [(200, empty()), without("urn:test:board-two")] {
        for run in [create, strict, quick, bulk] {
            let (outcome, writes) = run(&answer);
            let outcome = outcome.unwrap_or_else(|e| panic!("{answer:?}: {}", e.message));
            assert!(
                !outcome.stderr.contains("duplicate check"),
                "{}",
                outcome.stderr
            );
            assert_eq!(writes, 1, "{answer:?}");
        }
    }
}

#[test]
fn any_other_server_error_still_refuses_quick_and_bulk_creates() {
    for answer in [
        (400, json!({"error":"graph_moved is not a code here"})),
        (400, json!({"error":"bad input","code":"invalid_value"})),
        (500, json!({"error":"broken","code":"graph_moved"})),
    ] {
        for run in [quick, bulk] {
            let (outcome, writes) = run(&answer);
            let error = outcome.err().unwrap_or_else(|| panic!("{answer:?}"));
            assert!(
                error.message.contains(&format!("(HTTP {})", answer.0)),
                "{}",
                error.message
            );
            assert_eq!(writes, 0, "{answer:?}");
        }
        // Hint mode reports the failure itself, not an unasked resolver.
        let stderr = create(&answer).0.unwrap().stderr;
        assert!(stderr.contains("duplicate check UNKNOWN (quipu /resolve failed"));
        assert!(!stderr.contains("resolver not queried"), "{stderr}");
    }
}
