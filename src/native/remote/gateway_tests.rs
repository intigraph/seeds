//! Actual HTTP gateway recovery; updates must never be replayed.
use super::*;
use std::io::{BufRead, BufReader, Read, Write};

pub(super) fn server(
    replies: Vec<(u16, &'static str)>,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (code, body) in replies {
            let (stream, _) = crate::native::test_tcp::accept_until(
                &listener,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
                || false,
            )
            .unwrap()
            .unwrap();
            let mut reader = BufReader::new(stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            requests.push(format!("{first}{}", String::from_utf8(bytes).unwrap()));
            write!(
                reader.get_mut(),
                "HTTP/1.1 {code} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        requests
    });
    (base, worker)
}

#[test]
fn gateway_health_and_read_recover_but_write_is_unknown_without_replay() {
    let (base, worker) = server(vec![
        (503, "restart"),
        (200, "ok"),
        (502, "restart"),
        (200, "read-ok"),
        (502, "unknown-write"),
    ]);
    let b = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
    assert_eq!(
        b.post("/query", "application/json", "read-body", false)
            .unwrap(),
        "read-ok"
    );
    let (unknown, error) = b
        .send("/update", "application/sparql-update", "write-body", true)
        .unwrap_err();
    assert!(unknown);
    assert!(error.message.contains("HTTP 502"));
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0], requests[1]);
    assert_eq!(requests[2], requests[3]);
    assert!(requests[4].contains("write-body"));
}

#[test]
fn gateway_does_not_retry_408_or_refusals() {
    for code in [400, 401, 403, 408, 500] {
        let (base, worker) = server(vec![(200, "ok"), (code, "refused")]);
        let b = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
        assert!(b
            .post("/query", "application/json", "read-body", false)
            .is_err());
        assert_eq!(worker.join().unwrap().len(), 2);
    }
}

#[test]
fn gateway_outage_stops_after_five_attempts() {
    let (base, worker) = server(vec![(503, "still restarting"); 5]);
    let error = RemoteBackend::connect(&base, "urn:test", None, None, &[])
        .err()
        .expect("an exhausted outage is not healthy");
    assert!(error.message.contains("HTTP 503"));
    assert_eq!(worker.join().unwrap().len(), 5);
}

#[test]
fn unordered_subject_ranges_are_complete_and_duplicate_pages_progress() {
    const FIRST: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:m"}},{"s":{"type":"uri","value":"urn:a"}},{"s":{"type":"uri","value":"urn:m"}}]}}"#;
    const LOWER: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:c"}},{"s":{"type":"uri","value":"urn:a"}},{"s":{"type":"uri","value":"urn:b"}}]}}"#;
    const A: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:a"}}]}}"#;
    const C: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:c"}}]}}"#;
    const Z: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:z"}}]}}"#;
    let (base, worker) = server(vec![
        (200, "ok"),
        (200, FIRST),
        (200, LOWER),
        (200, A),
        (200, C),
        (200, Z),
    ]);
    let mut backend = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
    backend.subject_page = 3;
    assert_eq!(
        backend
            .subjects_bisected("GRAPH <urn:test> { ?s ?p ?o }", "urn:test", None)
            .unwrap(),
        vec!["urn:a", "urn:b", "urn:c", "urn:m", "urn:z"]
    );
    let requests = worker.join().unwrap();
    assert!(requests.iter().all(|request| !request.contains("ORDER BY")));
    assert!(requests[3].contains("FILTER(STR(?s) <"));
    assert!(requests[4].contains("FILTER(STR(?s) >"));
}

