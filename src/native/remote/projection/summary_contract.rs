//! `sd stats` and `sd info` over a real served summary. Each step writes the
//! same engine calls to a projected server and to a server without
//! projections, then requires equal answers. It also checks that the summary
//! path was taken, that read requests stay constant as the board grows, and
//! that the summary path is refused on blocker edges, tombstones and
//! duplicate identifiers.
use super::*;
use crate::backend::{Backend, Ctx};
use crate::engine::{self, StatsReq};

const CONFIG: &str = r#"
[quipu.shacl]
validate_on_write=false
[quipu.embedding]
auto_embed=false
[[quipu.projections]]
name="board_items"
key="https://seeds.local/ontology/status"
[[quipu.projections.columns]]
name="identifier"
predicate="https://schema.org/identifier"
[[quipu.projections.columns]]
name="type"
predicate="https://seeds.local/ontology/issueType"
[[quipu.projections.columns]]
name="priority"
predicate="https://seeds.local/ontology/priority"
[[quipu.projections.columns]]
name="assignee"
predicate="https://schema.org/agent"
"#;

const GRAPH: &str = "https://seeds.local/project/summary-contract";

fn ctx() -> Ctx {
    Ctx {
        now: "2026-12-18T12:00:00Z".into(),
        actor: "tester".into(),
        prefix: "s".into(),
        claims: Default::default(),
    }
}

fn every() -> StatsReq {
    StatsReq {
        by_type: true,
        by_priority: true,
        by_assignee: true,
        ..StatsReq::default()
    }
}

