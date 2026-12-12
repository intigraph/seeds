//! Advisory operator evidence. Flat graph reads; all ancestry walks are local.
use crate::{model::Snapshot, vocab};
use std::collections::{BTreeMap, BTreeSet};

/// An overflow is UNKNOWN, never a partial rank signal.
pub const MAX_ROWS: usize = 4096;
/// Hard response bound for the native advisory read.
pub const MAX_BYTES: u64 = 512 * 1024;

/// Direct directive/label targets and explicit child-to-parent edges.
#[derive(Default)]
pub struct Evidence {
    /// Exact item identifiers carrying an operator signal.
    pub targets: BTreeSet<String>,
    /// Explicit parent edges, possibly outside the current ready candidate set.
    pub parents: BTreeMap<String, BTreeSet<String>>,
    /// The typed operator Directive links could not be read. Label and parent
    /// evidence above is still complete, so ordering uses it and is partial.
    pub typed_unknown: bool,
}

/// Fixed-size query. It never joins an item to recursive RDF ancestry.
pub fn query(graph: &str) -> String {
    query_with(graph, true)
}

/// The label and parent branches only: every pattern names a board graph, so
/// a store holding just those graphs answers them completely. Typed Directive
/// links live outside the board and are omitted, never read as empty.
pub fn board_query(graph: &str) -> String {
    query_with(graph, false)
}

fn query_with(graph: &str, typed: bool) -> String {
    let q = "https://w3id.org/intigraph/quechua/ns#";
    let onto = vocab::AEGIS;
    let mut direct = Vec::new();
    for class in [
        format!("{onto}Directive"),
        format!("{q}Directive"),
        format!("{}Directive", vocab::QUECHUA),
    ] {
        for relation in [
            format!("{onto}trackedBy"),
            format!("{q}trackedBy"),
            format!("{q}aboutWorkItem"),
        ] {
            direct.push(format!("{{ ?d a <{class}> ; <{relation}> ?t . }}"));
        }
    }
    let mut branches = Vec::new();
    if typed {
        branches.push(format!("{{ {{ {} }} FILTER(STRSTARTS(STR(?d), \"{onto}stiwi-directive-\") || STRSTARTS(STR(?d), \"{onto}om-\")) BIND(\"signal\" AS ?kind) BIND(STR(?d) AS ?source) }}", direct.join(" UNION ")));
    }
    let ephemeral = format!("{graph}#seeds-ephemeral");
    for g in [graph.to_string(), ephemeral.clone()] {
        let shadow = if g == graph {
            format!(
                "FILTER NOT EXISTS {{ GRAPH <{ephemeral}> {{ ?t a <{}Action> }} }}",
                vocab::SCHEMA
            )
        } else {
            String::new()
        };
        branches.push(format!("{{ GRAPH <{g}> {{ ?t <{}keywords> \"stiwi-directive\" }} {shadow} BIND(\"signal\" AS ?kind) BIND(\"label\" AS ?source) }}", vocab::SCHEMA));
        let shadow = shadow.replace("?t ", "?child ");
        branches.push(format!("{{ GRAPH <{g}> {{ ?child <{}isPartOf> ?t }} {shadow} BIND(\"parent\" AS ?kind) BIND(STR(?child) AS ?source) }}", vocab::SCHEMA));
    }
    format!(
        "SELECT DISTINCT ?kind ?source (STR(?t) AS ?target) WHERE {{ {} }} LIMIT {}",
        branches.join(" UNION "),
        MAX_ROWS + 1
    )
}

/// Convert only recognized item identities; never match a directive's title.
pub fn item_id(value: &str) -> Option<String> {
    vocab::item_id(value).or_else(|| value.strip_prefix(vocab::AEGIS).map(str::to_string))
}

impl Evidence {
    /// Resolve a candidate from flat evidence and the already-loaded snapshot.
    /// Bounded/cycle-safe; a bound exhaustion yields no signal.
    pub fn linked(&self, id: &str, snapshot: &Snapshot) -> bool {
        let mut pending = vec![id.to_string()];
        let mut seen = BTreeSet::new();
        let mut linked = false;
        while let Some(current) = pending.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if seen.len() > 128 {
                return false;
            }
            linked |= self.targets.contains(&current);
            if let Some(seed) = snapshot.seeds.get(&current) {
                linked |= seed.labels.contains("stiwi-directive");
            }
            if let Some(parents) = self.parents.get(&current) {
                pending.extend(parents.iter().cloned());
            }
            if let Some((parent, _)) = current.rsplit_once('.') {
                pending.push(parent.to_string());
            }
        }
        linked
    }
}
