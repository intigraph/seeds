//! The empty ephemeral graph is registered with its project, so a client that
//! follows both graphs of a new project is never told "unknown graph".
use super::*;
use std::sync::{Arc, Mutex};

const GRAPH: &str = "urn:fixture:fresh-project";
const OK: (&str, &str) = ("200 OK", "{}");

fn connect(base: &str) -> RemoteBackend {
    RemoteBackend::connect(base, GRAPH, None, None, &[]).unwrap()
}

/// The graphs a client asked `/graph/create` for, in order.
fn asked(seen: &Recorded) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(first, _)| first.starts_with("POST /graph/create "))
        .map(|(_, headers)| {
            let body = &headers.iter().find(|(k, _)| k == "test-body").unwrap().1;
            serde_json::from_str::<Json>(body).unwrap()["graph"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

fn family() -> [String; 3] {
    [
        GRAPH.to_owned(),
        provenance_graph(GRAPH),
        vocab::ephemeral_graph(GRAPH),
    ]
}

#[test]
fn a_shared_write_registers_the_empty_sibling_once() {
    let (base, seen) = recording_server_with_replies(None, vec![OK, OK, OK]);
    let mut remote = connect(&base);
    remote.register_graph(false).unwrap();
    remote.register_graph(false).unwrap();
    remote.register_graph(true).unwrap();
    assert_eq!(asked(&seen), family());
}

#[test]
fn only_a_permission_refusal_of_the_unused_sibling_is_survivable() {
    for status in ["401 Unauthorized", "403 Forbidden"] {
        let no = (status, "no");
        let (base, seen) = recording_server_with_replies(None, vec![OK, OK, no, no]);
        let mut remote = connect(&base);
        remote.register_graph(false).unwrap();
        // The refusal is not remembered as success: a write that needs the
        // graph asks again and reports the refusal.
        let error = remote.register_graph(true).unwrap_err();
        assert!(error.message.contains(&status[..3]), "{error:?}");
        assert!(asked(&seen).len() > 3);
    }
    for status in [
        "400 Bad Request",
        "404 Not Found",
        "409 Conflict",
        "500 Internal Server Error",
        "503 Service Unavailable",
    ] {
        let (base, _) = recording_server_with_replies(None, vec![OK, OK, (status, "no")]);
        let error = connect(&base).register_graph(false).unwrap_err();
        assert!(error.message.contains(&status[..3]), "{error:?}");
    }
}

#[test]
fn a_refused_project_graph_still_stops_the_write() {
    for status in ["401 Unauthorized", "403 Forbidden", "404 Not Found"] {
        for before in [vec![], vec![OK]] {
            let asked_before = before.len();
            let replies = [before, vec![(status, "no")]].concat();
            let (base, seen) = recording_server_with_replies(None, replies);
            assert!(connect(&base).register_graph(false).is_err());
            assert_eq!(asked(&seen), family()[..=asked_before]);
        }
    }
}

/// How many graphs a shared write creates when `/graphs` answers `listing`.
fn creates_after(listing: (&'static str, String)) -> usize {
    let creates = Arc::new(Mutex::new(0));
    let count = Arc::clone(&creates);
    let (base, _) = scripted_requests(move |_, first| {
        if first.starts_with("GET /graphs ") {
            return (listing.0, String::new(), listing.1.clone());
        }
        if first.starts_with("POST /graph/create ") {
            *count.lock().unwrap() += 1;
        }
        ("200 OK", String::new(), "{}".into())
    });
    connect(&base).register_graph(false).unwrap();
    let n = *creates.lock().unwrap();
    n
}

#[test]
fn only_a_listing_without_the_sibling_proves_it_missing() {
    let listing = |graphs: &[String]| {
        let rows: Vec<Json> = graphs.iter().map(|g| json!({"iri": g})).collect();
        ("200 OK", json!({"graphs": rows}).to_string())
    };
    let all = family();
    assert_eq!(creates_after(listing(&all)), 0);
    assert_eq!(creates_after(listing(&all[..2])), 1);
    // No usable listing: only the graphs the write needs, as before.
    assert_eq!(creates_after(("404 Not Found", "no".into())), 2);
    assert_eq!(creates_after(("200 OK", "not json".into())), 2);
}

/// Quipu's change feed for one graph: the status and the body.
fn feed(base: &str, graph: &str) -> (u16, Json) {
    let answer = ureq::get(&format!("{base}/changes"))
        .query("graph", graph)
        .query("since", "0")
        .call();
    match answer {
        Ok(r) => (
            r.status(),
            serde_json::from_reader(r.into_reader()).unwrap(),
        ),
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap();
            (code, serde_json::from_str(&body).unwrap())
        }
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn a_new_projects_two_change_feeds_answer_after_its_first_shared_write() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
        return;
    };
    let eph = vocab::ephemeral_graph(GRAPH);
    let titled = |title: &str, ephemeral| crate::engine::CreateReq {
        title: title.into(),
        ephemeral,
        ..Default::default()
    };
    let titles = |remote: &RemoteBackend| -> Vec<String> {
        let snap = remote.snapshot(None).unwrap();
        snap.seeds.values().map(|s| s.title.clone()).collect()
    };
    let mut remote = connect(&server.base);
    // A project with only its main graph.
    remote.create_graph(GRAPH).unwrap();
    let (code, body) = feed(&server.base, &eph);
    assert_eq!(code, 400);
    assert!(body.to_string().contains("unknown graph"), "{body}");

    let (shared, _) =
        crate::engine::create(&mut remote, &ctx83l(), &titled("shared", false)).unwrap();
    assert!(!shared.ephemeral);
    assert_eq!(titles(&connect(&server.base)), ["shared"]);
    let (code, body) = feed(&server.base, &eph);
    assert_eq!((code, &body["records"]), (200, &json!([])), "{body}");
    // A graph nobody registered is still refused, not read as empty.
    assert_eq!(feed(&server.base, "urn:fixture:other-project").0, 400);

    // The first ephemeral seed lands in the registered graph, exactly once.
    let mut later = connect(&server.base);
    let before = seeds_requests(&server.base, "/graph/create");
    let (temporary, _) =
        crate::engine::create(&mut later, &ctx83l(), &titled("temporary", true)).unwrap();
    // A later shared write keeps it.
    crate::engine::create(&mut later, &ctx83l(), &titled("second", false)).unwrap();
    assert_eq!(seeds_requests(&server.base, "/graph/create"), before);
    let mut all = titles(&connect(&server.base));
    all.sort();
    assert_eq!(all, ["second", "shared", "temporary"]);
    let snap = connect(&server.base).snapshot(None).unwrap();
    assert!(snap.seeds[&temporary.id].ephemeral);
    let (code, body) = feed(&server.base, &eph);
    assert_eq!(code, 200);
    assert!(!body["records"].as_array().unwrap().is_empty());
}
