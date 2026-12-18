//! A current, isolated item can be shown from one consistent query response.
use super::*;

pub(super) fn dependency_edges() -> [String; 4] {
    [
        term::blocked_on(),
        term::child_of(),
        term::related_to(),
        term::discovered_from(),
    ]
}

/// A show response that does not decode is malformed, like any other read.
fn invalid_show(message: &str) -> SdError {
    SdError::failed(message).with_details(json!({"category":"MALFORMED_RESPONSE"}))
}

impl RemoteBackend {
    fn show_query(&self, id: &str) -> String {
        let graphs = self.both_graphs();
        let item = vocab::item_iri(id);
        let family = item_family_query(&graphs, &[&item], true);
        let probes = self.vocabulary_query();
        let mut incoming = Vec::new();
        for graph in graphs {
            for edge in dependency_edges() {
                incoming.push(format!(
                    "{{ GRAPH <{graph}> {{ ?dependent <{edge}> <{item}> }} }}"
                ));
            }
        }
        let incoming = incoming.join(" UNION ");
        format!(
            "SELECT ?probe ?g ?s ?p ?o ?dependent WHERE {{ \
             {{ {probes} }} UNION {{ {family} }} UNION \
             {{ SELECT ?dependent WHERE {{ {incoming} }} LIMIT 1 }} }} LIMIT {ROW_CAP}"
        )
    }

    /// Fall back to the full show path for archives, linked seeds and large
    /// families. Never infer a clean vocabulary from missing probe rows.
    pub(in crate::native) fn simple_show(&self, id: &str, label: &str) -> Result<Option<Snapshot>> {
        let body = json!({"query": self.show_query(id)}).to_string();
        let mut snapshot = None;
        super::super::vocabulary_check(
            label,
            &mut || {
                let text = self.post("/query", "application/json", &body, false)?;
                let mut value: Json = serde_json::from_str(&text)
                    .map_err(|_| invalid_show("invalid show query response"))?;
                let mut facts = [Facts::new(), Facts::new()];
                let mut linked = false;
                let truncated = value["truncated"] == true;
                if let Some(rows) = value["results"]["bindings"].as_array_mut() {
                    if rows.len() >= ROW_CAP || truncated {
                        return Ok(false);
                    }
                    let mut probes = Vec::new();
                    for row in rows.drain(..) {
                        if row.get("probe").is_some() {
                            probes.push(row);
                        } else if row.get("dependent").is_some() {
                            linked = true;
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
                    *rows = probes;
                }
                let (main, eph, _) = preflight_value(&value)?;
                if !linked && !main && !eph {
                    let snap = Snapshot::from_graphs(&facts[0], &facts[1]);
                    if snap
                        .seeds
                        .get(id)
                        .is_some_and(|seed| seed.dependencies().is_empty())
                    {
                        snapshot = Some(snap);
                    }
                }
                Ok(main || eph)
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
    fn simple_show_signed_reuses_audience_and_checks_each_query() {
        let (base, worker) = gateway_tests::server(vec![
            (200, r#"{"store_id":"urn:uuid:show-fixture"}"#),
            (
                200,
                r#"{"results":{"bindings":[{"probe":{"type":"literal","value":"complete"}},{"dependent":{"type":"uri","value":"urn:other"}}]}}"#,
            ),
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
