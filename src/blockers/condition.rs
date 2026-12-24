//! Completion conditions read from the same Quipu store, never fetched by IRI.
use super::{Blocker, State};
use crate::backend::Backend;
use crate::error::{Result, SdError};
use crate::vocab;

/// Validate before placing an IRI into generated SPARQL.
pub fn validate_iri(value: &str) -> Result<()> {
    oxiri::Iri::parse(value)
        .map(|_| ())
        .map_err(|_| SdError::usage("blocker and graph must be absolute IRIs"))
}

/// Whether an answer may be short: any `truncated` other than an explicit
/// `false` (a non-boolean flag included) is never read as complete.
fn cut_short(response: &serde_json::Value) -> bool {
    response
        .get("truncated")
        .is_some_and(|v| v != &serde_json::Value::Bool(false))
}

/// Observe an ASK. Missing/invalid/error responses remain UNKNOWN, not false.
pub fn observe(backend: &dyn Backend, blocker: &Blocker, at: Option<u64>) -> State {
    let Ok(response) = backend.blocker_query(&blocker.ask, blocker.graph.as_deref(), at) else {
        return State::Unknown;
    };
    if response.get("error").is_some() || cut_short(&response) {
        return State::Unknown;
    }
    match response
        .get("boolean")
        .or_else(|| response.get("result"))
        .and_then(serde_json::Value::as_bool)
    {
        Some(true) => State::Done,
        Some(false) => State::Pending,
        None => State::Unknown,
    }
}

// An empty graph pattern enumerates names without matching any graph's
// triples. The extra row detects overflow before issuing any data probes.
const MAX_NAMED_GRAPHS: usize = 16;

pub(crate) fn bindings(response: &serde_json::Value) -> Result<&[serde_json::Value]> {
    if response.get("error").is_some() || cut_short(response) {
        return Err(SdError::refused("blocker lookup is incomplete"));
    }
    response["results"]["bindings"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| SdError::refused("blocker lookup is unreadable"))
}

fn iri_binding(node: &serde_json::Value) -> Result<String> {
    let iri = node["value"]
        .as_str()
        .filter(|_| node["type"] == "uri")
        .ok_or_else(|| SdError::refused("expected a blocker IRI binding"))?;
    validate_iri(iri)?;
    Ok(iri.into())
}

fn scopes(backend: &dyn Backend, graph: Option<&str>) -> Result<Vec<Option<String>>> {
    if let Some(graph) = graph {
        validate_iri(graph)?;
        return Ok(vec![Some(graph.into())]);
    }
    if backend.blocker_requires_graph() {
        return Err(SdError::refused(
            "split projects cannot enumerate all blocker graphs; declare --blocker-graph",
        ));
    }
    let query = format!(
        "SELECT ?graph WHERE {{ GRAPH ?graph {{}} }} LIMIT {}",
        MAX_NAMED_GRAPHS + 1
    );
    let response = backend.blocker_query(&query, None, None)?;
    let rows = bindings(&response)?;
    if rows.len() > MAX_NAMED_GRAPHS {
        return Err(SdError::refused(
            "too many graphs for blocker discovery; declare --blocker-graph",
        ));
    }
    let mut scopes = vec![None]; // ROOT
    for row in rows {
        let graph = Some(iri_binding(&row["graph"])?);
        if scopes.contains(&graph) {
            return Err(SdError::refused("duplicate graph in blocker discovery"));
        }
        scopes.push(graph);
    }
    Ok(scopes)
}

/// An exact-name lookup; ambiguous or incomplete results refuse resolution.
pub fn resolve_name(backend: &dyn Backend, name: &str, graph: Option<&str>) -> Result<String> {
    if validate_iri(name).is_ok() {
        return Ok(name.into());
    }
    let text = crate::validate::escape_literal(name);
    let query = format!(
        "SELECT ?node WHERE {{ ?node <{}> \"{text}\" }} LIMIT 2",
        vocab::RDFS_LABEL
    );
    let mut found = None;
    let ambiguous = || {
        SdError::usage("blocker name is absent or ambiguous; use its exact IRI and --blocker-graph")
    };
    for scope in scopes(backend, graph)? {
        let response = backend.blocker_query(&query, scope.as_deref(), None)?;
        for row in bindings(&response)? {
            if found.is_some() {
                return Err(ambiguous());
            }
            found = Some(iri_binding(&row["node"])?);
        }
    }
    found.ok_or_else(ambiguous)
}

