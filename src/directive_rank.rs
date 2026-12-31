//! Advisory operator evidence: which items carry a signal, and the parent
//! links the candidates of one ready page reach. The board's other links are
//! never read, so the cost follows the page and not the board.
use crate::{
    error::{Result, SdError},
    model::{Seed, Snapshot},
    vocab,
};
use std::collections::{BTreeMap, BTreeSet};

/// Rows one label or link read may answer. An overflow is UNKNOWN, never a
/// partial rank signal.
pub const MAX_ROWS: usize = 8192;
/// Parent links one page may need in all, whatever the board holds.
pub const MAX_LINKS: usize = 8192;
/// Items one candidate's ancestry may hold, itself included. A larger one
/// carries no signal.
pub const MAX_NODES: usize = 128;
/// Hard response bound for each advisory read.
pub const MAX_BYTES: u64 = 512 * 1024;
/// Typed targets a client may hand a push reader: about 19 bytes each on the
/// wire, so the cap stays under half the 64 KiB request bound. A production
/// board has about 350.
pub const MAX_TYPED: usize = 1024;

/// Explicit parent links, child to parents, by item identifier.
pub type Links = BTreeMap<String, BTreeSet<String>>;

/// Direct directive/label targets and explicit child-to-parent edges.
#[derive(Default)]
pub struct Evidence {
    /// Exact item identifiers carrying an operator signal.
    pub targets: BTreeSet<String>,
    /// Explicit parent edges the candidates reach ([`Evidence::climb`]),
    /// possibly outside the current ready candidate set.
    pub parents: Links,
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

/// Label evidence. Every pattern names a board graph, so a store holding just
/// those graphs answers it completely. Each row is one packed string,
/// `l <item>`, of an encoded item identifier: a third of the bytes of an IRI
/// column. A shared record an ephemeral item shadows is left out.
pub fn label_query(graph: &str) -> String {
    let item = format!("{}item/", vocab::SEEDS_BASE);
    let ephemeral = format!("{graph}#seeds-ephemeral");
    let schema = vocab::SCHEMA;
    let labelled = |g: &str, shadow: &str| {
        format!("{{ GRAPH <{g}> {{ ?t <{schema}keywords> \"stiwi-directive\" }} {shadow} BIND(CONCAT(\"l \", STRAFTER(STR(?t), \"{item}\")) AS ?e) }}")
    };
    format!(
        "SELECT DISTINCT ?e WHERE {{ {} UNION {} }} LIMIT {}",
        labelled(
            graph,
            &format!("FILTER NOT EXISTS {{ GRAPH <{ephemeral}> {{ ?t a <{schema}Action> }} }}")
        ),
        labelled(&ephemeral, ""),
        MAX_ROWS + 1
    )
}

/// The parent links of `children`, one bound pattern each, so every branch is
/// an index lookup however many links the board holds. Never `VALUES`: quipu
/// does not push it into the pattern and would scan them all.
///
/// Rows are packed like [`label_query`]'s: `p <child> <parent>` from the
/// project graph, `e <child> <parent>` from the ephemeral graph, and
/// `s <child>` when an ephemeral item shadows the shared one. [`links_of`]
/// applies the shadowing.
pub fn links_query(graph: &str, children: &[String]) -> String {
    let item = format!("{}item/", vocab::SEEDS_BASE);
    let ephemeral = format!("{graph}#seeds-ephemeral");
    let schema = vocab::SCHEMA;
    let branches: Vec<String> = children
        .iter()
        .map(|id| {
            let child = vocab::encode(id);
            let linked = |g: &str, tag: &str| {
                format!("{{ GRAPH <{g}> {{ <{item}{child}> <{schema}isPartOf> ?t }} BIND(CONCAT(\"{tag} {child} \", STRAFTER(STR(?t), \"{item}\")) AS ?e) }}")
            };
            format!(
                "{{ {} UNION {} UNION {{ GRAPH <{ephemeral}> {{ <{item}{child}> a <{schema}Action> }} BIND(\"s {child}\" AS ?e) }} }}",
                linked(graph, "p"),
                linked(&ephemeral, "e")
            )
        })
        .collect();
    format!(
        "SELECT DISTINCT ?e WHERE {{ {} }} LIMIT {}",
        branches.join(" UNION "),
        MAX_ROWS + 1
    )
}

fn malformed() -> SdError {
    SdError::failed("directive rank malformed row")
}

/// One packed item identifier. One outside the item namespace packs as empty
/// and carries no signal.
fn packed_id(s: &str) -> Option<String> {
    (!s.is_empty() && !s.contains('/')).then(|| vocab::decode(s))
}

/// The links packed in [`links_query`]'s rows, without the shared links of a
/// child that an ephemeral item shadows.
pub fn links_of(rows: &[String]) -> Result<Links> {
    let (mut shared, mut links) = (Links::new(), Links::new());
    let mut shadowed = BTreeSet::new();
    for row in rows {
        let parts: Vec<&str> = row.split(' ').collect();
        match parts[..] {
            ["s", child] => {
                shadowed.extend(packed_id(child));
            }
            [tag @ ("p" | "e"), child, parent] => {
                if let (Some(child), Some(parent)) = (packed_id(child), packed_id(parent)) {
                    let graph = if tag == "p" { &mut shared } else { &mut links };
                    graph.entry(child).or_default().insert(parent);
                }
            }
            _ => return Err(malformed()),
        }
    }
    for (child, parents) in shared {
        if !shadowed.contains(&child) {
            links.entry(child).or_default().extend(parents);
        }
    }
    Ok(links)
}

/// `id`'s dotted ancestors, nearest first, as many as a walk can use.
fn dotted(id: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(id), |id| id.rsplit_once('.').map(|(parent, _)| parent))
        .skip(1)
        .take(MAX_NODES)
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

