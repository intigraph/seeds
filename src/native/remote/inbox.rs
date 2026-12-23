//! Bounded recipient mailbox reads. No traversal fallback on incomplete evidence.
use super::*;

type Rows = Vec<BTreeMap<String, Obj>>;
const FACT_CAP: usize = 4096;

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
    let scope: BTreeSet<_> = windows.iter().collect();
    let dataset = scope
        .iter()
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
    // Drive from one indexed recipient relation. Check read state before
    // expanding dates or type. The inner limit keeps the date join within
    // Quipu's subject bind limit even for an overflowing mailbox. Apply all
    // eligibility tests before it so expired mail cannot crowd out live mail.
    let to = vocab::principal_iri(recipient);
    let pattern = scope
        .iter()
        .map(|w| {
            format!(
                "{{ GRAPH <{w}> {{
                    {{ SELECT DISTINCT ?m WHERE {{
                        ?m <{s}recipient> <{to}> .
                        FILTER NOT EXISTS {{ ?m <{s}dateRead> ?read . FILTER(isLiteral(?read)) }}
                        FILTER EXISTS {{ ?m <{s}dateSent> ?sent ; a <{s}Message> . {cutoff} }}
                    }} LIMIT {FACT_CAP} }}
                    ?m <{s}dateSent> ?sent . {cutoff}
                }} BIND(<{w}> AS ?window) }}"
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ");
    // Share the matching work between the count and page. A sentinel cap
    // prevents a partial match set from becoming an understated total.
    let query = format!(
        "SELECT DISTINCT ?window ?m ?sent {dataset} WHERE {{ {pattern} }} LIMIT {FACT_CAP}"
    );
    let (matches, truncated) = select(&query)?;
    if truncated || matches.len() >= FACT_CAP {
        return Err(SdError::failed("incomplete inbox match coverage"));
    }
    let mut selected = BTreeMap::new();
    for row in matches {
        match (row.get("window"), row.get("m"), row.get("sent")) {
            (Some(Obj::Iri(w)), Some(Obj::Iri(m)), Some(sent))
                if windows.contains(w) && oxiri::Iri::parse(m.as_str()).is_ok() =>
            {
                let sent = match sent {
                    Obj::Str(s) | Obj::Typed { lexical: s, .. } => s.clone(),
                    _ => return Err(SdError::failed("invalid inbox sent time")),
                };
                selected
                    .entry((w.clone(), m.clone()))
                    .and_modify(|old: &mut String| {
                        if sent < *old {
                            *old = sent.clone();
                        }
                    })
                    .or_insert(sent);
            }
            _ => return Err(SdError::failed("invalid inbox match row")),
        }
    }
    let total = selected.len();
    let mut page: Vec<_> = selected.into_iter().collect();
    page.sort_by(|a, b| (&a.1, &a.0 .1, &a.0 .0).cmp(&(&b.1, &b.0 .1, &b.0 .0)));
    page.truncate(limit);
    if page.is_empty() {
        return Ok(crate::message::Inbox {
            messages: vec![],
            total,
        });
    }
    let expected: BTreeSet<_> = page.iter().map(|(key, _)| key.clone()).collect();
    // A VALUES join can evaluate the unconstrained triple pattern first.
    // At most 50 constant subjects need facts, each in its original window.
    let bindings = page
        .iter()
        .map(|((w, m), _)| {
            format!("{{ GRAPH <{w}> {{ <{m}> ?p ?o }} BIND(<{w}> AS ?window) BIND(<{m}> AS ?m) }}")
        })
        .collect::<Vec<_>>()
        .join(" UNION ");
    let query =
        format!("SELECT ?window ?m ?p ?o {dataset} WHERE {{ {bindings} }} LIMIT {FACT_CAP}");
    let (rows, truncated) = select(&query)?;
    if truncated || rows.len() >= FACT_CAP {
        return Err(SdError::failed("incomplete inbox fact coverage"));
    }
    let mut groups: BTreeMap<(String, String), Vec<Fact>> = BTreeMap::new();
    for row in rows {
        match (row.get("window"), row.get("m"), row.get("p"), row.get("o")) {
            (Some(Obj::Iri(w)), Some(Obj::Iri(m)), Some(Obj::Iri(p)), Some(o))
                if expected.contains(&(w.clone(), m.clone())) =>
            {
                groups
                    .entry((w.clone(), m.clone()))
                    .or_default()
                    .push((p.clone(), o.clone()));
            }
            _ => return Err(SdError::failed("invalid inbox fact row")),
        }
    }
    if groups.len() != expected.len() {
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
    /// Read the binding and the attempted window together. A retry may be
    /// bound to an earlier window, which must be named explicitly too.
    pub(super) fn delivery_receipt(
        &self,
        id: &str,
        attempted: &str,
    ) -> Result<Option<(String, crate::message::Message)>> {
        let bg = crate::message::binding_graph(&self.graph);
        let iri = crate::message::message_iri(id);
        let read = |window: &str| {
            let query = format!("SELECT ?window ?p ?o WHERE {{ GRAPH <{bg}> {{ <{iri}> <{}> ?window }} OPTIONAL {{ GRAPH <{window}> {{ <{iri}> ?p ?o }} }} }} LIMIT 1000", crate::message::binding_predicate());
            let (rows, truncated) = self.select_marked(&query, None)?;
            if truncated || rows.len() >= 1000 {
                return Err(SdError::failed("truncated delivery receipt"));
            }
            Ok(rows)
        };
        let rows = read(attempted)?;
        // Follow at most one intact binding. Read it again with the original
        // payload so a changed or dangling binding cannot confirm delivery.
        let (window, rows) = match rows.as_slice() {
            [] => return Ok(None),
            [row] if row.len() == 1 => match row.get("window") {
                Some(Obj::Iri(w))
                    if w != attempted && crate::message::is_window_of(&self.graph, w) =>
                {
                    (w.clone(), read(w)?)
                }
                _ => return Err(SdError::failed("invalid or dangling delivery binding")),
            },
            _ => (attempted.to_owned(), rows),
        };
        let mut facts = Vec::new();
        for row in rows {
            let Some(Obj::Iri(w)) = row.get("window") else {
                return Err(SdError::failed("invalid delivery binding"));
            };
            if w != &window {
                return Err(SdError::failed("ambiguous or foreign delivery binding"));
            }
            match (row.get("p"), row.get("o")) {
                (Some(Obj::Iri(p)), Some(o)) => facts.push((p.clone(), o.clone())),
                _ => return Err(SdError::failed("dangling delivery binding")),
            }
        }
        let message = crate::message::Message::from_facts(&facts)
            .filter(|m| m.id == id)
            .ok_or_else(|| SdError::failed("malformed delivery receipt"))?;
        Ok(Some((window, message)))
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
    fn counted_inbox_shares_matching_and_binds_payload_subjects() {
        let project = "https://example.org/mail";
        let m = message();
        let w = window_graph(project, &m.sent_at).unwrap();
        let mut later = m.clone();
        later.id = "later".into();
        later.sent_at = "2026-11-03T00:00:00Z".into();
        for mode in [
            "good",
            "empty",
            "short",
            "truncated-match",
            "truncated-facts",
            "foreign",
            "wrong-recipient",
            "cap",
        ] {
            let mut calls = 0;
            let result = collect(
                project,
                std::slice::from_ref(&w),
                "reader",
                None,
                1,
                |query| {
                    calls += 1;
                    assert!(query.contains("LIMIT 4096"));
                    spargebra::SparqlParser::new().parse_query(query).unwrap();
                    if calls == 1 {
                        assert_eq!(query.matches("recipient>").count(), 1);
                        let mut matched: Rows = [&later, &m]
                            .into_iter()
                            .map(|msg| {
                                BTreeMap::from([
                                    ("window".into(), Obj::Iri(w.clone())),
                                    ("m".into(), Obj::Iri(crate::message::message_iri(&msg.id))),
                                    ("sent".into(), Obj::Str(msg.sent_at.clone())),
                                ])
                            })
                            .collect();
                        if mode == "empty" {
                            matched.clear();
                        }
                        if mode == "cap" {
                            matched = vec![matched[0].clone(); FACT_CAP];
                        }
                        return Ok((matched, mode == "truncated-match"));
                    }
                    assert!(query.contains(&format!(
                        "GRAPH <{w}> {{ <{}> ?p ?o",
                        crate::message::message_iri(&m.id)
                    )));
                    assert!(query.contains(&crate::message::message_iri(&m.id)));
                    assert!(!query.contains(&crate::message::message_iri(&later.id)));
                    assert!(!query.contains("recipient>"));
                    let mut data = rows(&w, &m);
                    if mode == "short" {
                        data.clear();
                    }
                    if mode == "foreign" {
                        data = rows("https://example.org/other/messages/2026-W45", &m);
                    }
                    if mode == "wrong-recipient" {
                        let mut other = m.clone();
                        other.recipient = "elsewhere".into();
                        data = rows(&w, &other);
                    }
                    Ok((data, mode == "truncated-facts"))
                },
            );
            assert_eq!(
                calls,
                if matches!(mode, "empty" | "truncated-match" | "cap") {
                    1
                } else {
                    2
                }
            );
            if mode == "good" {
                let page = result.unwrap();
                assert_eq!(page.total, 2);
                assert_eq!(page.messages, vec![(w.clone(), m.clone())]);
            } else if mode == "empty" {
                assert_eq!(result.unwrap().total, 0);
            } else {
                assert!(result.is_err(), "{mode}");
            }
        }
    }

    #[test]
    fn inbox_dataset_limits_graphs_and_preserves_boundary_checks() {
        let project = "https://example.org/mail";
        let m = message();
        let first = window_graph(project, &m.sent_at).unwrap();
        let second = window_graph(project, "2026-10-31T00:00:00Z").unwrap();
        let windows = vec![first.clone(), second.clone(), first.clone()];
        for cutoff in [m.sent_at.as_str(), "2026-11-02T00:00:01Z"] {
            let mut calls = 0;
            let result = collect(project, &windows, "reader", Some(cutoff), 2, |q| {
                calls += 1;
                assert_eq!(q.matches("FROM NAMED").count(), 2);
                for w in [&first, &second] {
                    assert_eq!(q.matches(&format!("FROM NAMED <{w}>")).count(), 1);
                }
                spargebra::SparqlParser::new().parse_query(q).unwrap();
                if calls == 1 {
                    assert!(q.contains(&format!("FILTER(?sent >= \"{cutoff}\"")));
                    Ok((
                        vec![BTreeMap::from([
                            ("window".into(), Obj::Iri(first.clone())),
                            ("m".into(), Obj::Iri(crate::message::message_iri(&m.id))),
                            ("sent".into(), Obj::Str(m.sent_at.clone())),
                        ])],
                        false,
                    ))
                } else {
                    Ok((rows(&first, &m), false))
                }
            });
            if cutoff == m.sent_at {
                assert_eq!(result.unwrap().messages, vec![(first.clone(), m.clone())]);
            } else {
                assert!(result.is_err());
            }
        }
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
        let mut work = 0;
        let page = collect(project, &windows, "reader", Some(&m.sent_at), 1, |q| {
            assert_eq!(q.matches("FROM NAMED").count(), 2);
            let response =
                quipu::mcp::tool_query(&store, &json!({"query":q,"execution_profile":true}))
                    .unwrap();
            let operators = response["execution_profile"]["operators"]
                .as_array()
                .unwrap();
            work += operators
                .iter()
                .filter(|op| op["operator"] == "bgp")
                .map(|op| op["output_rows_sum"].as_u64().unwrap())
                .sum::<u64>();
            let rows = response["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    row.as_object()
                        .unwrap()
                        .iter()
                        .map(|(k, v)| {
                            let obj = term(v).unwrap_or_else(|| {
                                if let (Some(lexical), Some(datatype)) =
                                    (v["value"].as_str(), v["datatype"].as_str())
                                {
                                    return Obj::Typed {
                                        lexical: lexical.into(),
                                        datatype: datatype.into(),
                                    };
                                }
                                let value = v
                                    .as_str()
                                    .expect("fixture string or typed literal")
                                    .to_string();
                                if value.starts_with("http://") || value.starts_with("https://") {
                                    Obj::Iri(value)
                                } else {
                                    Obj::Str(value)
                                }
                            });
                            (k.clone(), obj)
                        })
                        .collect()
                })
                .collect();
            Ok((rows, response["truncated"].as_bool().unwrap_or(false)))
        })
        .unwrap();
        assert_eq!(page.total, 5);
        assert_eq!(page.messages, vec![(w.clone(), m.clone())]);
        eprintln!("inbox BGP rows across both queries: {work}");
        assert!(work <= 200);
        // Equal identifiers in different windows remain an ambiguity.
        let mut other = m.clone();
        other.sent_at = "2026-10-31T00:00:00Z".into();
        let other_window = window_graph(project, &other.sent_at).unwrap();
        let matches: Rows = [(&w, m), (&other_window, &other)]
            .into_iter()
            .map(|(w, m)| {
                BTreeMap::from([
                    ("window".into(), Obj::Iri(w.clone())),
                    ("m".into(), Obj::Iri(crate::message::message_iri(&m.id))),
                    ("sent".into(), Obj::Str(m.sent_at.clone())),
                ])
            })
            .collect();
        let mut calls = 0;
        assert!(collect(project, &windows, "reader", None, 2, |_| {
            calls += 1;
            if calls == 1 {
                return Ok((matches.clone(), false));
            }
            let mut facts = rows(&w, m);
            facts.extend(rows(&other_window, &other));
            Ok((facts, false))
        })
        .is_err());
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
            assert!(requests[2].contains(&format!("GRAPH <{w}>")));
            assert!(!requests[2].contains("GRAPH ?window"));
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
