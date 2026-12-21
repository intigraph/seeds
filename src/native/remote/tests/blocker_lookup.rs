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