// aegis-ek4.1: listings read ordered key pages first; bisection is the
// fallback when an ordered read cannot be trusted.
#[test]
fn ordered_subject_pages_read_each_subject_once() {
    const PAGE1: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:a"}},{"s":{"type":"uri","value":"urn:b"}},{"s":{"type":"uri","value":"urn:b"}}]}}"#;
    const PAGE2: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:c"}}]}}"#;
    let (base, worker) = server(vec![(200, "ok"), (200, PAGE1), (200, PAGE2)]);
    let mut backend = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
    backend.subject_page = 3;
    assert_eq!(
        backend
            .subjects_where("urn:test", "?s ?p ?o", None)
            .unwrap(),
        vec!["urn:a", "urn:b", "urn:c"]
    );
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 3, "one request per page, no re-reads");
    assert!(requests[1].contains("ORDER BY STR(?s) LIMIT 3"));
    assert!(!requests[1].contains("FILTER(STR(?s) >"));
    assert!(requests[2].contains(r#"FILTER(STR(?s) > \"urn:b\")"#));
}

#[test]
fn an_untrusted_ordered_page_falls_back_to_bisection() {
    const UNORDERED: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:m"}},{"s":{"type":"uri","value":"urn:a"}},{"s":{"type":"uri","value":"urn:m"}}]}}"#;
    const FIRST: &str = UNORDERED;
    const LOWER: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:c"}},{"s":{"type":"uri","value":"urn:a"}},{"s":{"type":"uri","value":"urn:b"}}]}}"#;
    const A: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:a"}}]}}"#;
    const C: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:c"}}]}}"#;
    const Z: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:z"}}]}}"#;
    for (status, keyset) in [
        (200, UNORDERED),
        (400, r#"{"error":"ORDER BY retained key budget exceeded"}"#),
    ] {
        let (base, worker) = server(vec![
            (200, "ok"),
            (status, keyset),
            (200, FIRST),
            (200, LOWER),
            (200, A),
            (200, C),
            (200, Z),
        ]);
        let mut backend = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
        backend.subject_page = 3;
        assert_eq!(
            backend
                .subjects_where("urn:test", "?s ?p ?o", None)
                .unwrap(),
            vec!["urn:a", "urn:b", "urn:c", "urn:m", "urn:z"],
            "keyset answer {status}"
        );
        let requests = worker.join().unwrap();
        assert!(requests[1].contains("ORDER BY"));
        assert!(requests[2..]
            .iter()
            .all(|request| !request.contains("ORDER BY")));
    }
}

#[test]
fn repeated_out_of_range_subject_refuses_instead_of_looping() {
    const SAME: &str = r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:m"}},{"s":{"type":"uri","value":"urn:m"}}]}}"#;
    let (base, worker) = server(vec![(200, "ok"), (200, SAME), (200, SAME)]);
    let mut backend = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
    backend.subject_page = 2;
    let error = backend
        .subjects_bisected("GRAPH <urn:test> { ?s ?p ?o }", "urn:test", None)
        .unwrap_err();
    assert!(error.message.contains("outside its requested range"));
    assert_eq!(worker.join().unwrap().len(), 3);
}

#[test]
fn invalid_label_aggregate_refuses_without_a_snapshot_fallback() {
    for (body, expected) in [
        (
            r#"{"results":{"bindings":[]},"truncated":true}"#,
            "truncated",
        ),
        (
            r#"{"results":{"bindings":[{"label":{"type":"literal","value":"alpha"}}]}}"#,
            "invalid label count",
        ),
        (
            r#"{"results":{"bindings":[{"label":{"type":"literal","value":"alpha"},"n":{"type":"literal","value":"-1"}}]}}"#,
            "invalid label count",
        ),
        (
            r#"{"results":{"bindings":[{"n":{"type":"literal","value":"1"}}]}}"#,
            "invalid label",
        ),
    ] {
        let (base, worker) = server(vec![(200, "ok"), (200, body)]);
        let backend = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
        let error = crate::engine::labels(&backend, None, None).unwrap_err();
        assert!(error.message.contains(expected), "{error:?}");
        let requests = worker.join().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].contains("GROUP BY ?label"));
        assert!(!requests[1].contains("ORDER BY"));
    }
}

