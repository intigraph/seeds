use super::*;
use crate::blockers::condition::{discover_graph, resolve_name};

#[test]
fn incomplete_blocker_probes_refuse() {
    const EMPTY: &str = r#"{"results":{"bindings":[]}}"#;
    for bad in [
        r#"{"boolean":true,"truncated":true}"#,
        r#"{"result":false,"error":"failed"}"#,
        r#"{"results":{"bindings":[{}]}}"#,
        r#"{"results":{"bindings":[]},"truncated":true}"#,
        "{}",
    ] {
        let (base, _) =
            recording_server_with_replies(None, vec![("200 OK", EMPTY), ("200 OK", bad)]);
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        assert!(discover_graph(&remote, "urn:item").is_err());
        let (base, _) = recording_server_with_replies(None, vec![("200 OK", bad)]);
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        assert!(resolve_name(&remote, "Target", None).is_err());
    }
}

// The server is private to this test. Match every query start in the measured
// interval to a successful completion, including empty and negative probes.
fn check_peaks(server: &Server, offset: usize, expected: usize) {
    let log = std::fs::read_to_string(server.dir.join("server.stderr")).unwrap();
    let mut pending = BTreeSet::new();
    let mut peaks = Vec::new();
    for line in log[offset..].lines() {
        let Ok(event) = serde_json::from_str::<Json>(line) else {
            continue;
        };
        if event["endpoint"] != "/query" {
            continue;
        }
        let key = (
            event["server_process_id"].as_u64().unwrap(),
            event["request_id"].as_u64().unwrap(),
        );
        match event["event"].as_str() {
            Some("request_start") => assert!(pending.insert(key)),
            Some("request_complete") => {
                assert!(pending.remove(&key));
                assert_eq!(event["status"], 200);
                let peak = event["request_peak_alloc_bytes"]
                    .as_u64()
                    .expect("missing request allocation telemetry");
                // Allow under twice the observed 35 KB high water mark for probes
                // and a catalog of at most 17 short IRIs.
                assert!(
                    (1..=64 * 1024).contains(&peak),
                    "request {key:?} peaked at {peak}"
                );
                peaks.push(peak);
            }
            _ => {}
        }
    }
    assert!(pending.is_empty());
    assert_eq!(peaks.len(), expected);
    eprintln!("blocker request peaks (bytes): {peaks:?}");
}

#[test]
#[ignore = "requires quipu-server with request allocation telemetry"]
fn blocker_lookup_peak() {
    let bin = std::env::var("SEEDS_TEST_QUIPU_SERVER").unwrap_or_else(|_| "quipu-server".into());
    let server = quipu_server_config(&bin, None);
    let remote = RemoteBackend::connect(&server.base, "urn:project", None, None, &[]).unwrap();
    let label = vocab::RDFS_LABEL;
    update(
        &remote,
        &format!(
            r#"INSERT DATA {{
        <urn:root> <{label}> "Root" . <urn:mixed> <urn:p> 1 .
        <urn:a> <{label}> "Duplicate" .
        GRAPH <urn:target> {{
            <urn:item> <{label}> "Target" . <urn:mixed> <urn:p> 2 .
            <urn:b> <{label}> "Duplicate" .
        }}
    }}"#
        ),
    );
    // Initialize the server's query machinery before measuring steady state.
    remote
        .blocker_query("ASK { <urn:root> ?p ?o }", None, None)
        .unwrap();
    let offset = || {
        std::fs::metadata(server.dir.join("server.stderr"))
            .unwrap()
            .len() as usize
    };
    for n in [0, 8] {
        for g in 0..n {
            let facts = (0..128)
                .map(|i| format!(r#"<urn:noise:{g}:{i}> <{label}> "Noise{i}" . "#))
                .collect::<String>();
            update(
                &remote,
                &format!("INSERT DATA {{ GRAPH <urn:noise:{g}> {{ {facts} }} }}"),
            );
        }
        let start = offset();
        assert_eq!(resolve_name(&remote, "Target", None).unwrap(), "urn:item");
        assert_eq!(
            discover_graph(&remote, "urn:item").unwrap().as_deref(),
            Some("urn:target")
        );
        assert_eq!(
            resolve_name(&remote, "Duplicate", Some("urn:target")).unwrap(),
            "urn:b"
        );
        assert_eq!(resolve_name(&remote, "Root", None).unwrap(), "urn:root");
        assert_eq!(discover_graph(&remote, "urn:root").unwrap(), None);
        assert!(discover_graph(&remote, "urn:missing").is_err());
        assert!(resolve_name(&remote, "Missing", None).is_err());
        check_peaks(&server, start, 6 * (n + 3) + 1);
        assert!(discover_graph(&remote, "urn:mixed").is_err());
        assert!(resolve_name(&remote, "Duplicate", None).is_err());
    }
    let graphs = (0..8)
        .map(|i| format!("GRAPH <urn:extra:{i}> {{ <urn:x> <urn:p> 1 }} "))
        .collect::<String>();
    update(&remote, &format!("INSERT DATA {{ {graphs} }}"));
    let start = offset();
    assert!(resolve_name(&remote, "Target", None).is_err());
    assert!(discover_graph(&remote, "urn:item").is_err());
    assert_eq!(
        resolve_name(&remote, "Target", Some("urn:target")).unwrap(),
        "urn:item"
    );
    check_peaks(&server, start, 3);
}

fn queries(seen: &Recorded) -> Vec<Json> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(line, _)| line.starts_with("POST /query "))
        .flat_map(|(_, headers)| headers)
        .filter(|(name, _)| name == "test-body")
        .map(|(_, body)| serde_json::from_str(body).unwrap())
        .collect()
}

