//! Owner-qualified history on routed projects: one owner, pinned coordinates.
//!
//! A routed project's graphs belong to one physical owner. Its transactions
//! are numbered locally (`local_tx`), so a history pin is the coordinate
//! `{store_id, log_epoch, local_tx}` and never a scalar union position. The
//! owner is the operator's profile; a server only admits it.
//!
//! Admission is explicit and fails closed. The server must answer the
//! owner-qualified transaction log with a `next_cursor` vector that names the
//! profile's owner and epoch. A server without central composed reads answers
//! the legacy shape, so a missing cursor is a refusal, not a fallback.
use super::transport::{body, http_error};
use super::*;
use base64::Engine as _;
use std::time::Duration;

/// Byte bound on quipu's refusal text carried into error details.
const REFUSAL_BYTES: usize = 512;

/// `{query, tx}` with a scalar `tx`: a historical read to pin on the owner.
/// Anything else is a current read (or refused by the composed path).
pub(super) fn historical_input(original: &str) -> Result<Option<(String, u64)>> {
    let input: Value = serde_json::from_str(original).map_err(|_| invalid("query input"))?;
    let Some(object) = input.as_object() else {
        return Ok(None);
    };
    if object.len() != 2 || !object.contains_key("query") {
        return Ok(None);
    }
    let (Some(query), Some(tx)) = (input["query"].as_str(), input.get("tx")) else {
        return Ok(None);
    };
    let tx = tx
        .as_u64()
        .ok_or_else(|| invalid("historical pin must be one owner-local transaction"))?;
    Ok(Some((query.to_string(), tx)))
}

/// The query with an explicit dataset of the profile's graphs it reads.
///
/// Quipu answers a pinned read from one owner only, and a query without an
/// explicit default graph also selects ROOT (another owner), so the dataset
/// is always explicit. It names only the admitted graphs the query reads
/// (each `GRAPH <iri>` adds its graph server-side too), never all of them:
/// a server bounds how many graphs one read may attach.
pub(super) fn owner_dataset_query(query: &str, read_graphs: &[String]) -> Result<String> {
    use spargebra::{algebra::QueryDataset, term::NamedNode, Query, SparqlParser};
    if query.len() > 65536 {
        return Err(invalid("query byte bound"));
    }
    let mut parsed = SparqlParser::new()
        .parse_query(query)
        .map_err(|_| invalid("historical query is not SPARQL"))?;
    // Canonical text: full IRIs, so a graph reference is a literal <iri>.
    let canonical = parsed.to_string();
    let graphs = read_graphs
        .iter()
        .filter(|g| canonical.contains(&format!("<{g}>")))
        .map(|g| NamedNode::new(g.as_str()).map_err(|_| invalid("read graph IRI")))
        .collect::<Result<Vec<_>>>()?;
    let Some(first) = graphs.first().cloned() else {
        return Err(invalid("historical query reads no admitted owner graph"));
    };
    let dataset = match &mut parsed {
        Query::Select { dataset, .. }
        | Query::Construct { dataset, .. }
        | Query::Describe { dataset, .. }
        | Query::Ask { dataset, .. } => dataset,
    };
    if dataset.is_some() {
        return Err(invalid("historical query already names a dataset"));
    }
    *dataset = Some(QueryDataset {
        default: vec![first],
        named: Some(graphs),
    });
    Ok(parsed.to_string())
}

