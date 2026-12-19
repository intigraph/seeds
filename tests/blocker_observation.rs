//! Quipu selects its capture mode once per process.
#![cfg(all(unix, feature = "native"))]
// The test re-executes itself so capture mode is chosen in a fresh process.
#![allow(clippy::disallowed_types)]

use quipu::search_outcome::{
    observation::{emit, Call, Surface},
    Operation,
};
use seeds::{backend::Backend, quipu_backend::QuipuBackend};
use std::{os::unix::fs::PermissionsExt, process::Command};

fn check_counts(expected: &[&str], empty_rows: bool) {
    let metrics = quipu::metrics::Metrics::default().render(0, 0, 0, None);
    assert!(metrics
        .lines()
        .any(|line| line == "quipu_search_aggregate_collector_success 1"));
    assert!(!metrics.contains("private_marker"));
    let requests: Vec<_> = metrics
        .lines()
        .filter_map(|line| line.strip_prefix("quipu_search_aggregate_requests_total{"))
        .collect();
    assert_eq!(requests, expected);
    let zeros: Vec<_> = metrics
        .lines()
        .filter_map(|line| line.strip_prefix("quipu_search_aggregate_zero_results_total{"))
        .collect();
    if empty_rows {
        assert_eq!(
            zeros,
            [r#"surface="library",operation="query",kind="empty_rows"} 1"#]
        );
    } else {
        assert!(zeros.is_empty());
    }
}

#[test]
fn blocker_query_counts_once() {
    const CHILD: &str = "SEEDS_BLOCKER_COUNTER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "blocker_query_counts_once", "--nocapture"])
            .env(CHILD, "1")
            .env("QUIPU_SEARCH_COUNTERS_ONLY_ENABLED", "true")
            .env("QUIPU_SEARCH_COUNTERS_ONLY_DIR", dir.path())
            .env_remove("QUIPU_SEARCH_JOURNAL_DIR")
            .status()
            .unwrap();
        assert!(status.success());
        assert!(dir.path().join("counts.sqlite").exists());
        return;
    }

    let backend = QuipuBackend::in_memory("https://example.org/project").unwrap();
    let ask = "ASK { <urn:private_marker> ?p ?o }";
    quipu::query_result(backend.store(), &serde_json::json!({"query":ask})).unwrap();
    check_counts(&[], false);

    // A false ASK still has a boolean answer.
    let answer = backend.blocker_query(ask, None, None).unwrap();
    assert_eq!(answer["boolean"], false);
    assert_eq!(answer["truncated"], false);
    let hits = r#"surface="library",operation="query",outcome="hits"} 1"#;
    check_counts(&[hits], false);

    assert!(backend
        .blocker_query("invalid private_marker", None, None)
        .is_err());
    let error = r#"surface="library",operation="query",outcome="error"} 1"#;
    check_counts(&[error, hits], false);

    // Without result metadata even a successful adapter status is unknown.
    let missing = Call::new(Surface::Http, Operation::Query);
    emit(&missing.finish(Some(200), None).unwrap());
    let unknown = r#"surface="http",operation="query",outcome="unknown"} 1"#;
    check_counts(&[unknown, error, hits], false);

    let rows = backend
        .blocker_query("SELECT ?p WHERE { <urn:private_marker> ?p ?o }", None, None)
        .unwrap();
    assert_eq!(rows["results"]["bindings"], serde_json::json!([]));
    let empty = r#"surface="library",operation="query",outcome="empty"} 1"#;
    check_counts(&[unknown, empty, error, hits], true);

    let adapter = Call::new(Surface::Http, Operation::Query);
    adapter
        .scope(|| backend.blocker_query(ask, None, None))
        .unwrap();
    emit(&adapter.finish(Some(200), None).unwrap());
    let nested = r#"surface="http",operation="query",outcome="hits"} 1"#;
    check_counts(&[nested, unknown, empty, error, hits], true);
}