/// Resolve a default from an exact governed type. Unknown types require an
/// explicit condition; suffix matching and namespace guessing are not used.
pub fn default_kind(backend: &dyn Backend, iri: &str, graph: Option<&str>) -> Result<String> {
    validate_iri(iri)?;
    let query = format!("SELECT ?type WHERE {{ <{iri}> a ?type }} LIMIT 64");
    let response = backend.blocker_query(&query, graph, None)?;
    let rows = bindings(&response)?;
    if rows.len() >= 64 {
        return Err(SdError::refused("blocker typing is incomplete"));
    }
    let mut kinds = std::collections::BTreeSet::new();
    for row in rows {
        if row["type"]["type"] != "uri" {
            return Err(SdError::refused("blocker type is not an IRI"));
        }
        let Some(ty) = row["type"]["value"].as_str() else {
            return Err(SdError::refused("blocker type binding missing"));
        };
        let candidates = [
            (vocab::schema("Action"), "closed"),
            (format!("{}WorkItem", vocab::AEGIS), "closed"),
            (format!("{}PullRequest", vocab::AEGIS), "merged"),
            (format!("{}GitPullRequest", vocab::AEGIS), "merged"),
            (format!("{}Release", vocab::AEGIS), "published"),
            (format!("{}GitRelease", vocab::AEGIS), "published"),
            (format!("{}Directive", vocab::AEGIS), "exists"),
            (format!("{}Decision", vocab::AEGIS), "decided"),
            (format!("{}DecisionRecord", vocab::AEGIS), "decided"),
        ];
        for (class, kind) in candidates {
            if ty == class {
                kinds.insert(kind.to_string());
            }
        }
    }
    if kinds.len() != 1 {
        return Err(SdError::usage(
            "no unambiguous default for blocker type; declare --done-when or --ask and its graph",
        ));
    }
    kinds
        .into_iter()
        .next()
        .ok_or_else(|| SdError::failed("condition missing"))
}

/// Discover a target's unique graph using exact-IRI lookups. Ambiguity requires
/// the author to declare the dataset instead of combining unrelated states.
pub fn discover_graph(backend: &dyn Backend, iri: &str) -> Result<Option<String>> {
    validate_iri(iri)?;
    let query = format!("ASK {{ <{iri}> ?p ?o }}");
    let mut found = None;
    for scope in scopes(backend, None)? {
        let response = backend.blocker_query(&query, scope.as_deref(), None)?;
        if cut_short(&response) || response.get("error").is_some() {
            return Err(SdError::refused("blocker discovery is incomplete"));
        }
        let exists = response
            .get("boolean")
            .or_else(|| response.get("result"))
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| SdError::refused("blocker discovery is unreadable"))?;
        if exists && found.replace(scope).is_some() {
            return Err(SdError::refused(
                "blocker occurs in multiple graphs; declare --blocker-graph",
            ));
        }
    }
    found.ok_or_else(|| SdError::refused("blocker graph unknown; declare --blocker-graph"))
}

/// Generate the declared read condition; a closed unmerged PR is not merged.
pub fn ask_for(iri: &str, kind: &str) -> Result<String> {
    validate_iri(iri)?;
    let status = format!("{}status", vocab::AEGIS);
    let body = match kind {
        "closed" => format!("{{ <{iri}> <{}> \"closed\" }} UNION {{ <{iri}> <{status}> \"closed\" }}", vocab::term::status()),
        "merged" => format!("{{ <{iri}> <{status}> \"merged\" }} UNION {{ <{iri}> <{}merged> true }} UNION {{ <{iri}> <{}mergedAt> ?at }}", vocab::AEGIS, vocab::AEGIS),
        "published" => format!("{{ <{iri}> <{status}> \"published\" }} UNION {{ <{iri}> <{}> ?at }}", vocab::schema("datePublished")),
        "exists" => format!("<{iri}> ?predicate ?value"),
        "decided" => format!("{{ <{iri}> <{status}> \"decided\" }} UNION {{ <{iri}> <{}decision> ?decision }}", vocab::AEGIS),
        _ => return Err(SdError::usage("unknown done condition; use closed, merged, published, exists, decided or --ask")),
    };
    Ok(format!("ASK {{ {body} }}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn only_an_explicit_false_or_absent_flag_reads_as_complete() {
        assert!(!super::cut_short(&json!({"boolean": true})));
        assert!(!super::cut_short(&json!({"truncated": false})));
        for flag in [
            json!(true),
            json!("yes"),
            json!("false"),
            json!(null),
            json!(0),
        ] {
            assert!(super::cut_short(&json!({"truncated": flag})), "{flag}");
        }
    }
}
