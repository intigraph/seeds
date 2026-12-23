//! One certified snapshot for ledger and board counts. Declaration discovery
//! is per call. Probe facts outside the projection between two tx reads.
use super::*;
use crate::engine::StatsReq;

type Groups = Vec<(String, usize)>;

#[derive(Default, Debug)]
pub(in crate::native::remote) struct ProjectStats {
    pub(super) total: usize,
    pub(super) tx: u64,
    pub(in crate::native::remote) statuses: Groups,
    pub(in crate::native::remote) groups: BTreeMap<&'static str, Groups>,
    pub(in crate::native::remote) ready: Option<usize>,
}

fn column(def: &Json, name: &str, predicate: &str) -> bool {
    let Some(cols) = def["columns"].as_array() else {
        return false;
    };
    let mut matches = cols.iter().filter(|c| c["name"] == name);
    matches
        .next()
        .is_some_and(|c| c["predicate"] == predicate && c["equals"].is_null())
        && matches.next().is_none()
}

pub(super) fn supports_summary(list: &Json) -> Result<bool> {
    if !list["actions"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == "summary"))
    {
        return Ok(false);
    }
    let mut defs = list["declared"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .filter(|d| d["name"] == "board_items");
    Ok(defs.next().is_some_and(|d| {
        d["key"] == term::status() && column(d, "identifier", &term::identifier())
    }) && defs.next().is_none())
}

fn group_key(dim: &str, row: &Json) -> Option<String> {
    let v = row.get("value")?;
    match dim {
        "priority" if v.is_null() => Some("P2".into()),
        "priority" => Some(format!("P{}", u8::try_from(v.as_u64()?).ok()?)),
        "type" if v.is_null() => Some("task".into()),
        "assignee" if v.is_null() => Some("(unassigned)".into()),
        "assignee" if v.is_object() => vocab::principal_name(v["iri"].as_str()?),
        _ if row["plain"] == true => Some(v.as_str()?.to_string()),
        _ => None,
    }
}