#[test]
fn gateway_graph_and_history_reads_recover_with_metadata_validation_intact() {
    let (base, worker) = server(vec![
        (200, "ok"),
        (503, "restart"),
        (200, r#"{"graphs":[{"iri":"urn:test"}]}"#),
        (502, "restart"),
        (200, r#"{"transactions":[{"id":19}],"count":1}"#),
    ]);
    let backend = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
    assert!(backend.graph_iris().unwrap().contains("urn:test"));
    assert_eq!(
        backend.history_transaction_at_or_after(17).unwrap(),
        Some(19)
    );
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[1], requests[2]);
    assert_eq!(requests[3], requests[4]);
    assert!(requests[1].starts_with("GET /graphs "));
    assert!(requests[3].starts_with("GET /transactions?since=16&limit=1 "));
}

#[test]
fn owner_patterns_keep_defaults_without_a_separate_presence_request() {
    let (base, worker) = server(vec![(200, "ok")]);
    let backend = RemoteBackend::connect(&base, "urn:board", None, None, &[]).unwrap();
    for statuses in [
        None,
        Some(["closed".into()].into()),
        Some(["open".into()].into()),
    ] {
        let query = crate::backend::SeedQuery {
            assignee: Some("reader".into()),
            statuses,
            ..Default::default()
        };
        for graph in ["urn:board", "urn:other"] {
            let actual = backend.owner_seed_query_pattern(graph, &query).unwrap();
            assert_eq!(actual, vocab::seed_query_pattern_var(&query, "?s"));
        }
    }
    assert_eq!(
        worker.join().unwrap().len(),
        1,
        "health only; no race-prone presence read"
    );
}

#[test]
fn external_status_changes_never_hide_default_open_items() {
    use quipu::{Datum, Op, Store, Value};
    let (base, worker) = server(vec![(200, "ok")]);
    let backend = RemoteBackend::connect(&base, "urn:mutable", None, None, &[]).unwrap();
    let query = crate::backend::SeedQuery {
        assignee: Some("reader".into()),
        statuses: Some(["open".into()].into()),
        ..Default::default()
    };
    // First read observes no defaults; a different writer may mutate next.
    backend
        .owner_seed_query_pattern("urn:mutable", &query)
        .unwrap();
    worker.join().unwrap();
    let mut store = Store::open_in_memory().unwrap();
    let graph = store.graph_create("urn:mutable").unwrap();
    let entity = store.intern("urn:seed:external").unwrap();
    let ty = store.intern(vocab::RDF_TYPE).unwrap();
    let class = store.intern(&term::work_item()).unwrap();
    let owner = store.intern(&term::assigned_to()).unwrap();
    let status = store.intern(&term::status()).unwrap();
    let datum = |attribute, value, op| Datum {
        entity,
        attribute,
        value,
        op,
        valid_from: "2026-01-01T00:00:00Z".into(),
        valid_to: None,
    };
    let apply = |store: &mut Store, facts: Vec<Datum>| {
        store
            .transact_to_graph(&facts, "2026-01-01T00:00:00Z", None, None, graph)
            .unwrap();
    };
    apply(
        &mut store,
        vec![
            datum(ty, Value::Ref(class), Op::Assert),
            datum(owner, Value::Str("reader".into()), Op::Assert),
        ],
    );
    let check = |store: &Store, expected: usize, stage: &str| {
        let actual = backend
            .owner_seed_query_pattern("urn:mutable", &query)
            .unwrap()
            .unwrap();
        let conservative = vocab::seed_query_pattern_var(&query, "?s").unwrap();
        let discover = |pattern: &str| {
            quipu::sparql::query(
                store,
                &format!("SELECT DISTINCT ?s WHERE {{ GRAPH <urn:mutable> {{ {pattern} }} }}"),
            )
            .unwrap()
            .rows()
            .to_vec()
        };
        let control = discover(&conservative);
        assert_eq!(
            control.len(),
            expected,
            "conservative positive/negative: {stage}"
        );
        assert_eq!(
            discover(&actual),
            control,
            "external change hidden: {stage}"
        );
    };
    check(&store, 1, "external addition without status");
    apply(
        &mut store,
        vec![datum(status, Value::Str("closed".into()), Op::Assert)],
    );
    check(&store, 0, "canonical closed is excluded");
    apply(
        &mut store,
        vec![datum(status, Value::Str("closed".into()), Op::Retract)],
    );
    check(&store, 1, "external status removal");
    apply(&mut store, vec![datum(status, Value::Int(7), Op::Assert)]);
    check(&store, 1, "external irregular status");
}

fn assert_declared_read_agent(request: &str) {
    let expected = crate::native::provenance::declared_agent_from(|key| std::env::var(key).ok())
        .map(|agent| agent.to_ascii_lowercase());
    let actual = request
        .lines()
        .find_map(|line| line.strip_prefix("x-quipu-agent: ").map(str::trim));
    assert_eq!(actual, expected.as_deref(), "{request}");
}

#[test]
fn signed_identity_checks_binding_and_preserves_declared_attribution() {
    for mutation in [
        "valid",
        "wrong_key",
        "wrong_session",
        "unkeyed",
        "wrong_class",
        "empty_principal",
    ] {
        let signer = crate::native::attest::Signer::from_seed(
            [47; 32],
            "synthetic-session",
            "urn:crew:introducer",
        )
        .unwrap();
        let mut value = json!({"authenticated":true,"auth_class":"attested_session",
            "principal":"synthetic-owner","key_id":signer.key_id(),"session":signer.session});
        match mutation {
            "wrong_key" => value["key_id"] = json!("sha256:wrong"),
            "wrong_session" => value["session"] = json!("other-session"),
            "unkeyed" => value["authenticated"] = json!(false),
            "wrong_class" => value["auth_class"] = json!("named_bearer"),
            "empty_principal" => value["principal"] = json!(""),
            _ => (),
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let mut captured = Vec::new();
            // /stats first (the v2 audience, read unsigned), then the signed
            // /health and /identity.
            let stats = r#"{"store_id":"urn:uuid:gateway-fixture"}"#.to_string();
            for body in [stats, "ok".to_string(), value.to_string()] {
                let (stream, _) = crate::native::test_tcp::accept_until(
                    &listener,
                    std::time::Instant::now() + std::time::Duration::from_secs(30),
                    || false,
                )
                .unwrap()
                .unwrap();
                let mut reader = BufReader::new(stream);
                let mut headers = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                    headers.push_str(&line);
                }
                let mut payload = vec![0; length];
                reader.read_exact(&mut payload).unwrap();
                captured.push(headers.to_ascii_lowercase());
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            captured
        });
        let backend =
            RemoteBackend::connect(&base, "urn:fixture", None, Some(signer), &[]).unwrap();
        let result = backend.authenticated_identity();
        assert_eq!(result.is_ok(), mutation == "valid", "{mutation}");
        let requests = worker.join().unwrap();
        assert!(requests[0].starts_with("get /stats "), "{}", requests[0]);
        assert!(
            !requests[0].contains("x-quipu-attestation:"),
            "the audience is read before anything is signed"
        );
        assert!(requests[1].starts_with("get /health "), "{}", requests[1]);
        // aegis-712c: the health check is unsigned (a signed read waits on the
        // server's writer lock), yet it still never declares the actor.
        assert!(
            !requests[1].contains("x-quipu-attestation:"),
            "{}",
            requests[1]
        );
        assert!(requests[2].starts_with("post /identity "));
        for (index, request) in requests.into_iter().enumerate().skip(1) {
            assert_eq!(request.contains("x-quipu-attestation:"), index != 1);
            if index == 1 {
                assert_declared_read_agent(&request);
            } else {
                assert!(!request.contains("x-quipu-agent:"));
            }
            assert!(!request.contains("x-quipu-session:"));
            assert!(!request.contains("authorization:"));
        }
    }
}