fn refusal_text(response: ureq::Response) -> String {
    let text = body(response).unwrap_or_default();
    let mut end = text.len().min(REFUSAL_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

impl Mode {
    fn coordinate(&self, local_tx: u64) -> Value {
        json!({
            "store_id": self.profile.store_id,
            "log_epoch": self.profile.log_epoch,
            "local_tx": local_tx,
        })
    }

    /// The owner's published head, from a fresh composed read's cut.
    fn owner_head(&self, remote: &RemoteBackend) -> Result<u64> {
        let (_, cut) =
            self.query_with_cut(remote, &json!({"query": "ASK {}"}).to_string(), None)?;
        // check_cut already proved every member is this owner and canonical.
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(cut.strip_prefix("qcut1.").unwrap_or_default())
            .map_err(|_| invalid("cut encoding"))?;
        let cut: Value = serde_json::from_slice(&bytes).map_err(|_| invalid("cut JSON"))?;
        cut["members"]
            .as_object()
            .and_then(|m| m.values().filter_map(|m| m["local_tx"].as_u64()).max())
            .ok_or_else(|| invalid("cut names no owner head"))
    }

    /// Admit owner-qualified history on this server, or refuse.
    ///
    /// Returns the owner coordinate (without `local_tx`) history is pinned to.
    pub(in crate::native::remote) fn history_admit(&self, remote: &RemoteBackend) -> Result<Value> {
        remote.check_owner_log(
            remote.token.as_ref().unwrap(),
            &self.profile.store_id,
            &self.profile.log_epoch,
        )?;
        self.history_head.set(Some(self.owner_head(remote)?));
        Ok(json!({
            "store_id": self.profile.store_id,
            "log_epoch": self.profile.log_epoch,
        }))
    }

    /// History's next readable owner transaction at or after `probe`.
    ///
    /// Any owner-local position up to the published head is a valid pin, and
    /// the search keeps the first position whose state advanced, which is the
    /// transaction that wrote it. Past the head there is nothing: refresh the
    /// head once (a write may have landed since admission), then say so.
    pub(in crate::native::remote) fn history_tx_at_or_after(
        &self,
        remote: &RemoteBackend,
        probe: u64,
    ) -> Result<Option<u64>> {
        let head = self
            .history_head
            .get()
            .ok_or_else(|| invalid("owner-qualified history is not admitted"))?;
        if probe <= head {
            return Ok(Some(probe));
        }
        let head = self.owner_head(remote)?;
        self.history_head.set(Some(head));
        Ok((probe <= head).then_some(probe))
    }

    /// One read pinned to this owner's `local_tx`, through quipu's
    /// single-owner historical query. Refusals are exact and never partial.
    pub(super) fn historical_query(
        &self,
        remote: &RemoteBackend,
        query: &str,
        local_tx: u64,
    ) -> Result<String> {
        if self.history_head.get().is_none() {
            return Err(invalid(
                "historical reads need admitted owner-qualified history",
            ));
        }
        let text = owner_dataset_query(query, &self.profile.read_graphs)?;
        let input = json!({"query": text, "tx": self.coordinate(local_tx)});
        pinned_answer(self.request(remote, "/query", true), input, local_tx)
    }
}

fn pinned_answer(request: ureq::Request, input: Value, local_tx: u64) -> Result<String> {
    let response = match request.send_string(&input.to_string()) {
        Ok(response) => response,
        Err(ureq::Error::Status(400, response)) => {
            return Err(SdError::usage(format!(
                "quipu refused the owner-qualified history read at local_tx {local_tx}; \
                     no partial history"
            ))
            .with_details(json!({
                "code": "history_owner_refused",
                "http_status": 400,
                "pin": input["tx"],
                "refusal": refusal_text(response),
            })));
        }
        Err(error) => return Err(http_error(error)),
    };
    let text = body(response)?;
    let value: Value =
        serde_json::from_str(&text).map_err(|_| invalid("historical answer JSON"))?;
    if value.get("error").is_some()
        || value.get("truncated").is_some_and(|v| v != false)
        || (value.get("boolean").and_then(Value::as_bool).is_none()
            && !value["results"]["bindings"].is_array())
    {
        return Err(invalid("historical answer incomplete or malformed"));
    }
    Ok(text)
}

use crate::native::cli::{At, OwnerPin};

fn owner_error(code: &str, reason: &str) -> SdError {
    invalid(reason).with_details(json!({"code": code}))
}

impl RemoteBackend {
    fn check_owner_log(&self, bearer: &str, store_id: &str, log_epoch: &str) -> Result<()> {
        let url = format!("{}/transactions?qualified=true&limit=1", self.base);
        let response = quipu_read_request(self.agent.get(&url), "transactions")
            .timeout(Duration::from_secs(10))
            .set("Accept", "application/json")
            .set("Authorization", &format!("Bearer {}", bearer))
            .call()
            .map_err(|error| {
                let mut error = http_error(error);
                if let Some(details) = &mut error.details {
                    details["code"] = json!("owner_log_refused");
                }
                error
            })?;
        let malformed = || owner_error("owner_log_malformed", "qualified log JSON");
        let log: Value = serde_json::from_str(&body(response)?).map_err(|_| malformed())?;
        if log.get("error").is_some() || log.get("truncated").is_some_and(|v| v != false) {
            return Err(owner_error(
                "owner_log_incomplete",
                "incomplete qualified log",
            ));
        }
        let cursor = log["next_cursor"].as_array().ok_or_else(|| {
            owner_error(
                "owner_log_missing",
                "server does not serve owner-qualified history",
            )
        })?;
        // Validate the entire cursor before drawing conclusions about membership.
        let mut found_store = false;
        let mut found_epoch = false;
        for entry in cursor {
            let store = entry["store_id"]
                .as_str()
                .filter(|s| identifier(s))
                .ok_or_else(malformed)?;
            let epoch = entry["log_epoch"]
                .as_str()
                .filter(|s| identifier(s))
                .ok_or_else(malformed)?;
            entry["local_tx"].as_u64().ok_or_else(malformed)?;
            if store == store_id {
                found_store = true;
                found_epoch |= epoch == log_epoch;
            }
        }
        if !found_store {
            return Err(owner_error(
                "owner_absent",
                "store absent from qualified log: wrong owner or owner not attached",
            ));
        }
        if !found_epoch {
            return Err(owner_error(
                "owner_epoch_stale",
                "stale owner epoch in qualified log",
            ));
        }
        Ok(())
    }

    fn owner_request(&self, path: &str) -> Result<ureq::Request> {
        if let Some(mode) = &self.graph_sets {
            return Ok(mode.request(self, path, true));
        }
        let bearer = self
            .read_token
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("owner reads require a configured read bearer"))?;
        crate::native::result::request_phase(false);
        Ok(quipu_read_request(
            self.agent.post(&format!("{}{path}", self.base)),
            "graph-set",
        )
        .timeout(Duration::from_secs(10))
        .set("Content-Type", "application/json")
        .set("Accept", "application/sparql-results+json")
        .set("Authorization", &format!("Bearer {bearer}")))
    }

    fn owner_graphs(&self) -> Vec<String> {
        let mut graphs = super::super::identity_graphs(&self.graph);
        graphs.insert(super::super::provenance_graph(&self.graph));
        graphs.into_iter().collect()
    }

    fn read_owner_head(&self) -> Result<OwnerPin> {
        let graphs = self.owner_graphs();
        let response = self
            .owner_request("/graph-sets/query")?
            .send_string(&json!({"query":"ASK {}", "graphs":graphs}).to_string())
            .map_err(http_error)?;
        let token = response
            .header("quipu-composition-cut")
            .ok_or_else(|| invalid("missing owner cut"))?;
        let cut = super::transport::checked_cut(token, &graphs, None)?;
        let answer: Value =
            serde_json::from_str(&body(response)?).map_err(|_| invalid("owner control JSON"))?;
        if answer["boolean"] != true
            || answer.get("error").is_some()
            || answer.get("truncated").is_some_and(|v| v != false)
        {
            return Err(invalid("incomplete owner control"));
        }
        let member = &cut["members"][&self.graph];
        let head = OwnerPin {
            store_id: member["store_id"].as_str().unwrap().into(),
            log_epoch: member["log_epoch"].as_str().unwrap().into(),
            local_tx: member["local_tx"].as_u64().unwrap(),
        };
        if graphs
            .iter()
            .any(|g| cut["members"][g]["local_tx"] != head.local_tx)
        {
            return Err(invalid("inconsistent owner head"));
        }
        Ok(head)
    }

    pub(crate) fn pin_owner(&mut self, at: &At) -> Result<OwnerPin> {
        let pin = match at {
            At::OwnerHead => self.read_owner_head()?,
            At::Owner(pin) => pin.clone(),
            At::Legacy(_) => return Err(invalid("a bare legacy pin cannot identify an owner")),
        };
        if let Some(mode) = &self.graph_sets {
            if pin.store_id != mode.profile.store_id {
                return Err(owner_error(
                    "owner_store_mismatch",
                    "store_id differs from selected profile",
                ));
            }
            if pin.log_epoch != mode.profile.log_epoch {
                return Err(owner_error(
                    "owner_epoch_mismatch",
                    "log_epoch differs from selected profile",
                ));
            }
        }
        // Central reads can replay a known pin without access to the separate
        // graph-set registry. Verify capability before sending an object tx.
        let bearer = if self.graph_sets.is_some() {
            &self.token
        } else {
            &self.read_token
        };
        self.check_owner_log(
            bearer
                .as_deref()
                .ok_or_else(|| invalid("owner reads require a read bearer"))?,
            &pin.store_id,
            &pin.log_epoch,
        )?;
        if pin.local_tx == 0 {
            return Err(invalid("no committed owner transaction at this pin"));
        }
        self.read_pin.set(Some(pin.local_tx));
        self.owner_pin = Some(pin.clone());
        // A historical query before the project arrived can succeed with no rows.
        let [main, eph] = self.both_graphs();
        let query = format!("ASK {{ {{ GRAPH <{main}> {{ ?s ?p ?o }} }} UNION {{ GRAPH <{eph}> {{ ?s ?p ?o }} }} }}");
        let answer = self.post(
            "/query",
            "application/json",
            &json!({"query":query}).to_string(),
            false,
        )?;
        if serde_json::from_str::<Value>(&answer).map_err(|_| invalid("owner presence answer"))?
            ["boolean"]
            != true
        {
            return Err(invalid(
                "no project facts at this owner pin; pre-cutover or empty project",
            ));
        }
        Ok(pin)
    }

    pub(in crate::native::remote) fn owner_query(
        &self,
        pin: &OwnerPin,
        body: &str,
    ) -> Result<String> {
        let (query, tx) =
            historical_input(body)?.ok_or_else(|| invalid("missing owner transaction"))?;
        if tx != pin.local_tx {
            return Err(invalid("different owner transaction"));
        }
        let query = owner_dataset_query(&query, &self.owner_graphs())?;
        pinned_answer(
            self.owner_request("/query")?,
            json!({"query":query, "tx":pin}),
            tx,
        )
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    const PROJECT: &str = "urn:fixture:project";
    const PROVENANCE: &str = "urn:fixture:project#seeds-provenance";

    fn graphs() -> Vec<String> {
        vec![
            PROJECT.into(),
            PROVENANCE.into(),
            "urn:fixture:unused".into(),
        ]
    }

    #[test]
    fn only_a_two_key_scalar_pin_is_historical() {
        let pinned = json!({"query": "ASK {}", "tx": 5}).to_string();
        assert_eq!(
            historical_input(&pinned).unwrap(),
            Some(("ASK {}".to_string(), 5))
        );
        let current = json!({"query": "ASK {}"}).to_string();
        assert_eq!(historical_input(&current).unwrap(), None);
        // Other options stay on the composed path, which refuses them.
        let extra = json!({"query": "ASK {}", "tx": 5, "graph": PROJECT}).to_string();
        assert_eq!(historical_input(&extra).unwrap(), None);
        // A non-scalar pin is never reinterpreted.
        for tx in [json!("5"), json!(-1), json!({"local_tx": 5})] {
            let bad = json!({"query": "ASK {}", "tx": tx}).to_string();
            assert!(historical_input(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_dataset_names_only_the_admitted_graphs_the_query_reads() {
        let query = format!(
            "PREFIX s: <https://schema.org/> SELECT ?p ?o WHERE {{ \
             GRAPH <{PROJECT}> {{ <urn:x> ?p ?o }} \
             OPTIONAL {{ GRAPH <{PROVENANCE}> {{ <urn:x> s:name ?n }} }} }}"
        );
        let text = owner_dataset_query(&query, &graphs()).unwrap();
        let parsed = spargebra::SparqlParser::new().parse_query(&text).unwrap();
        let spargebra::Query::Select {
            dataset: Some(dataset),
            ..
        } = parsed
        else {
            panic!("no dataset: {text}");
        };
        let named: Vec<_> = dataset
            .named
            .unwrap()
            .iter()
            .map(|g| g.as_str().to_string())
            .collect();
        assert_eq!(named, vec![PROJECT.to_string(), PROVENANCE.to_string()]);
        assert_eq!(dataset.default.len(), 1);
        assert_eq!(dataset.default[0].as_str(), PROJECT);
        assert!(!text.contains("urn:fixture:unused"));
    }

    #[test]
    fn a_query_outside_the_owner_or_with_its_own_dataset_is_refused() {
        let foreign = "SELECT ?o WHERE { GRAPH <urn:other> { ?s ?p ?o } }";
        assert!(owner_dataset_query(foreign, &graphs()).is_err());
        let own =
            format!("SELECT ?o FROM <{PROJECT}> WHERE {{ GRAPH <{PROJECT}> {{ ?s ?p ?o }} }}");
        assert!(owner_dataset_query(&own, &graphs()).is_err());
        assert!(owner_dataset_query("not sparql", &graphs()).is_err());
    }
}