fn decode(
    a: &Json,
    graph: &str,
    name: &str,
    dims: &[&'static str],
) -> Result<Option<ProjectStats>> {
    let tx = a["tx"].as_u64().ok_or_else(invalid)?;
    let total = number(&a["total"])?;
    let f = &a["freshness"];
    if a["graph"] != graph
        || a["name"] != name
        || f["snapshot"] != "single"
        || f["maintained"] != "in-write-transaction"
        || f["cached"] != false
        || f["as_of_tx"] != tx
        || number(&a["multi_valued_rows"])? != 0
        || !certificate::clean(a, tx, total, name == "board_items")?
    {
        return Ok(None);
    }
    let mut result = ProjectStats {
        tx,
        total,
        ..Default::default()
    };
    for &dim in dims {
        let d = &a["dimensions"][dim];
        if d["truncated"] != false {
            return Ok(None);
        }
        let rows = d["groups"].as_array().ok_or_else(invalid)?;
        if rows.len() > ROW_CAP {
            return Err(invalid());
        }
        let mut raw = BTreeSet::new();
        let mut groups = BTreeMap::new();
        let mut sum = 0usize;
        for row in rows {
            let n = number(&row["n"])?;
            if n == 0 || !raw.insert(row["value"].to_string()) {
                return Err(invalid());
            }
            sum = sum.checked_add(n).ok_or_else(invalid)?;
            let Some(key) = group_key(dim, row) else {
                return Ok(None);
            };
            *groups.entry(key).or_insert(0usize) += n;
        }
        if sum != total {
            return Err(invalid());
        }
        if dim == "key" {
            result.statuses = groups.into_iter().collect()
        } else {
            result.groups.insert(dim, groups.into_iter().collect());
        }
    }
    let count = |key: &str| {
        result
            .statuses
            .iter()
            .find(|(k, _)| k == key)
            .map_or(0, |(_, v)| *v)
    };
    if number(&a["counts"]["open"])? != count("open") {
        return Err(invalid());
    }
    result.ready = Some(count("open"));
    // Breakdown groups cover all rows. Seeds breakdowns omit tombstones.
    if count("tombstone") != 0 {
        result.groups.clear();
    }
    Ok(Some(result))
}

impl RemoteBackend {
    pub(in crate::native::remote) fn project_stats(
        &self,
        req: &StatsReq,
    ) -> Result<Option<ProjectStats>> {
        let Some(list) = self.projection_read(json!({"action":"list"}))? else {
            return Ok(None);
        };
        if supports_summary(&list)? {
            return self.project_summary(&list, Some(req));
        }
        Ok(self
            .legacy_status_totals(list)?
            .map(|statuses| ProjectStats {
                statuses,
                ..Default::default()
            }))
    }

    pub(super) fn project_summary(
        &self,
        list: &Json,
        stats: Option<&StatsReq>,
    ) -> Result<Option<ProjectStats>> {
        let declared = list["declared"].as_array().ok_or_else(invalid)?;
        let items = declared
            .iter()
            .find(|d| d["name"] == "board_items")
            .ok_or_else(invalid)?;
        let dimensions = |def: &Json| {
            let mut dims = vec!["key"];
            if let Some(req) = stats {
                for (wanted, name, predicate) in [
                    (req.by_type, "type", term::issue_type()),
                    (req.by_priority, "priority", term::priority()),
                    (req.by_assignee, "assignee", term::assigned_to()),
                ] {
                    if wanted && column(def, name, &predicate) {
                        dims.push(name);
                    }
                }
            }
            dims
        };
        let mut dims = dimensions(items);
        let mut name = "board_items";
        // Older deployments keep the breakdown columns on board and
        // identifier on board_items. Both must have the same status key.
        let mut boards = declared.iter().filter(|d| d["name"] == "board");
        if let Some(board) = boards.next().filter(|d| d["key"] == term::status()) {
            let other = dimensions(board);
            if boards.next().is_none() && other.len() > dims.len() {
                name = "board";
                dims = other;
            }
        }
        let mut request = json!({
            "action": "summary", "graph": self.graph, "name": name,
            "dimensions": dims, "max_groups": ROW_CAP,
            "counts": {"open": {"key": ["open"]}},
            "certificate": {"class": term::work_item()}
        });
        if name == "board_items" {
            request["certificate"]["unique"] = json!(["identifier"]);
        }
        let Some(a) = self.projection_read(request)? else {
            return Ok(None);
        };
        let Some(mut result) = decode(&a, &self.graph, name, &dims)? else {
            return Ok(None);
        };
        if self.ephemeral_may_hold_facts()? {
            return Ok(None);
        }
        if stats.is_some() {
            let ask = |pattern: String| -> Result<bool> {
                let query = format!("ASK {{ GRAPH <{}> {{ {pattern} }} }}", self.graph);
                let text = self.post(
                    "/query",
                    "application/json",
                    &json!({"query":query}).to_string(),
                    false,
                )?;
                ask_answer(&self.graph, &text)
            };
            let haul_kind = term::issue_type();
            if ask(format!(
                "{{ ?s <{}> \"ops\" }} UNION {{ ?s <{}> \"ask\" }} UNION {{ ?s <{haul_kind}> \"haul\" }} UNION {{ ?s <{}> \"{}\" }}",
                term::issue_type(),
                term::issue_type(),
                term::lane(),
                crate::model::ICEBOX
            ))? {
                return Ok(None);
            }
            // Even a closed blocker leaves an edge. A mere presence column
            // cannot distinguish it from an open one or compare a deadline.
            if ask(format!(
                "{{ ?s <{}> ?target }} UNION {{ ?s <{}> ?until }} UNION {{ ?s <{}> \"{}\" }}",
                term::blocked_on(),
                term::defer_until(),
                term::label(),
                crate::vocab::DEPLOY_OPERATION
            ))? {
                result.ready = None;
            }
        }
        if name == "board" {
            // The identifier proof doubles as the final watermark.
            return Ok(self
                .certified_status_scope(list, &a, result.tx, result.total)?
                .then_some(result));
        }
        // An empty IN obtains the current watermark without counting the graph.
        let fence = json!({
            "action": "aggregate", "name": "board_items", "graph": self.graph,
            "where": {"key": []}
        });
        let Some(end) = self.projection_read(fence)? else {
            return Ok(None);
        };
        if aggregate(&end)? != (result.tx, 0) {
            return Ok(None);
        }
        Ok(Some(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn answer() -> Json {
        json!({
            "name":"board_items","graph":"urn:project","tx":42,"total":3,"multi_valued_rows":0,
            "freshness":{"as_of_tx":42,"cached":false,"snapshot":"single","maintained":"in-write-transaction"},
            "counts":{"open":3},
            "dimensions":{
                "key":{"truncated":false,"groups":[{"value":"open","plain":true,"n":3}]},
                "priority":{"truncated":false,"groups":[{"value":2,"n":1},{"value":null,"n":2}]}
            },
            "certificate":{"scope":"graph","class":term::work_item(),"tx":42,
                "rows":3,"members":3,"members_without_key":0,"rows_without_class":0,"key_not_plain":0,
                "unique":{"identifier":{"missing":0,"not_plain":0,"duplicated":0}}}
        })
    }
    #[test]
    fn summary_rejects_stale_incomplete_or_ambiguous_counts() {
        let read = |a: &Json| decode(a, "urn:project", "board_items", &["key", "priority"]);
        let valid = read(&answer()).unwrap().unwrap();
        assert_eq!(valid.groups["priority"], vec![("P2".into(), 3)]);
        assert_eq!(valid.ready, Some(3));
        for (path, value) in [
            ("/graph", json!("urn:other")),
            ("/freshness/as_of_tx", json!(41)),
            ("/freshness/cached", json!(true)),
            ("/certificate/tx", json!(41)),
            ("/certificate/unique/identifier/duplicated", json!(1)),
            ("/multi_valued_rows", json!(1)),
            ("/dimensions/key/truncated", json!(true)),
            ("/dimensions/priority/groups/0/value", Json::Null),
            ("/dimensions/key/groups/0/n", json!(4)),
            ("/counts/open", json!(2)),
            ("/dimensions/key/groups/0/plain", json!(false)),
        ] {
            let mut a = answer();
            *a.pointer_mut(path).unwrap() = value;
            assert!(!matches!(read(&a), Ok(Some(_))), "{path}");
        }
    }

    /// A server that answers by route and body, so a whole `stats` call runs
    /// without pinning its request order. Returns every request it saw.
    fn routed(
        summary: Json,
        edges: bool,
    ) -> (
        String,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::thread::JoinHandle<Vec<String>>,
    ) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let list = json!({"actions":["summary"],"declared":[{"name":"board_items","key":term::status(),"columns":[
            {"name":"identifier","predicate":term::identifier()},
            {"name":"type","predicate":term::issue_type()},
            {"name":"priority","predicate":term::priority()},
            {"name":"assignee","predicate":term::assigned_to()}
        ]}]});
        let tx = summary["tx"].clone();
        let worker = std::thread::spawn(move || {
            let mut seen = Vec::new();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while let Some((stream, _)) =
                crate::native::test_tcp::accept_until(&listener, deadline, || {
                    stopped.load(std::sync::atomic::Ordering::SeqCst)
                })
                .unwrap()
            {
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                }
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                let body = String::from_utf8(bytes).unwrap();
                let reply = if first.contains("/projections") {
                    if body.contains("\"list\"") {
                        list.to_string()
                    } else if body.contains("\"summary\"") {
                        summary.to_string()
                    } else {
                        json!({"tx":tx,"total":0,"truncated":false}).to_string()
                    }
                } else if body.contains("ASK") {
                    let edge = body.contains(&term::blocked_on());
                    json!({"boolean": edge && edges}).to_string()
                } else if first.contains("/query")
                    && body.contains("AS ?n")
                    && !body.contains("GROUP BY")
                {
                    json!({"head":{"vars":["n"]},"results":{"bindings":[
                        {"n":{"type":"literal","value":"0"}}]}})
                    .to_string()
                } else if first.contains("/query") {
                    json!({"head":{"vars":[]},"results":{"bindings":[]}}).to_string()
                } else {
                    "ok".to_string()
                };
                seen.push(format!("{first}{body}"));
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
            seen
        });
        (base, stop, worker)
    }

    #[test]
    fn stats_reads_status_type_priority_and_assignee_from_one_summary() {
        let mut summary = answer();
        summary["total"] = json!(4);
        summary["counts"]["open"] = json!(3);
        summary["certificate"]["rows"] = json!(4);
        summary["certificate"]["members"] = json!(4);
        summary["dimensions"] = json!({
            "key":{"truncated":false,"groups":[
                {"value":"open","plain":true,"n":3},{"value":"closed","plain":true,"n":1}]},
            "type":{"truncated":false,"groups":[
                {"value":"bug","plain":true,"n":1},{"value":null,"n":3}]},
            "priority":{"truncated":false,"groups":[{"value":1,"n":1},{"value":null,"n":3}]},
            "assignee":{"truncated":false,"groups":[
                {"value":{"iri":vocab::principal_iri("alice")},"n":1},{"value":null,"n":3}]}
        });
        let req = || StatsReq {
            by_type: true,
            by_priority: true,
            by_assignee: true,
            ..Default::default()
        };
        let ctx = crate::backend::Ctx {
            now: "2026-12-18T12:00:00Z".into(),
            actor: "tester".into(),
            prefix: "s".into(),
            claims: Default::default(),
        };
        for (edges, truncated) in [(false, false), (true, false), (false, true)] {
            let mut summary = summary.clone();
            summary["dimensions"]["assignee"]["truncated"] = json!(truncated);
            let (base, stop, worker) = routed(summary, edges);
            let remote = RemoteBackend::connect(&base, "urn:project", None, None, &[]).unwrap();
            let stats = remote.stats_summary(&ctx, req()).unwrap();
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            let requests = worker.join().unwrap();
            let summaries = requests
                .iter()
                .filter(|r| r.contains("\"summary\""))
                .count();
            assert_eq!(summaries, 1, "one summary read per stats call");
            let grouped = requests
                .iter()
                .filter(|r| r.contains("/query") && r.contains("GROUP BY"))
                .count();
            if truncated {
                // An incomplete answer supplies no counts at all.
                assert_eq!(grouped, 4, "{requests:#?}");
                continue;
            }
            assert_eq!(grouped, 0, "{requests:#?}");
            assert_eq!((stats.total, stats.open, stats.closed), (4, 3, 1));
            assert_eq!(
                stats.breakdowns,
                vec![
                    ("type", vec![("bug".into(), 1), ("task".into(), 3)]),
                    ("priority", vec![("P1".into(), 1), ("P2".into(), 3)]),
                    (
                        "assignee",
                        vec![("(unassigned)".into(), 3), ("alice".into(), 1)]
                    ),
                ]
            );
            // Blocker edges leave ready to the exact dependency query.
            assert_eq!(stats.ready, if edges { 0 } else { 3 });
            let ready_queries = requests
                .iter()
                .filter(|r| {
                    r.contains("/query") && r.contains(&term::defer_until()) && !r.contains("ASK")
                })
                .count();
            assert_eq!(ready_queries, usize::from(edges), "{requests:#?}");
            assert!(requests.len() <= 16, "{}", requests.len());
        }
    }

    #[test]
    fn summary_fences_external_facts_and_retains_dependency_queries() {
        let list = json!({"actions":["summary"],"declared":[{"name":"board_items","key":term::status(),"columns":[
            {"name":"identifier","predicate":term::identifier()},{"name":"priority","predicate":term::priority()}
        ]}]});
        for (tx, edges, split) in [
            (42, false, false),
            (42, true, false),
            (43, false, false),
            (42, true, true),
            (43, false, true),
        ] {
            let mut list = list.clone();
            let mut summary = answer();
            let mut fence = json!({"tx":tx,"total":0,"truncated":false});
            if split {
                let priority = list["declared"][0]["columns"]
                    .as_array_mut()
                    .unwrap()
                    .pop()
                    .unwrap();
                list["declared"].as_array_mut().unwrap().push(json!({
                    "name":"board","key":term::status(),"columns":[priority]
                }));
                summary["name"] = json!("board");
                summary["certificate"]
                    .as_object_mut()
                    .unwrap()
                    .remove("unique");
                fence = answer();
                fence["truncated"] = json!(false);
                fence["tx"] = json!(tx);
                fence["certificate"]["tx"] = json!(tx);
            }
            let replies = vec![
                "ok".into(),
                list.to_string(),
                summary.to_string(),
                json!({"boolean":false}).to_string(),
                json!({"boolean":false}).to_string(),
                json!({"boolean":edges}).to_string(),
                fence.to_string(),
            ];
            let refs = replies
                .into_iter()
                .map(|s| (200, &*Box::leak(s.into_boxed_str())))
                .collect();
            let (base, worker) = super::super::super::gateway_tests::server(refs);
            let remote = RemoteBackend::connect(&base, "urn:project", None, None, &[]).unwrap();
            let result = remote
                .project_stats(&StatsReq {
                    by_priority: true,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(result.is_some(), tx == 42);
            if let Some(s) = result {
                assert_eq!(s.ready, (!edges).then_some(3));
            }
            let requests = worker.join().unwrap();
            assert!(requests[2].contains("summary") && requests[2].contains("priority"));
            assert!(requests[6].contains("board_items"));
            assert_eq!(requests[6].contains("identifier"), split);
        }
    }
}
