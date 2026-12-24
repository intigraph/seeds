//! Advisory operator evidence. Flat graph reads; all ancestry walks are local.
use crate::{model::Snapshot, vocab};
use std::collections::{BTreeMap, BTreeSet};

/// An overflow is UNKNOWN, never a partial rank signal. Each of the two
/// evidence reads has its own row and byte bound.
pub const MAX_ROWS: usize = 8192;
/// Hard response bound for each advisory read.
pub const MAX_BYTES: u64 = 512 * 1024;
/// Typed targets a client may hand a push reader: about 19 bytes each on the
/// wire, so the cap stays under half the 64 KiB request bound. A production
/// board has about 350.
pub const MAX_TYPED: usize = 1024;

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
    /// Age of typed links that came from a cached side-read, in seconds.
    pub typed_age_s: Option<u64>,
}

/// Typed operator Directive links. No GRAPH clause: Directive nodes live
/// outside the board, so only a store holding them can answer this.
///
/// The operator Directives are selected first and their links followed from
/// there. One branch per class and relation joined every Directive with every
/// link, nine times, before the name filter applied: seconds on a large store.
pub fn typed_query() -> String {
    let q = "https://w3id.org/intigraph/quechua/ns#";
    let onto = vocab::AEGIS;
    let classes = [
        format!("{{ ?d a <{onto}Directive> }}"),
        format!("{{ ?d a <{q}Directive> }}"),
        format!("{{ ?d a <{}Directive> }}", vocab::QUECHUA),
    ]
    .join(" UNION ");
    let relations = [
        format!("{{ ?d <{onto}trackedBy> ?t }}"),
        format!("{{ ?d <{q}trackedBy> ?t }}"),
        format!("{{ ?d <{q}aboutWorkItem> ?t }}"),
    ]
    .join(" UNION ");
    format!(
        "SELECT DISTINCT (STR(?t) AS ?target) WHERE {{ {{ SELECT DISTINCT ?d WHERE {{ {classes} FILTER(STRSTARTS(STR(?d), \"{onto}stiwi-directive-\") || STRSTARTS(STR(?d), \"{onto}om-\")) }} }} {{ {relations} }} }} LIMIT {}",
        MAX_TYPED + 1
    )
}

/// Label and parent evidence. Every pattern names a board graph, so a store
/// holding just those graphs answers it completely. Each row is one packed
/// string, `l <item>` or `p <child> <parent>`, of encoded item identifiers:
/// a third of the bytes of IRI columns.
pub fn board_query(graph: &str) -> String {
    let item = format!("{}item/", vocab::SEEDS_BASE);
    let ephemeral = format!("{graph}#seeds-ephemeral");
    let mut branches = Vec::new();
    for g in [graph.to_string(), ephemeral.clone()] {
        let shadow = if g == graph {
            format!(
                "FILTER NOT EXISTS {{ GRAPH <{ephemeral}> {{ ?t a <{}Action> }} }}",
                vocab::SCHEMA
            )
        } else {
            String::new()
        };
        branches.push(format!("{{ GRAPH <{g}> {{ ?t <{}keywords> \"stiwi-directive\" }} {shadow} BIND(CONCAT(\"l \", STRAFTER(STR(?t), \"{item}\")) AS ?e) }}", vocab::SCHEMA));
        let shadow = shadow.replace("?t ", "?child ");
        branches.push(format!("{{ GRAPH <{g}> {{ ?child <{}isPartOf> ?t }} {shadow} BIND(CONCAT(\"p \", STRAFTER(STR(?child), \"{item}\"), \" \", STRAFTER(STR(?t), \"{item}\")) AS ?e) }}", vocab::SCHEMA));
    }
    format!(
        "SELECT DISTINCT ?e WHERE {{ {} }} LIMIT {}",
        branches.join(" UNION "),
        MAX_ROWS + 1
    )
}

/// Convert only recognized item identities; never match a directive's title.
pub fn item_id(value: &str) -> Option<String> {
    vocab::item_id(value).or_else(|| value.strip_prefix(vocab::AEGIS).map(str::to_string))
}

impl Evidence {
    /// One typed row: the target IRI. Unrecognized targets are not items.
    pub fn add_typed(&mut self, target: &str) {
        if let Some(id) = item_id(target) {
            self.targets.insert(id);
        }
    }

    /// One packed board row from [`board_query`]. A target outside the item
    /// namespace packs as empty and carries no signal.
    pub fn add_board(&mut self, row: &str) -> crate::error::Result<()> {
        let id = |s: &str| (!s.is_empty() && !s.contains('/')).then(|| vocab::decode(s));
        let mut parts = row.split(' ');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some("l"), Some(target), None, None) => {
                if let Some(target) = id(target) {
                    self.targets.insert(target);
                }
            }
            (Some("p"), Some(child), Some(parent), None) => {
                if let (Some(child), Some(parent)) = (id(child), id(parent)) {
                    self.parents.entry(child).or_default().insert(parent);
                }
            }
            _ => {
                return Err(crate::error::SdError::failed(
                    "directive rank malformed row",
                ))
            }
        }
        Ok(())
    }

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