/// aegis-2idcev: with a signer, an unusable `/stats` (an error status, no
/// `store_id`, or a store id that could break the signed message) refuses the
/// connection with NOTHING signed. A silent fall back to the audience-free v1
/// would turn every one of these into a v1 request.
#[test]
fn an_unusable_stats_refuses_before_anything_is_signed() {
    let served = r#"{"store_id":"urn:uuid:served"}"#;
    for (name, status, body, pin) in [
        (
            "error status",
            "500 Internal Server Error",
            "{}".to_string(),
            None,
        ),
        ("not found", "404 Not Found", "{}".to_string(), None),
        ("no store_id", "200 OK", r#"{"facts":1}"#.to_string(), None),
        (
            "control char",
            "200 OK",
            r#"{"store_id":"urn:uuid:a\naudience=b"}"#.to_string(),
            None,
        ),
        // A usable id that is not the one the user pinned.
        (
            "pin mismatch",
            "200 OK",
            served.to_string(),
            Some("urn:uuid:pinned"),
        ),
    ] {
        let signer = crate::native::attest::Signer::from_seed([47; 32], "s", "i")
            .unwrap()
            .with_audience(crate::native::attest::Audience::Store {
                pin: pin.map(str::to_owned),
            });
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = std::thread::spawn(move || {
            let mut captured = Vec::new();
            while !worker_stop.load(std::sync::atomic::Ordering::Relaxed) {
                let Some((stream, _)) = crate::native::test_tcp::accept_until(
                    &listener,
                    std::time::Instant::now() + std::time::Duration::from_secs(30),
                    || worker_stop.load(std::sync::atomic::Ordering::Relaxed),
                )
                .unwrap() else {
                    break;
                };
                let mut reader = BufReader::new(stream);
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    headers.push_str(&line);
                }
                captured.push(headers.to_ascii_lowercase());
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            captured
        });
        let result = RemoteBackend::connect(&base, "urn:fixture", None, Some(signer), &[]);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let requests = worker.join().unwrap();
        let Err(error) = result else {
            panic!("{name}: connected without a usable store id");
        };
        assert!(
            error.to_string().contains("not signing for")
                || error.to_string().contains("cannot reach"),
            "{name}: {error}"
        );
        assert!(!requests.is_empty(), "{name}: control: /stats was asked");
        assert!(
            requests.iter().all(|r| r.starts_with("get /stats ")),
            "{name}: only /stats may be sent: {requests:?}"
        );
        assert!(
            requests.iter().all(|r| !r.contains("x-quipu-attestation:")),
            "{name}: something was signed"
        );
    }
}

#[test]
fn lost_message_response_resolves_original_binding_without_replaying_update() {
    use crate::message::{message_id, window_graph, Message};
    let graph = "https://example.org/project/mail";
    let first_at = "2026-11-01T23:59:59Z";
    let retry_at = "2026-11-02T00:00:01Z";
    let original = Message {
        id: message_id(Some("lost"), "reader", first_at, "body"),
        recipient: "reader".into(),
        sender: Some("sender".into()),
        sent_at: first_at.into(),
        text: "body".into(),
        kind: "note".into(),
        delivery_key: Some("lost".into()),
        about: vec![],
        read_at: None,
    };
    let old = window_graph(graph, first_at).unwrap();
    let new = window_graph(graph, retry_at).unwrap();
    let facts: Vec<_> = original
        .facts()
        .into_iter()
        .map(|(p, o)| {
            let value = match o {
                Obj::Iri(v) => json!({"type":"uri","value":v}),
                Obj::Str(v) => json!({"type":"literal","value":v}),
                Obj::Typed { lexical, datatype } => {
                    json!({"type":"literal","value":lexical,"datatype":datatype})
                }
                _ => panic!("unexpected fixture fact"),
            };
            json!({"window":{"type":"uri","value":old},"p":{"type":"uri","value":p},"o":value})
        })
        .collect();
    let binding =
        json!({"results":{"bindings":[{"window":{"type":"uri","value":old}}]}}).to_string();
    let body = json!({"results":{"bindings":facts}}).to_string();
    let binding: &str = Box::leak(binding.into_boxed_str());
    let body: &str = Box::leak(body.into_boxed_str());
    for outcome in ["present", "absent", "unreadable", "dangling"] {
        let mut replies = vec![(200, "ok"), (502, "lost")];
        match outcome {
            "present" | "dangling" => {
                replies.push((200, binding));
                replies.push((200, if outcome == "present" { body } else { binding }));
            }
            "absent" => replies.push((200, r#"{"results":{"bindings":[]}}"#)),
            _ => replies.push((408, "unreadable")),
        }
        let (base, worker) = server(replies);
        let mut b = RemoteBackend::connect(&base, graph, None, None, &[]).unwrap();
        let mut retry = original.clone();
        retry.sent_at = retry_at.into();
        let ctx = Ctx {
            now: retry_at.into(),
            actor: "sender".into(),
            prefix: "test".into(),
            claims: Default::default(),
        };
        let result = b.message_send(&ctx, &new, &retry, "test");
        if outcome == "present" {
            assert!(result.is_ok(), "{result:?}");
        } else {
            assert_eq!(result.unwrap_err().kind, ErrorKind::Indeterminate);
        }
        let requests = worker.join().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.starts_with("POST /update "))
                .count(),
            1
        );
        assert!(requests[2].contains("message-bindings"));
        assert!(requests[2].contains(&format!("GRAPH <{new}>")));
        if matches!(outcome, "present" | "dangling") {
            assert_eq!(requests.len(), 4);
            assert!(requests[3].contains("message-bindings"));
            assert!(requests[3].contains(&format!("GRAPH <{old}>")));
        }
    }
}

/// aegis-dnw: a signed read still declares its source and operation (they name
/// what reads, not who), while the actor stays key-derived: no declared agent
/// or session is ever sent beside the attestation. Before this, an enrolled
/// `sd` sent every /query undeclared, so no reader could be attributed.
#[test]
fn signed_reads_declare_source_and_operation_but_never_the_actor() {
    let signer =
        crate::native::attest::Signer::from_seed([47; 32], "synthetic-session", "urn:crew:i")
            .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let mut captured = Vec::new();
        let bodies = [
            r#"{"store_id":"urn:uuid:gateway-fixture"}"#,
            "ok",
            r#"{"results":{"bindings":[]}}"#,
        ];
        for body in bodies {
            let (stream, _) = crate::native::test_tcp::accept_until(
                &listener,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
                || false,
            )
            .unwrap()
            .unwrap();
            let mut reader = BufReader::new(stream);
            let mut headers = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                headers.push_str(&line);
            }
            let mut payload = vec![0; length];
            reader.read_exact(&mut payload).unwrap();
            captured.push(headers.to_ascii_lowercase());
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        captured
    });
    let backend = RemoteBackend::connect(&base, "urn:fixture", None, Some(signer), &[]).unwrap();
    backend
        .select("SELECT ?s WHERE { ?s ?p ?o } LIMIT 1", None)
        .unwrap();
    let requests = worker.join().unwrap();
    assert!(requests[0].starts_with("get /stats "), "{}", requests[0]);
    assert!(requests[1].starts_with("get /health "), "{}", requests[1]);
    assert!(requests[2].starts_with("post /query "), "{}", requests[2]);
    // aegis-712c: health declares like a signed read but is not itself signed.
    for (request, operation, signed) in [
        (&requests[1], "health", false),
        (&requests[2], "query", true),
    ] {
        assert_eq!(
            request.contains("x-quipu-attestation:"),
            signed,
            "{request}"
        );
        assert!(request.contains("x-quipu-source: "), "{request}");
        assert!(
            request.contains(&format!("x-quipu-operation: {operation}\r\n")),
            "{request}"
        );
        assert_declared_read_agent(request);
        assert!(!request.contains("x-quipu-session:"), "{request}");
        assert!(!request.contains("authorization:"), "{request}");
    }
}

