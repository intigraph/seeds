//! One item query for current reads and exact pinned views.
use super::*;

pub(super) fn dependency_edges() -> [String; 5] {
    [
        term::blocked_on(),
        term::child_of(),
        term::related_to(),
        term::discovered_from(),
        term::in_haul(),
    ]
}

/// A show response that does not decode is malformed, like any other read.
fn invalid_show(message: &str) -> SdError {
    SdError::failed(message).with_details(json!({"category":"MALFORMED_RESPONSE"}))
}

/// The snapshot and the result of any current vocabulary probes.
struct ShowRead {
    snapshot: Option<Snapshot>,
    legacy: bool,
}

/// Current reads can fall back to a full show. A pinned response must be
/// complete, including when it establishes that the requested item is absent.
fn decode_show(text: &str, probes: bool) -> Result<ShowRead> {
    let mut value: Json =
        serde_json::from_str(text).map_err(|_| invalid_show("invalid show query response"))?;
    let mut facts = [Facts::new(), Facts::new()];
    let truncated = value["truncated"] == true;
    if let Some(rows) = value["results"]["bindings"].as_array_mut() {
        if rows.len() >= ROW_CAP || truncated {
            if !probes {
                return Err(invalid_show("incomplete pinned show"));
            }
            return Ok(ShowRead {
                snapshot: None,
                legacy: false,
            });
        }
        let mut found = Vec::new();
        for row in rows.drain(..) {
            if row.get("probe").is_some() {
                if !probes {
                    return Err(invalid_show("invalid show probe"));
                }
                found.push(row);
            } else {
                let (Some(Obj::Str(g)), Some(Obj::Iri(s)), Some(Obj::Iri(p)), Some(o)) = (
                    term(&row["g"]),
                    term(&row["s"]),
                    term(&row["p"]),
                    term(&row["o"]),
                ) else {
                    return Err(invalid_show("invalid show fact"));
                };
                let graph = match g.as_str() {
                    "0" => &mut facts[0],
                    "1" => &mut facts[1],
                    _ => return Err(invalid_show("invalid show graph")),
                };
                graph.entry(s).or_default().push((p, o));
            }
        }
        *rows = found;
    } else if !probes {
        return Err(invalid_show("invalid show query response"));
    }
    if !probes {
        return Ok(ShowRead {
            snapshot: Some(Snapshot::from_graphs(&facts[0], &facts[1])),
            legacy: false,
        });
    }
    let (main, eph, _) = preflight_value(&value)?;
    let legacy = main || eph;
    let snapshot = (!legacy).then(|| Snapshot::from_graphs(&facts[0], &facts[1]));
    Ok(ShowRead { snapshot, legacy })
}

