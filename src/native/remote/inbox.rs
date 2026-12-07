//! Bounded recipient mailbox reads. No traversal fallback on incomplete evidence.
use super::*;

type Rows = Vec<BTreeMap<String, Obj>>;
const FACT_CAP: usize = 4096;

fn number(value: Option<&Obj>) -> Option<usize> {
    match value {
        Some(Obj::Int(n)) => usize::try_from(*n).ok(),
        Some(Obj::Str(n)) => n.parse().ok(),
        _ => None,
    }
}

pub(super) fn collect(
    project: &str,
    windows: &[String],
    recipient: &str,
    since: Option<&str>,
    limit: usize,
    mut select: impl FnMut(&str) -> Result<(Rows, bool)>,
) -> Result<crate::message::Inbox> {
    crate::message::validate_inbox(windows, recipient, limit)?;
    if windows
        .iter()
        .any(|w| !crate::message::is_window_of(project, w))
    {
        return Err(SdError::usage("inbox window is outside the project"));
    }
    if windows.is_empty() {
        return Ok(Default::default());
    }
    let values = windows
        .iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|w| format!("<{w}>"))
        .collect::<Vec<_>>()
        .join(" ");
    let dataset = windows
        .iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|w| format!("FROM NAMED <{w}>"))
        .collect::<Vec<_>>()
        .join(" ");
    let s = vocab::SCHEMA;
    let cutoff = since
        .map(|at| {
            format!(
                "FILTER(?sent >= \"{}\"^^<{}>)",
                escape_literal(at),
                vocab::XSD_DATE_TIME
            )
        })
        .unwrap_or_default();
    let pattern = format!("VALUES ?window {{ {values} }} GRAPH ?window {{ ?m a <{s}Message> ; <{s}recipient> <{}> ; <{s}dateSent> ?sent . {cutoff} FILTER NOT EXISTS {{ ?m <{s}dateRead> ?read . FILTER(isLiteral(?read)) }} }}", vocab::principal_iri(recipient));
    let query = format!("SELECT ?n ?window ?m ?p ?o {dataset} WHERE {{ {{ SELECT (COUNT(*) AS ?n) WHERE {{ {{ SELECT DISTINCT ?window ?m WHERE {{ {pattern} }} }} }} }} UNION {{ {{ SELECT DISTINCT ?window ?m ?sent WHERE {{ {pattern} }} ORDER BY ?sent ?m ?window LIMIT {limit} }} GRAPH ?window {{ ?m ?p ?o }} }} }} LIMIT {FACT_CAP}");
    let (rows, truncated) = select(&query)?;
    if truncated || rows.len() >= FACT_CAP {
        return Err(SdError::failed("incomplete inbox fact coverage"));
    }
    let mut total = None;
    let mut groups: BTreeMap<(String, String), Vec<Fact>> = BTreeMap::new();
    for row in rows {
        if row.contains_key("n") {
            if row.len() != 1 || total.is_some() {
                return Err(SdError::failed("ambiguous inbox count"));
            }
            total =
                Some(number(row.get("n")).ok_or_else(|| SdError::failed("invalid inbox count"))?);
            continue;
        }
        match (row.get("window"), row.get("m"), row.get("p"), row.get("o")) {
            (Some(Obj::Iri(w)), Some(Obj::Iri(m)), Some(Obj::Iri(p)), Some(o))
                if windows.contains(w) =>
            {
                groups
                    .entry((w.clone(), m.clone()))
                    .or_default()
                    .push((p.clone(), o.clone()));
            }
            _ => return Err(SdError::failed("invalid inbox fact row")),
        }
    }
    let total = total.ok_or_else(|| SdError::failed("missing inbox count"))?;
    if groups.len() != total.min(limit) {
        return Err(SdError::failed("inbox page disagrees with count"));
    }
    let mut messages = Vec::new();
    let mut ids = BTreeSet::new();
    for ((window, iri), facts) in groups {
        let m = crate::message::Message::from_facts(&facts)
            .ok_or_else(|| SdError::failed("malformed inbox message"))?;
        if crate::message::message_iri(&m.id) != iri
            || m.recipient != recipient
            || m.read_at.is_some()
            || since.is_some_and(|at| crate::message::is_expired(&m, at))
            || !ids.insert(m.id.clone())
        {
            return Err(SdError::failed("inbox message escaped scope or repeated"));
        }
        messages.push((window, m));
    }
    messages.sort_by(|a, b| (&a.1.sent_at, &a.1.id, &a.0).cmp(&(&b.1.sent_at, &b.1.id, &b.0)));
    Ok(crate::message::Inbox { messages, total })
}