#[test]
fn remote_lane_cap_graph_refuses_a_truncated_or_oversized_read() {
    // aegis-8dda.3: caps are never judged from a partial set of board facts.
    let fact = |v: &str| format!(r#"{{"v":{{"type":"literal","value":"{v}"}}}}"#);
    let many = (0..=crate::model::LANE_CAP_FACTS_MAX)
        .map(|i| fact(&format!("later.k{i}=1")))
        .collect::<Vec<_>>()
        .join(",");
    let oversized: &'static str =
        Box::leak(format!(r#"{{"results":{{"bindings":[{many}]}}}}"#).into_boxed_str());
    for body in [
        r#"{"results":{"bindings":[{"v":{"type":"literal","value":"later=150"}}]},"truncated":true}"#,
        oversized,
    ] {
        let (base, worker) = server(vec![(200, "ok"), (200, body)]);
        let backend = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
        let error = backend.lane_cap_graph().unwrap_err();
        assert!(error.message.contains("not read completely"), "{error:?}");
        let requests = worker.join().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].contains("laneCap"));
    }
    let (base, worker) = server(vec![
        (200, "ok"),
        (
            200,
            r#"{"results":{"bindings":[{"v":{"type":"literal","value":"later=150"}}]}}"#,
        ),
    ]);
    let backend = RemoteBackend::connect(&base, "urn:test", None, None, &[]).unwrap();
    let caps = backend.lane_cap_graph().unwrap();
    assert_eq!(caps.get("later"), Some(&150));
    worker.join().unwrap();
}

#[test]
fn directive_rank_negotiates_the_decodable_wire_format() {
    const BOARD: &str =
        r#"{"results":{"bindings":[{"e":{"type":"literal","value":"l control"}}]}}"#;
    const TYPED: &str = r#"{"results":{"bindings":[{"target":{"type":"literal","value":"https://seeds.local/item/typed"}}]}}"#;
    const DEFAULT: &str = r#"{"rows":[{"e":"l control"}],"count":1,"truncated":false}"#;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let mut captured = Vec::new();
        for step in 0..3 {
            let (stream, _) = crate::native::test_tcp::accept_until(
                &listener,
                std::time::Instant::now() + std::time::Duration::from_secs(10),
                || false,
            )
            .unwrap()
            .unwrap();
            let mut reader = BufReader::new(stream);
            let mut headers = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                headers.push_str(&line);
            }
            let mut payload = vec![0; length];
            reader.read_exact(&mut payload).unwrap();
            let headers = headers.to_ascii_lowercase();
            let body = if step == 0 {
                "ok"
            } else if !headers.contains("accept: application/sparql-results+json\r\n") {
                DEFAULT
            } else if step == 1 {
                BOARD
            } else if step == 2 {
                TYPED
            } else {
                DEFAULT
            };
            captured.push(headers);
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        captured
    });
    let backend = RemoteBackend::connect(&base, "urn:fixture", None, None, &[]).unwrap();
    let result = backend.directive_rank_evidence(&[]);
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 3);
    let evidence = result.unwrap().unwrap();
    assert!(evidence.targets.contains("control"));
    assert!(evidence.targets.contains("typed"));
    assert!(!evidence.typed_unknown);
    for request in &requests[1..] {
        assert!(request.contains("accept: application/sparql-results+json\r\n"));
    }
}