impl RemoteBackend {
    // Fetch both versions of one-hop neighbours so ephemeral shadowing
    // applies. Live reads include the vocabulary gate in the same query.
    fn show_query(&self, id: &str, current: bool) -> String {
        let probes = if current {
            format!("{{ {} }} UNION ", self.vocabulary_query())
        } else {
            String::new()
        };
        let graphs = self.both_graphs();
        let item = vocab::item_iri(id);
        let family = item_family_query(&graphs, &[&item], true);
        let mut links = Vec::new();
        let mut facts = Vec::new();
        for (index, graph) in graphs.iter().enumerate() {
            for edge in dependency_edges() {
                links.push(format!("{{ GRAPH <{graph}> {{ ?s <{edge}> <{item}> }} }}"));
                links.push(format!("{{ GRAPH <{graph}> {{ <{item}> <{edge}> ?s }} }}"));
            }
            facts.push(format!(
                r#"{{ GRAPH <{graph}> {{ ?s ?p ?o }} BIND("{index}" AS ?g) }}"#
            ));
        }
        let links = links.join(" UNION ");
        let facts = facts.join(" UNION ");
        format!("SELECT ?probe ?g ?s ?p ?o WHERE {{
            {probes}{{ {family} }} UNION {{
                {{ SELECT DISTINCT ?s WHERE {{ {{ {links} }} FILTER(isIRI(?s) && !sameTerm(?s, <{item}>)) }} }}
                {{ {facts} }}
            }}
        }} LIMIT {ROW_CAP}")
    }

    /// Current reads fall back for oversized families. Never infer a clean
    /// vocabulary from missing probe rows.
    ///
    /// A pinned read ([`RemoteBackend::pin_reads`]) keeps the old-vocabulary
    /// gate on current state, as every other pinned read does, and reads the
    /// item as of its pin in one more query.
    pub(in crate::native) fn simple_show(&self, id: &str, label: &str) -> Result<Option<Snapshot>> {
        if self.read_pin.get().is_some() {
            super::super::refuse_old_vocabulary(label, self)?;
            let body = json!({"query": self.show_query(id, false)}).to_string();
            let text = self.post("/query", "application/json", &body, false)?;
            return Ok(decode_show(&text, false)?.snapshot);
        }
        let body = json!({"query": self.show_query(id, true)}).to_string();
        let mut snapshot = None;
        super::super::vocabulary_check(
            label,
            &mut || {
                let text = self.post("/query", "application/json", &body, false)?;
                let read = decode_show(&text, true)?;
                snapshot = read.snapshot;
                Ok(read.legacy)
            },
            &mut std::thread::sleep,
        )?;
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::attest::Signer;

    #[test]
    fn pinned_signed_show_uses_one_current_gate_and_one_exact_read() {
        let present = r#"{"results":{"bindings":[
            {"g":{"type":"literal","value":"0"},"s":{"type":"uri","value":"https://seeds.local/item/test-1"},"p":{"type":"uri","value":"http://www.w3.org/1999/02/22-rdf-syntax-ns#type"},"o":{"type":"uri","value":"https://schema.org/Action"}},
            {"g":{"type":"literal","value":"0"},"s":{"type":"uri","value":"https://seeds.local/item/test-1"},"p":{"type":"uri","value":"https://schema.org/identifier"},"o":{"type":"literal","value":"test-1"}}
        ]}}"#;
        for reply in [
            present,
            r#"{"results":{"bindings":[]}}"#,
            r#"{"results":{"bindings":[]},"truncated":true}"#,
        ] {
            let (base, worker) = gateway_tests::server(vec![
                (200, r#"{"store_id":"urn:uuid:show-fixture"}"#),
                (
                    200,
                    r#"{"results":{"bindings":[{"probe":{"type":"literal","value":"complete"}}]}}"#,
                ),
                (200, reply),
            ]);
            let signer =
                Signer::from_seed([91; 32], "fixture-session", "urn:fixture:issuer").unwrap();
            let mut remote =
                RemoteBackend::prepare(&base, "urn:board", None, Some(signer), &[], None, None)
                    .unwrap();
            remote.pin_reads(42);
            let read = remote.simple_show("test-1", "fixture");
            let requests = worker.join().unwrap();
            assert_eq!(requests.len(), 3);
            assert!(requests[0].starts_with("GET /stats "));
            let query = |index: usize| {
                assert!(requests[index].starts_with("POST /query "));
                serde_json::from_str::<Json>(requests[index].split_once('\n').unwrap().1).unwrap()
            };
            assert!(query(1).get("tx").is_none());
            assert_eq!(query(2)["tx"], 42);
            if reply.contains("truncated") {
                assert!(read.is_err());
                continue;
            }
            let snap = read.unwrap().expect("complete pinned answer");
            let view = crate::engine::view(&snap, "test-1");
            if reply == present {
                assert_eq!(
                    crate::output::show_json(&[view.unwrap()])[0]["id"],
                    "test-1"
                );
            } else {
                assert_eq!(view.err().unwrap().kind, ErrorKind::NotFound);
            }
        }
    }

    #[test]
    fn simple_show_signed_reuses_audience_and_checks_each_query() {
        let (base, worker) = gateway_tests::server(vec![
            (200, r#"{"store_id":"urn:uuid:show-fixture"}"#),
            (200, r#"{"results":{"bindings":[]},"truncated":true}"#),
            (
                200,
                r#"{"results":{"bindings":[{"probe":{"type":"literal","value":"complete"}},{"probe":{"type":"literal","value":"eph_legacy"}}]}}"#,
            ),
            (200, r#"{"results":{"bindings":[]}}"#),
            (403, "denied"),
        ]);
        let show = || {
            let signer =
                Signer::from_seed([91; 32], "fixture-session", "urn:fixture:issuer").unwrap();
            RemoteBackend::prepare(&base, "urn:board", None, Some(signer), &[], None, None)
                .unwrap()
                .simple_show("test-1", "fixture")
        };
        assert!(show().unwrap().is_none());
        assert!(show().unwrap_err().message.contains("old-vocabulary"));
        assert!(show().unwrap_err().message.contains("incomplete"));
        assert!(show().unwrap_err().message.contains("403"));
        let requests = worker.join().unwrap();
        assert!(requests[0].starts_with("GET /stats "));
        assert!(requests[1..].iter().all(|r| r.starts_with("POST /query ")));
    }
}
