//! Message reads against a real embedded quipu store: the generated SPARQL is
//! run and profiled, not only inspected as text.
use super::*;
use crate::message::{message_iri, window_graph, Message};
use quipu::{Datum, Op, Store, Value};

type Rows = Vec<BTreeMap<String, Obj>>;

pub(super) const PROJECT: &str = "https://example.org/mail";

pub(super) fn message(recipient: &str, n: usize, read: bool) -> Message {
    let sent_at = format!(
        "2026-11-02T{:02}:{:02}:{:02}Z",
        n / 3600 % 24,
        n / 60 % 60,
        n % 60
    );
    let text = format!("message {recipient} {n}");
    let mut m = Message {
        id: crate::message::message_id(None, recipient, &sent_at, &text),
        recipient: recipient.into(),
        sender: Some("sender".into()),
        sent_at,
        text,
        kind: "note".into(),
        delivery_key: None,
        about: Vec::new(),
        read_at: None,
    };
    if read {
        m.read_at = Some("2026-11-03T00:00:00Z".into());
    }
    m
}

pub(super) fn store_with(messages: &[Message]) -> Store {
    let mut store = Store::open_in_memory().unwrap();
    let mut by_window: BTreeMap<String, Vec<&Message>> = BTreeMap::new();
    for m in messages {
        by_window
            .entry(window_graph(PROJECT, &m.sent_at).unwrap())
            .or_default()
            .push(m);
    }
    for (window, ms) in by_window {
        let graph = store.graph_create(&window).unwrap();
        let mut data = Vec::new();
        for m in ms {
            let entity = store.intern(&message_iri(&m.id)).unwrap();
            for (p, o) in m.facts() {
                let attribute = store.intern(&p).unwrap();
                let value = match o {
                    Obj::Iri(i) => Value::Ref(store.intern(&i).unwrap()),
                    Obj::Str(s) => Value::Str(s),
                    Obj::Typed { lexical, datatype } => Value::Typed { lexical, datatype },
                    other => panic!("unexpected fixture value {other:?}"),
                };
                data.push(Datum {
                    entity,
                    attribute,
                    value,
                    op: Op::Assert,
                    valid_from: "2026-01-01T00:00:00Z".into(),
                    valid_to: None,
                });
            }
        }
        store
            .transact_to_graph(&data, "2026-01-01T00:00:00Z", None, None, graph)
            .unwrap();
    }
    store
}

/// One profiled query: the rows, and the rows every BGP operator produced.
pub(super) fn select(store: &Store, q: &str) -> (Rows, bool, u64) {
    let response =
        quipu::mcp::tool_query(store, &json!({"query": q, "execution_profile": true})).unwrap();
    let work = response["execution_profile"]["operators"]
        .as_array()
        .map(|ops| {
            ops.iter()
                .filter(|op| op["operator"] == "bgp")
                .filter_map(|op| op["output_rows_sum"].as_u64())
                .sum()
        })
        .unwrap_or(0);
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
                        let value = v.as_str().expect("string or typed literal").to_string();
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
    (rows, response["truncated"].as_bool().unwrap_or(false), work)
}

#[test]
fn many_read_and_few_unread_returns_exactly_the_unread_in_two_reads() {
    let mut all = Vec::new();
    for n in 0..3000 {
        all.push(message("reader", n, true));
        all.push(message("other", n, n % 2 == 0));
    }
    let unread: Vec<_> = (3000..3003).map(|n| message("reader", n, false)).collect();
    all.extend(unread.iter().cloned());
    let store = store_with(&all);
    let windows = vec![window_graph(PROJECT, "2026-11-02T00:00:00Z").unwrap()];
    let recipient = format!(
        "?m <{}recipient> <{}>",
        vocab::SCHEMA,
        vocab::principal_iri("reader")
    );
    let mut queries = Vec::new();
    let listing = message_listing::collect_unread(
        &windows,
        Some("reader"),
        Some("2026-11-01T00:00:00Z"),
        |q| {
            let (rows, truncated, work) = select(&store, q);
            queries.push((q.to_string(), rows.len(), work));
            Ok((rows, truncated))
        },
    )
    .unwrap();
    for (q, rows, work) in &queries {
        eprintln!("rows={rows} bgp_rows={work}: {q}");
    }
    let mut want = unread.clone();
    want.sort_by(|a, b| (&a.sent_at, &a.id).cmp(&(&b.sent_at, &b.id)));
    assert_eq!(listing.messages, want);
    assert!(listing.warnings.is_empty());
    // One subject read, bound to the recipient, unread and the cutoff, under a
    // LIMIT; one fact read for the three selected subjects.
    assert_eq!(queries.len(), 2, "{queries:?}");
    let subject = &queries[0].0;
    assert!(subject.contains(&recipient), "{subject}");
    assert!(subject.contains("FILTER NOT EXISTS"), "{subject}");
    assert!(subject.contains("FILTER(?sent >="), "{subject}");
    assert!(subject.contains(" LIMIT "), "{subject}");
    assert_eq!(queries[0].1, 3);
    assert!(queries[1].0.contains(" LIMIT "), "{}", queries[1].0);
    // The read listing still returns every message, read or not.
    let everything = message_listing::collect(&windows, Some("reader"), None, |q| {
        let (rows, truncated, _) = select(&store, q);
        Ok((rows, truncated))
    })
    .unwrap();
    assert_eq!(everything.messages.len(), 3003);
}

#[test]
fn inbox_work_in_a_shared_window() {
    let unread: Vec<_> = (1..=3).map(|n| message("reader", n, false)).collect();
    let window = window_graph(PROJECT, &unread[0].sent_at).unwrap();
    for noise in [0, 5000] {
        let mut all = unread.clone();
        all.push(message("reader", 0, true));
        all.extend((0..noise).map(|n| message("other", n, n % 2 == 0)));
        let store = store_with(&all);
        let mut work = Vec::new();
        let page = inbox::collect(
            PROJECT,
            std::slice::from_ref(&window),
            "reader",
            Some("2026-11-01T00:00:00Z"),
            2,
            |q| {
                let (rows, truncated, bgp) = select(&store, q);
                work.push(bgp);
                Ok((rows, truncated))
            },
        )
        .unwrap();
        eprintln!("noise={noise} work={work:?}");
        assert_eq!(work.len(), 2);
        assert!(work.iter().all(|n| (1..=32).contains(n)), "{work:?}");
        assert_eq!(page.total, 3);
        assert_eq!(
            page.messages,
            vec![
                (window.clone(), unread[0].clone()),
                (window.clone(), unread[1].clone())
            ]
        );
    }
}