/// Seeds read requests per endpoint, from the server's own metrics.
fn requests(base: &str) -> BTreeMap<String, u64> {
    let text = ureq::get(&format!("{base}/metrics"))
        .call()
        .unwrap()
        .into_string()
        .unwrap();
    let mut out = BTreeMap::new();
    for line in text.lines().filter(|l| {
        l.starts_with("quipu_http_client_requests_total{") && l.contains("client=\"seeds\"")
    }) {
        let endpoint = line
            .split("endpoint=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap_or("?")
            .to_string();
        let n = line.rsplit_once(' ').unwrap().1.parse::<u64>().unwrap();
        *out.entry(endpoint).or_insert(0) += n;
    }
    out
}

fn delta(after: &BTreeMap<String, u64>, before: &BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    after
        .iter()
        .map(|(k, v)| (k.clone(), v - before.get(k).copied().unwrap_or(0)))
        .filter(|(_, v)| *v > 0)
        .collect()
}

struct Pair {
    projected: RemoteBackend,
    reference: RemoteBackend,
    base: String,
}

impl Pair {
    fn both(&mut self, f: impl Fn(&mut RemoteBackend)) {
        f(&mut self.projected);
        f(&mut self.reference);
    }

    fn create(&mut self, title: &str, req: engine::CreateReq) -> String {
        let req = engine::CreateReq {
            title: title.into(),
            ..req
        };
        let (a, _) = engine::create(&mut self.projected, &ctx(), &req).unwrap();
        let (b, _) = engine::create(&mut self.reference, &ctx(), &req).unwrap();
        assert_eq!(a.id, b.id, "both servers must hold the same ids");
        a.id
    }

    /// Stats and info agree with the reference server; the summary read cost.
    fn parity(&self, step: &str) -> BTreeMap<String, u64> {
        let before = requests(&self.base);
        let actual = engine::stats(&self.projected, &ctx(), every(), None).unwrap();
        let cost = delta(&requests(&self.base), &before);
        let reference = engine::stats(&self.reference, &ctx(), every(), None).unwrap();
        assert_eq!(actual, reference, "stats parity at {step}");
        assert_eq!(
            self.projected.ledger_issue_count().unwrap().0,
            self.reference.ledger_issue_count().unwrap().0,
            "info parity at {step}"
        );
        cost
    }
}

#[test]
fn stats_and_info_match_sparql_over_a_served_summary() {
    let bin = std::env::var("SEEDS_TEST_PROJECTIONS_SERVER")
        .expect("summary contract requires SEEDS_TEST_PROJECTIONS_SERVER");
    let server = super::super::tests::quipu_server_config(&bin, Some(CONFIG));
    let plain = super::super::tests::quipu_server_config(&bin, None);
    let mut pair = Pair {
        projected: RemoteBackend::connect(&server.base, GRAPH, None, None, &[]).unwrap(),
        reference: RemoteBackend::connect(&plain.base, GRAPH, None, None, &[]).unwrap(),
        base: server.base.clone(),
    };
    pair.both(|b| b.register_graph(true).unwrap());
    let list = pair
        .projected
        .projection_read(json!({"action":"list"}))
        .unwrap()
        .unwrap();
    assert!(
        project::supports_summary(&list).unwrap(),
        "fixture must serve the summary action, never silently use the fallback"
    );

    let blocker = pair.create("blocker", Default::default());
    let blocked = pair.create(
        "blocked",
        engine::CreateReq {
            issue_type: Some("bug".into()),
            priority: Some("1".into()),
            assignee: Some("alice".into()),
            ..Default::default()
        },
    );
    let started = pair.create(
        "started",
        engine::CreateReq {
            issue_type: Some("feature".into()),
            priority: Some("3".into()),
            assignee: Some("bob".into()),
            ..Default::default()
        },
    );
    let done = pair.create("done", Default::default());
    pair.both(|b| {
        engine::update(
            b,
            &ctx(),
            std::slice::from_ref(&started),
            &engine::UpdateReq {
                status: Some("in_progress".into()),
                ..Default::default()
            },
        )
        .unwrap();
        engine::close(b, &ctx(), std::slice::from_ref(&done), None, false).unwrap();
    });

    // No dependency facts: every projected count, ready included, comes from
    // one snapshot.
    let projected = pair.projected.project_stats(&every()).unwrap().unwrap();
    assert_eq!(projected.ready, Some(2));
    for dim in ["type", "priority", "assignee"] {
        assert!(projected.groups.contains_key(dim), "{dim}");
    }
    let cost = pair.parity("no dependencies");
    assert_eq!(cost.get("/projections"), Some(&3), "{cost:?}");

    // An open blocker: ready needs blocker status, which no column holds.
    pair.both(|b| {
        engine::dep_add(b, &ctx(), &blocked, &blocker, "blocks").unwrap();
    });
    let projected = pair.projected.project_stats(&every()).unwrap().unwrap();
    assert_eq!(
        projected.ready, None,
        "ready must not come from an edge test"
    );
    pair.parity("open blocker");

    // A closed blocker leaves the edge; a raw no-edge count would miss it.
    pair.both(|b| {
        engine::close(b, &ctx(), std::slice::from_ref(&blocker), None, false).unwrap();
    });
    let small = pair.parity("closed blocker");
    let stats = engine::stats(&pair.projected, &ctx(), every(), None).unwrap();
    assert_eq!(
        stats.ready, 1,
        "the blocked seed is ready once its blocker closes"
    );

    // Read requests do not grow with the board.
    for n in 0..40 {
        pair.create(
            &format!("bulk {n}"),
            engine::CreateReq {
                priority: Some((n % 5).to_string()),
                ..Default::default()
            },
        );
    }
    assert_eq!(
        pair.parity("bulk"),
        small,
        "request count must not grow with rows"
    );

    // A tombstone keeps status totals projected but breakdowns go to SPARQL.
    pair.both(|b| {
        engine::delete(
            b,
            &ctx(),
            std::slice::from_ref(&done),
            "gone",
            false,
            true,
            false,
        )
        .unwrap();
    });
    let projected = pair.projected.project_stats(&every()).unwrap().unwrap();
    assert!(projected.groups.is_empty());
    pair.parity("tombstone");

    // A duplicate identifier voids the certificate: no projected answer.
    let duplicate = format!(
        "INSERT DATA {{ GRAPH <{GRAPH}> {{ <urn:duplicate> a <{}> ; <{}> \"{blocked}\" ; <{}> \"open\" }} }}",
        term::work_item(),
        term::identifier(),
        term::status()
    );
    pair.projected
        .post(
            "/update",
            "application/x-www-form-urlencoded",
            &format!("update={}", form_encode(&duplicate)),
            true,
        )
        .unwrap();
    assert!(pair.projected.project_stats(&every()).unwrap().is_none());
    assert!(pair
        .projected
        .certified_ledger_issue_count()
        .unwrap()
        .is_none());
    eprintln!("SUMMARY_CONTRACT requests_per_stats={small:?}");
}
