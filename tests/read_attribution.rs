//! The built CLI crosses a real loopback transport; missing declarations stay missing.
#![cfg(feature = "native")]
#![allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::unwrap_used
)]
#[path = "../src/native/test_tcp.rs"]
mod test_tcp;

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::Command;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

type Headers = BTreeMap<String, String>;

struct PrivateHome(std::path::PathBuf);
impl PrivateHome {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "seeds-read-attribution-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for PrivateHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Request {
    first: String,
    headers: Headers,
    signed: bool,
    body: Value,
}

fn capture(
    temp: &PrivateHome,
    extra: &[(&str, &str)],
    args: &[&str],
    data_reply: Option<String>,
) -> (std::process::Output, Vec<Request>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let server = std::thread::spawn(move || {
        let mut log = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            let Some((stream, _)) = test_tcp::accept_until(
                &listener,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
                || stop.load(Ordering::Relaxed),
            )
            .unwrap() else {
                break;
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut headers = BTreeMap::new();
            let mut signed = false;
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.trim_end().split_once(':') {
                    let key = key.to_ascii_lowercase();
                    if key == "content-length" {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                    signed |= key == "x-quipu-attestation" && !value.trim().is_empty();
                    // Never collect credentials or arbitrary headers.
                    if [
                        "x-quipu-client",
                        "x-quipu-agent",
                        "x-quipu-task",
                        "x-quipu-session",
                        "x-quipu-source",
                        "x-quipu-operation",
                    ]
                    .contains(&key.as_str())
                    {
                        headers.insert(key, value.trim().to_string());
                    }
                }
            }
            assert!(length <= 1024 * 1024);
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body: Value = if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&body).unwrap()
            };
            let query = body["query"].as_str().unwrap_or_default();
            let reply = if first.starts_with("GET /stats ") {
                r#"{"store_id":"urn:uuid:fixture"}"#
            } else if first.contains("/query ") {
                if query.starts_with("SELECT ?probe WHERE")
                    || (data_reply.is_none() && query.contains("SELECT ?probe WHERE"))
                {
                    r#"{"head":{"vars":["probe"]},"results":{"bindings":[{"probe":{"type":"literal","value":"complete"}}]},"truncated":false}"#
                } else if query.contains(&seeds::vocab::archive_graph(
                    "https://example.test/project/control",
                )) {
                    r#"{"results":{"bindings":[]}}"#
                } else if let Some(reply) = &data_reply {
                    reply.as_str()
                } else if query.contains("ASK") {
                    r#"{"head":{},"boolean":false,"result":false}"#
                } else {
                    r#"{"head":{"vars":[]},"results":{"bindings":[]},"rows":[],"count":0,"truncated":false}"#
                }
            } else {
                r#"{"status":"ok","graphs":[]}"#
            };
            log.push(Request {
                first,
                headers,
                signed,
                body,
            });
            write!(reader.into_inner(), "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        }
        log
    });
    let mut command = Command::new(env!("CARGO_BIN_EXE_sd"));
    command
        .env_clear()
        .current_dir(&temp.0)
        .env("HOME", &temp.0)
        .env("XDG_CONFIG_HOME", &temp.0);
    command
        .envs(extra.iter().copied())
        .args([
            "--quipu",
            &url,
            "--graph",
            "https://example.test/project/control",
            "--json",
        ])
        .args(args);
    let result = command.output().unwrap();
    done.store(true, Ordering::Relaxed);
    (result, server.join().unwrap())
}