#[test]
fn single_store_keeps_catalog_root_and_named_probes() {
    let (base, seen) = recording_server_with_replies(
        None,
        vec![
            (
                "200 OK",
                r#"{"results":{"bindings":[{"graph":{"type":"uri","value":"urn:target"}}]}}"#,
            ),
            ("200 OK", r#"{"results":{"bindings":[]}}"#),
            (
                "200 OK",
                r#"{"results":{"bindings":[{"node":{"type":"uri","value":"urn:item"}}]}}"#,
            ),
        ],
    );
    let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
    assert_eq!(resolve_name(&remote, "Target", None).unwrap(), "urn:item");
    let lookup = r#"SELECT ?node WHERE { ?node <http://www.w3.org/2000/01/rdf-schema#label> "Target" } LIMIT 2"#;
    assert_eq!(
        queries(&seen),
        vec![
            json!({"query":"SELECT ?graph WHERE { GRAPH ?graph {} } LIMIT 17"}),
            json!({"query":lookup}),
            json!({"query":lookup,"graph":"urn:target"}),
        ]
    );
}

#[cfg(unix)]
#[test]
fn split_lookup_requires_a_graph_and_never_falls_back() {
    let (base, seen) = recording_server_with_replies(
        None,
        vec![
            (
                "200 OK",
                r#"{"results":{"bindings":[{"node":{"type":"uri","value":"urn:a"}}]}}"#,
            ),
            (
                "200 OK",
                r#"{"results":{"bindings":[{"node":{"type":"uri","value":"urn:b"}}]}}"#,
            ),
            (
                "200 OK",
                r#"{"results":{"bindings":[{"node":{"type":"uri","value":"urn:a"}},{"node":{"type":"uri","value":"urn:b"}}]}}"#,
            ),
            ("403 Forbidden", r#"{"error":"denied"}"#),
            ("200 OK", r#"{"boolean":true}"#),
        ],
    );
    let remote = RemoteBackend::connect(&base, "urn:owner", None, None, &[])
        .unwrap()
        .with_owner_snapshots(true)
        .unwrap();
    for err in [
        resolve_name(&remote, "Target", None).unwrap_err(),
        discover_graph(&remote, "urn:a").unwrap_err(),
    ] {
        assert!(err.message.contains("--blocker-graph"));
    }
    assert!(queries(&seen).is_empty());
    let lookup = |graph| resolve_name(&remote, "Target", Some(graph));
    assert_eq!(lookup("urn:owner").unwrap(), "urn:a");
    assert_eq!(lookup("urn:central").unwrap(), "urn:b");
    assert!(lookup("urn:both")
        .unwrap_err()
        .message
        .contains("ambiguous"));
    assert!(lookup("urn:private").unwrap_err().message.contains("403"));
    assert!(remote
        .blocker_query("ASK FROM <urn:other> { ?s ?p ?o }", Some("urn:owner"), None)
        .is_err());
    remote
        .blocker_query("ASK { <urn:a> ?p ?o }", Some("urn:owner"), None)
        .unwrap();
    let bodies = queries(&seen);
    assert_eq!(bodies.len(), 5);
    for (body, graph) in bodies
        .iter()
        .zip(["owner", "central", "both", "private", "owner"])
    {
        assert!(body.get("graph").is_none());
        assert!(body["query"]
            .as_str()
            .unwrap()
            .contains(&format!("FROM <urn:{graph}>")));
    }
}