/// A ready candidate with one explicit parent.
fn child_of(id: &str, parent: &str) -> crate::model::Seed {
    crate::model::Seed {
        id: id.into(),
        parent: Some(parent.into()),
        ..Default::default()
    }
}

/// A SPARQL answer of one packed string column.
fn packed(rows: &[&str]) -> &'static str {
    let bindings: Vec<_> = rows
        .iter()
        .map(|row| serde_json::json!({"e": {"type": "literal", "value": row}}))
        .collect();
    let body = serde_json::json!({"results": {"bindings": bindings}});
    Box::leak(body.to_string().into_boxed_str())
}

const NO_TYPED: &str = r#"{"results":{"bindings":[]}}"#;

#[test]
fn a_failed_typed_read_keeps_board_evidence_and_is_partial() {
    let (base, worker) = server(vec![
        (200, "ok"),
        (200, packed(&["l control"])),
        (500, "refused"),
        (200, packed(&["p task control.1"])),
        (200, packed(&[])),
    ]);
    let backend = RemoteBackend::connect(&base, "urn:fixture", None, None, &[]).unwrap();
    let evidence = backend
        .directive_rank_evidence(&[child_of("task", "control.1")])
        .unwrap()
        .unwrap();
    assert!(evidence.typed_unknown);
    assert!(evidence.targets.contains("control"));
    assert!(evidence.parents["task"].contains("control.1"));
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 5);
    assert!(requests[2].contains("trackedBy"));
    // Only the candidate is asked for, then its parent and that one's dotted
    // ancestor.
    assert!(requests[3].contains("item/task>") && !requests[3].contains("item/control"));
    assert!(requests[4].contains("item/control.1>") && requests[4].contains("item/control>"));
}

