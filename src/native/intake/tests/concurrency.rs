//! Compare the same HTTP reads with and without the backend's job support.
use super::*;
use crate::backend::{Claims, DuplicateJobs};
use crate::native::remote::RemoteBackend;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Delay,
    Duplicate,
    OverCap,
    ClosedError,
    ResolveError,
    ActiveError,
    BothErrors,
}

struct Fixture {
    remote: RemoteBackend,
    parallel: bool,
    active: Snapshot,
}

impl Backend for Fixture {
    fn snapshot_where_brief(&self, query: &SeedQuery) -> Result<Snapshot> {
        self.remote.snapshot_where_brief(query)?;
        Ok(self.active.clone())
    }
    fn snapshot_closed_since_capped(
        &self,
        since: Option<&str>,
        cap: usize,
    ) -> Result<Option<Snapshot>> {
        self.remote.snapshot_closed_since_capped(since, cap)
    }
    fn creation_resolution(
        &self,
        title: &str,
        description: Option<&str>,
    ) -> Result<Option<Vec<EntityCandidate>>> {
        self.remote.creation_resolution(title, description)
    }
    fn spawn_duplicate_reads(
        &self,
        closed: Option<(&str, usize)>,
        title: &str,
        description: Option<&str>,
    ) -> Option<DuplicateJobs> {
        if self.parallel {
            self.remote
                .spawn_duplicate_reads(closed, title, description)
        } else {
            None
        }
    }
    fn snapshot(&self, _: Option<u64>) -> Result<Snapshot> {
        unreachable!()
    }
    fn ready_ids(&self, _: Option<u64>) -> Result<Vec<String>> {
        unreachable!()
    }
    fn claims_of(&self, _: &str) -> Result<Vec<(u64, Claims)>> {
        unreachable!()
    }
    fn commit(&mut self, _: &WriteBatch, _: &Ctx) -> Result<u64> {
        unreachable!()
    }
}

fn serve(listener: std::net::TcpListener, done: &AtomicBool, case: Case) -> Vec<String> {
    let mut requests = Vec::new();
    let mut delayed = BTreeSet::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    std::thread::scope(|scope| {
        while let Some((stream, _)) =
            crate::native::test_tcp::accept_until(&listener, deadline, || {
                done.load(Ordering::Acquire)
            })
            .unwrap()
        {
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut len = 0;
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    len = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let body = String::from_utf8(body).unwrap();
            let kind = match first.split_whitespace().nth(1).unwrap() {
                "/resolve" => "resolve",
                "/query" if body.contains("?closed") => "closed",
                "/query" => "active",
                other => panic!("unexpected {other}"),
            };
            requests.push(format!("{first}{body}"));
            // Each snapshot queries both graphs. Delay only its first reply.
            let delay = case == Case::Delay && delayed.insert(kind);
            scope.spawn(move || {
                if delay { std::thread::sleep(Duration::from_millis(300)); }
                let reply = match (kind, case) {
                    ("active", Case::ActiveError | Case::BothErrors) => "active error".into(),
                    ("resolve", Case::ResolveError | Case::BothErrors) => "resolver error".into(),
                    ("closed", Case::ClosedError) => "closed error".into(),
                    ("closed", Case::OverCap) => {
                        let rows: Vec<_> = (0..=crate::intake::HINT_CLOSED_CAP)
                            .map(|n| serde_json::json!({"id":{"type":"literal","value":n.to_string()}})).collect();
                        serde_json::json!({"results":{"bindings":rows}}).to_string()
                    }
                    ("resolve", _) => r#"{"has_matches":false,"candidates":[],"vector_scope":{"kind":"whole_store"}}"#.into(),
                    _ => r#"{"results":{"bindings":[]}}"#.into(),
                };
                write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
            });
        }
    });
    requests.sort();
    requests
}

struct Outcome {
    result: Result<Option<HintResult>>,
    requests: Vec<String>,
    line: String,
}

fn run(case: Case, parallel: bool, strict: Option<bool>) -> Outcome {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let active = if case == Case::Duplicate {
        board(&[OLD]).0.snapshot(None).unwrap()
    } else {
        Snapshot::default()
    };
    let backend = Fixture {
        remote: RemoteBackend::prepare(&url, "urn:test", None, None, &[], None, None).unwrap(),
        parallel,
        active,
    };
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let server = scope.spawn(|| serve(listener, &done, case));
        let mut req = CreateReq {
            title: OLD.into(),
            ..Default::default()
        };
        let mode = strict.map(|strict| mode(&[], strict));
        let span = create_spans::Span::new(true, false);
        let result = admit(&backend, &mut req, &[], None, mode.as_ref());
        done.store(true, Ordering::Release);
        span.finish(false);
        Outcome {
            result,
            requests: server.join().unwrap(),
            line: create_spans::last_line().unwrap(),
        }
    })
}

#[test]
fn three_delayed_reads_overlap_and_send_identical_requests() {
    let serial = run(Case::Delay, false, Some(false));
    let parallel = run(Case::Delay, true, Some(false));
    assert_eq!(serial.result, Ok(Some((vec![], None))));
    assert_eq!(parallel.result, serial.result);
    assert_eq!(parallel.requests, serial.requests);
    assert_eq!(parallel.requests.len(), 5);
    let ms = |line: &str, phase: &str| -> u64 {
        line.split_once(&format!(" {phase}_ms="))
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap()
    };
    eprintln!("serial {}\nparallel {}", serial.line, parallel.line);
    assert!(ms(&serial.line, "dupes_group") > 900);
    assert!(ms(&parallel.line, "dupes_group") < 450);
    for phase in ["dupes_active", "dupes_closed", "dupes_resolve"] {
        assert!(ms(&parallel.line, phase) >= 300);
    }
}

#[test]
fn concurrent_and_inline_admission_agree() {
    use Case::*;
    for (case, strict, refuses) in [
        (Duplicate, Some(false), true),
        (OverCap, Some(false), false),
        (ClosedError, Some(false), false),
        (ResolveError, Some(false), false),
        (ResolveError, Some(true), true),
        (ResolveError, None, true),
        (ActiveError, Some(false), true),
        (BothErrors, None, true),
    ] {
        let serial = run(case, false, strict);
        let parallel = run(case, true, strict);
        assert_eq!(parallel.result, serial.result, "{case:?}");
        assert_eq!(parallel.result.is_err(), refuses, "{case:?}");
        if !refuses {
            let (_, reason) = parallel.result.unwrap().unwrap();
            assert!(reason.is_some(), "{case:?}");
        }
        if case == BothErrors {
            assert!(parallel.line.contains("dupes_resolve_calls=1"));
        }
    }
}

#[test]
fn worker_panic_is_fatal_even_in_hint_mode() {
    let job = spawn_read::<()>(|| panic!("lookup failed"));
    assert!(join_read("dupes_closed", job)
        .unwrap_err()
        .message
        .contains("panicked"));
}