    /// One packed row of [`label_query`].
    pub fn add_label(&mut self, row: &str) -> Result<()> {
        let target = row.strip_prefix("l ").filter(|t| !t.contains(' '));
        self.targets
            .extend(packed_id(target.ok_or_else(malformed)?));
        Ok(())
    }

    /// Read the parent links `candidates` reach, one level of ancestry per
    /// `read`, which answers the links of exactly the children it is given.
    /// Dotted ancestors are known from the identifier, so they join the level
    /// of their child. A candidate loaded without a parent has no link to read.
    ///
    /// Ends after [`MAX_NODES`] levels: a link not read by then lies beyond
    /// what [`Evidence::linked`] walks. More than [`MAX_LINKS`] links is an
    /// error. Without any target no ancestor can carry a signal, so nothing
    /// is read.
    pub fn climb(
        &mut self,
        candidates: &[Seed],
        mut read: impl FnMut(&[String]) -> Result<Links>,
    ) -> Result<()> {
        if self.targets.is_empty() {
            return Ok(());
        }
        let mut known: BTreeSet<String> = candidates
            .iter()
            .filter(|s| s.parent.is_none())
            .map(|s| s.id.clone())
            .collect();
        let mut level = BTreeSet::new();
        for seed in candidates {
            level.extend(std::iter::once(&*seed.id).chain(dotted(&seed.id)));
        }
        let mut level: Vec<String> = level.into_iter().map(str::to_string).collect();
        let mut links = 0;
        for _ in 0..MAX_NODES {
            level.retain(|id| !id.is_empty() && known.insert(id.clone()));
            if level.is_empty() {
                break;
            }
            let found = read(&level)?;
            links += found.values().map(BTreeSet::len).sum::<usize>();
            if links > MAX_LINKS {
                return Err(SdError::failed("directive rank link bound"));
            }
            level = found
                .values()
                .flatten()
                .flat_map(|id| std::iter::once(&**id).chain(dotted(id)))
                .map(str::to_string)
                .collect();
            self.parents.extend(found);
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
            if seen.len() > MAX_NODES {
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