fn probe(extra: &[(&str, &str)]) -> Vec<Headers> {
    let (result, requests) = capture(&PrivateHome::new(), extra, &["show", "fixture-1"], None);
    assert_eq!(
        result.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let result: Vec<_> = requests.into_iter().map(|r| r.headers).collect();
    assert_eq!(
        result.len(),
        2,
        "one live family query with vocabulary probes and one archive lookup"
    );
    for headers in &result {
        assert_eq!(headers["x-quipu-client"], "seeds/show");
        let expected_source = extra
            .iter()
            .find(|(key, _)| *key == "QUIPU_SOURCE")
            .map_or("sd-show", |(_, value)| *value);
        assert_eq!(headers["x-quipu-source"], expected_source);
        let expected = if extra.contains(&("QUIPU_OPERATION", "ready")) {
            "ready"
        } else {
            "show"
        };
        assert_eq!(headers["x-quipu-operation"], expected);
    }
    result
}

#[test]
fn unknown_and_stale_callers_keep_bounded_parsed_task_on_real_requests() {
    for extra in [vec![], vec![("SHANTY_AGENT", "stale-crew")]] {
        for headers in probe(&extra) {
            assert!(!headers.contains_key("x-quipu-agent"));
            assert_eq!(headers["x-quipu-task"], "sd-show");
        }
    }
}

#[test]
fn explicit_empty_and_invalid_tasks_suppress_real_transport_fallback() {
    for invalid in ["", "bad task", "private/item"] {
        for headers in probe(&[("QUIPU_TASK", invalid)]) {
            assert!(!headers.contains_key("x-quipu-task"));
            assert!(!headers.contains_key("x-quipu-agent"));
        }
    }
}

#[test]
fn explicit_and_known_harness_context_cross_real_transport() {
    for headers in probe(&[
        ("QUIPU_AGENT", "declared-reader"),
        ("SHANTY_AGENT", "other-reader"),
        ("QUIPU_TASK", "test-work"),
        ("QUIPU_SESSION", "declared-session"),
    ]) {
        assert_eq!(headers["x-quipu-agent"], "declared-reader");
        assert_eq!(headers["x-quipu-task"], "test-work");
        assert_eq!(headers["x-quipu-session"], "declared-session");
    }
    for headers in probe(&[
        ("SHANTY_AGENT", "declared-crew"),
        ("CODEX_HOME", "declared-harness"),
        ("QUIPU_TASK", "test-work"),
    ]) {
        assert_eq!(headers["x-quipu-agent"], "declared-crew");
        assert_eq!(headers["x-quipu-task"], "test-work");
    }
}

#[test]
fn outer_st_command_crosses_all_actual_cli_requests() {
    probe(&[("QUIPU_OPERATION", "private-123")]);
    for headers in probe(&[("QUIPU_SOURCE", "st-anchor"), ("QUIPU_OPERATION", "ready")]) {
        assert_eq!(headers["x-quipu-source"], "st-anchor");
        assert_eq!(headers["x-quipu-task"], "sd-show");
        assert_eq!(headers["x-quipu-operation"], "ready");
        assert!(!headers.contains_key("x-quipu-agent"));
    }
}

#[test]
fn signed_cli_bounds_current_and_pinned_requests_including_metadata() {
    use seeds::vocab::{self, term};
    let home = PrivateHome::new();
    let dir = home.0.join("seeds");
    std::fs::create_dir(&dir).unwrap();
    let key = dir.join("fixture.key");
    std::fs::write(&key, "5b".repeat(32)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::fs::write(
        dir.join("config.toml"),
        r#"[quipu]
signing_key_file="fixture.key"
signing_session="fixture-session"
signing_introducer="urn:fixture:issuer"
"#,
    )
    .unwrap();

    let read = |args: &[&str], rows: Vec<Value>, code| {
        let reply = json!({"results":{"bindings": rows}}).to_string();
        let pinned_args = [&["--at", "42"][..], args].concat();
        let (pinned, requests) = capture(&home, &[], &pinned_args, Some(reply.clone()));
        let check = |out: &std::process::Output, requests: &[Request], count| {
            assert_eq!(
                out.status.code(),
                Some(code),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(requests.len(), count);
            assert!(requests[0].first.starts_with("GET /stats "));
            for r in &requests[1..] {
                assert!(r.first.starts_with("POST /query ") && r.signed);
            }
            assert!(requests[1].body["query"]
                .as_str()
                .unwrap()
                .contains("SELECT ?probe WHERE"));
            assert!(requests[1].body.get("tx").is_none());
        };
        check(&pinned, &requests, 3);
        assert_eq!(requests[2].body["tx"], 42);

        let show = args[0] == "show";
        let current_reply = if show {
            let mut live = rows;
            live.push(json!({"probe":{"type":"literal","value":"complete"}}));
            json!({"results":{"bindings":live}}).to_string()
        } else {
            reply
        };
        let (current, requests) = capture(&home, &[], args, Some(current_reply));
        check(&current, &requests, if show && code == 0 { 2 } else { 3 });
        assert!(requests.iter().all(|r| r.body.get("tx").is_none()));
        assert_eq!(current.stdout, pinned.stdout);
        serde_json::from_slice::<Value>(&current.stdout).unwrap()
    };
    let literal = |value: &str| json!({"type":"literal","value":value});
    let iri = |value: &str| json!({"type":"uri","value":value});
    let facts = |id: &str| {
        [
            (vocab::RDF_TYPE.to_string(), iri(&term::work_item())),
            (term::identifier(), literal(id)),
        ]
        .map(|(p, o)| json!({"s":iri(&vocab::item_iri(id)), "g":literal("0"), "p":iri(&p), "o":o}))
    };
    let mut rows = vec![json!({"total":literal("4000")})];
    for id in ["fixture-3", "fixture-1", "fixture-2"] {
        for mut row in facts(id) {
            row["n"] = literal("2");
            rows.push(row);
        }
    }
    let page = read(&["list", "--limit", "3"], rows, 0);
    assert_eq!(page["total"], 4000);
    assert_eq!(page["has_more"], true);
    let issues = page["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 3);
    for (i, issue) in issues.iter().enumerate() {
        assert_eq!(issue["id"], format!("fixture-{}", i + 1));
        assert_eq!(issue["dependent_count"], 2);
    }
    let show = read(&["show", "fixture-1"], facts("fixture-1").to_vec(), 0);
    assert_eq!(show[0]["id"], "fixture-1");
    let missing = read(&["show", "fixture-9"], vec![], 3);
    assert_eq!(missing["error"]["code"], "NOT_FOUND");
}