#[test]
fn a_refused_malformed_or_cut_link_read_is_an_error() {
    let cut = r#"{"results":{"bindings":[]},"truncated":true}"#;
    for (code, body, why) in [
        (500, "refused", "read UNKNOWN"),
        (200, packed(&["p task"]), "malformed row"),
        (200, cut, "row bound"),
    ] {
        let (base, worker) = server(vec![
            (200, "ok"),
            (200, packed(&["l control"])),
            (200, NO_TYPED),
            (code, body),
        ]);
        let backend = RemoteBackend::connect(&base, "urn:fixture", None, None, &[]).unwrap();
        let error = backend
            .directive_rank_evidence(&[child_of("task", "control")])
            .err()
            .unwrap();
        assert!(error.message.contains(why), "{error:?}");
        // One attempt, no replay.
        assert_eq!(worker.join().unwrap().len(), 4);
    }
}

#[test]
fn a_board_without_any_signal_asks_for_no_link() {
    let (base, worker) = server(vec![(200, "ok"), (200, packed(&[])), (200, NO_TYPED)]);
    let backend = RemoteBackend::connect(&base, "urn:fixture", None, None, &[]).unwrap();
    let evidence = backend
        .directive_rank_evidence(&[child_of("task", "control")])
        .unwrap()
        .unwrap();
    assert!(evidence.targets.is_empty() && evidence.parents.is_empty());
    assert_eq!(worker.join().unwrap().len(), 3);
}

#[test]
fn directive_rank_refusals_make_one_attempt_without_replaying() {
    // A refused label read is UNKNOWN for the whole signal: no further read.
    for code in [400, 403, 408, 500] {
        let (base, worker) = server(vec![(200, "ok"), (code, "refused")]);
        let backend = RemoteBackend::connect(&base, "urn:fixture", None, None, &[]).unwrap();
        assert!(backend.directive_rank_evidence(&[]).is_err());
        assert_eq!(worker.join().unwrap().len(), 2);
    }
}