impl RemoteBackend {
    /// Binding and payload are read in the same query, including a sentinel
    /// binding row when the payload is missing. Never turn a dangling key into absence.
    pub(super) fn delivery_receipt(
        &self,
        id: &str,
    ) -> Result<Option<(String, crate::message::Message)>> {
        let bg = crate::message::binding_graph(&self.graph);
        let iri = crate::message::message_iri(id);
        let query = format!("SELECT ?window ?p ?o WHERE {{ GRAPH <{bg}> {{ <{iri}> <{}> ?window }} OPTIONAL {{ GRAPH ?window {{ <{iri}> ?p ?o }} }} }} LIMIT 1000", crate::message::binding_predicate());
        let (rows, truncated) = self.select_marked(&query, None)?;
        if truncated || rows.len() >= 1000 {
            return Err(SdError::failed("truncated delivery receipt"));
        }
        if rows.is_empty() {
            return Ok(None);
        }
        let mut window = None;
        let mut facts = Vec::new();
        for row in rows {
            let Some(Obj::Iri(w)) = row.get("window") else {
                return Err(SdError::failed("invalid delivery binding"));
            };
            if !crate::message::is_window_of(&self.graph, w)
                || window.as_ref().is_some_and(|old| old != w)
            {
                return Err(SdError::failed("ambiguous or foreign delivery binding"));
            }
            window = Some(w.clone());
            match (row.get("p"), row.get("o")) {
                (Some(Obj::Iri(p)), Some(o)) => facts.push((p.clone(), o.clone())),
                _ => return Err(SdError::failed("dangling delivery binding")),
            }
        }
        let message = crate::message::Message::from_facts(&facts)
            .filter(|m| m.id == id)
            .ok_or_else(|| SdError::failed("malformed delivery receipt"))?;
        Ok(window.map(|w| (w, message)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{message_id, window_graph, Message};

    fn message() -> Message {
        Message {
            id: message_id(Some("key"), "reader", "2026-11-02T00:00:00Z", "body"),
            recipient: "reader".into(),
            sender: Some("sender".into()),
            sent_at: "2026-11-02T00:00:00Z".into(),
            text: "body".into(),
            kind: "note".into(),
            delivery_key: Some("key".into()),
            about: vec![],
            read_at: None,
        }
    }

    fn rows(window: &str, m: &Message) -> Rows {
        m.facts()
            .into_iter()
            .map(|(p, o)| {
                BTreeMap::from([
                    ("window".into(), Obj::Iri(window.into())),
                    ("m".into(), Obj::Iri(crate::message::message_iri(&m.id))),
                    ("p".into(), Obj::Iri(p)),
                    ("o".into(), o),
                ])
            })
            .collect()
    }

    #[test]
    fn counted_inbox_is_one_bounded_query_and_rejects_partial_evidence() {
        let project = "https://example.org/mail";
        let m = message();
        let w = window_graph(project, &m.sent_at).unwrap();
        for mode in [
            "good",
            "missing-count",
            "short",
            "truncated",
            "foreign",
            "wrong-recipient",
        ] {
            let mut data = rows(&w, &m);
            if mode == "wrong-recipient" {
                let mut other = m.clone();
                other.recipient = "elsewhere".into();
                data = rows(&w, &other);
            }
            if mode == "foreign" {
                data = rows("https://example.org/other/messages/2026-W45", &m);
            }
            if mode == "short" {
                data.clear();
            }
            if mode != "missing-count" {
                data.push(BTreeMap::from([("n".into(), Obj::Int(2))]));
            }
            let mut calls = 0;
            let result = collect(
                project,
                std::slice::from_ref(&w),
                "reader",
                None,
                1,
                |query| {
                    calls += 1;
                    assert!(query.contains("COUNT(*)"));
                    assert!(query.contains("LIMIT 1"));
                    assert!(query.contains("LIMIT 4096"));
                    Ok((data.clone(), mode == "truncated"))
                },
            );
            assert_eq!(calls, 1);
            if mode == "good" {
                let page = result.unwrap();
                assert_eq!(page.total, 2);
                assert_eq!(page.messages, vec![(w.clone(), m.clone())]);
            } else {
                assert!(result.is_err(), "{mode}");
            }
        }
    }

    #[test]
    fn inbox_dataset_limits_graphs_and_preserves_boundary_and_duplicate_checks() {
        let project = "https://example.org/mail";
        let m = message();
        let first = window_graph(project, &m.sent_at).unwrap();
        let second = window_graph(project, "2026-10-31T00:00:00Z").unwrap();
        let windows = vec![first.clone(), second.clone(), first.clone()];
        let cutoff = m.sent_at.as_str();
        let mut data = rows(&first, &m);
        data.push(BTreeMap::from([("n".into(), Obj::Int(1))]));
        let page = collect(project, &windows, "reader", Some(cutoff), 2, |q| {
            assert_eq!(q.matches("FROM NAMED").count(), 2);
            for w in [&first, &second] {
                assert_eq!(q.matches(&format!("FROM NAMED <{w}>")).count(), 1);
            }
            assert!(q.contains(&format!("FILTER(?sent >= \"{cutoff}\"")));
            spargebra::SparqlParser::new().parse_query(q).unwrap();
            Ok((data.clone(), false))
        })
        .unwrap();
        assert_eq!(page.messages, vec![(first.clone(), m.clone())]);
        let mut duplicate = rows(&first, &m);
        duplicate.extend(rows(&second, &m));
        duplicate.push(BTreeMap::from([("n".into(), Obj::Int(2))]));
        assert!(collect(project, &windows, "reader", None, 2, |_| Ok((
            duplicate.clone(),
            false
        )))
        .is_err());
        let older_cutoff = "2026-11-02T00:00:01Z";
        assert!(
            collect(project, &windows, "reader", Some(older_cutoff), 2, |_| Ok(
                (data.clone(), false)
            ))
            .is_err()
        );
    }

    #[test]
    fn inbox_payload_work_is_independent_of_unrelated_graphs() {
        use quipu::{Datum, Op, Store, Value};
        let project = "https://example.org/mail";
        let mut messages = Vec::new();
        for day in ["2026-10-31", "2026-11-02"] {
            for n in 0..5 {
                let mut m = message();
                m.sent_at = format!("{day}T00:00:0{n}Z");
                m.id = message_id(None, "reader", &m.sent_at, &m.text);
                messages.push(m);
            }
        }
        let m = &messages[5];
        let windows: Vec<_> = messages
            .iter()
            .map(|m| window_graph(project, &m.sent_at).unwrap())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let w = window_graph(project, &m.sent_at).unwrap();
        let mut query = String::new();
        let mut data = rows(&w, &m);
        data.push(BTreeMap::from([("n".into(), Obj::Int(5))]));
        collect(project, &windows, "reader", Some(&m.sent_at), 1, |q| {
            query = q.into();
            Ok((data.clone(), false))
        })
        .unwrap();
        let mut store = Store::open_in_memory().unwrap();
        let mut fixtures: Vec<_> = messages
            .iter()
            .map(|m| {
                (
                    window_graph(project, &m.sent_at).unwrap(),
                    crate::message::message_iri(&m.id),
                    m.facts(),
                )
            })
            .collect();
        fixtures.push((
            "urn:unrelated".into(),
            "urn:noise".into(),
            (0..12000)
                .map(|n| (format!("urn:noise:p{n}"), Obj::Str("noise".into())))
                .collect(),
        ));
        for (graph, iri, facts) in fixtures {
            let graph = store.graph_create(&graph).unwrap();
            let entity = store.intern(&iri).unwrap();
            let facts: Vec<_> = facts
                .into_iter()
                .map(|(p, o)| {
                    let attribute = store.intern(&p).unwrap();
                    let value = match o {
                        Obj::Iri(i) => Value::Ref(store.intern(&i).unwrap()),
                        Obj::Str(s) => Value::Str(s),
                        Obj::Typed { lexical, datatype } => Value::Typed { lexical, datatype },
                        _ => panic!("unexpected fixture value"),
                    };
                    Datum {
                        entity,
                        attribute,
                        value,
                        op: Op::Assert,
                        valid_from: "2026-01-01T00:00:00Z".into(),
                        valid_to: None,
                    }
                })
                .collect();
            store
                .transact_to_graph(&facts, "2026-01-01T00:00:00Z", None, None, graph)
                .unwrap();
        }
        let run = |q: &str| {
            quipu::mcp::tool_query(&store, &json!({"query":q,"execution_profile":true})).unwrap()
        };
        let mut control = query.clone();
        for window in &windows {
            control = control.replace(&format!("FROM NAMED <{window}>"), "");
        }
        let before = run(&control);
        let after = run(&query);
        let sorted = |v: &serde_json::Value| {
            let mut rows: Vec<_> = v["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r.to_string())
                .collect();
            rows.sort();
            rows
        };
        assert_eq!(sorted(&before), sorted(&after));
        let bgp = |v: &serde_json::Value| {
            v["execution_profile"]["operators"]
                .as_array()
                .unwrap()
                .iter()
                .find(|op| op["operator"] == "bgp")
                .unwrap()["output_rows_sum"]
                .as_u64()
                .unwrap()
        };
        eprintln!("inbox BGP rows: {} -> {}", bgp(&before), bgp(&after));
        assert!(bgp(&before) >= 12000);
        assert!(bgp(&after) <= 200);
    }

    #[test]
    fn send_and_ack_have_constant_http_request_counts() {
        use super::super::gateway_tests::server;
        let project = "https://example.org/mail";
        let m = message();
        let w = window_graph(project, &m.sent_at).unwrap();
        let wire: Vec<_> = rows(&w, &m)
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .filter(|(k, _)| k != "m")
                    .map(|(k, v)| {
                        let v = match v {
                            Obj::Iri(value) => json!({"type":"uri","value":value}),
                            Obj::Str(value) => json!({"type":"literal","value":value}),
                            Obj::Typed { lexical, datatype } => {
                                json!({"type":"literal","value":lexical,"datatype":datatype})
                            }
                            _ => panic!("unexpected fixture value"),
                        };
                        (k, v)
                    })
                    .collect::<serde_json::Map<_, _>>()
            })
            .collect();
        let reply = json!({"results":{"bindings":wire}}).to_string();
        for changed in [0, 9] {
            let ack = if changed == 0 {
                r#"{"asserted":0,"retracted":0,"tx":1}"#
            } else {
                r#"{"asserted":9,"retracted":0,"tx":1}"#
            };
            let (base, worker) = server(vec![
                (200, "ok"),
                (200, ack),
                (200, Box::leak(reply.clone().into_boxed_str())),
                (200, r#"{"asserted":1,"retracted":0,"tx":2}"#),
            ]);
            let mut b = RemoteBackend::connect(&base, project, None, None, &[]).unwrap();
            let ctx = Ctx {
                now: m.sent_at.clone(),
                actor: "reader".into(),
                prefix: "test".into(),
                claims: Default::default(),
            };
            let (written, _, window, original) = b.message_deliver(&ctx, &w, &m, "test").unwrap();
            assert_eq!(written, changed > 0);
            assert_eq!(window, w);
            assert_eq!(original, m);
            assert!(b.message_ack(&ctx, &w, &m.id, "reader").unwrap());
            let requests = worker.join().unwrap();
            assert_eq!(requests.len(), 4, "health + two send calls + one ACK");
            assert!(requests[1].starts_with("POST /update "));
            assert!(requests[2].contains("OPTIONAL"));
            let update =
                url::form_urlencoded::parse(requests[3].split_once('\n').unwrap().1.as_bytes())
                    .find(|(k, _)| k == "update")
                    .unwrap()
                    .1
                    .into_owned();
            assert!(update.contains("recipient> <https://seeds.local/principal/reader>"));
            assert!(update.contains("FILTER NOT EXISTS"));
        }
    }
}
