//! Current-state read memo for a push-fed replica (the push reader).
//!
//! The reader answers one request at a time, and every `sd ready` or `sd list`
//! re-read the same unchanged replica: about eleven thousand per-entity fact
//! reads and a handful of selection queries per call on vati, ~1.25 s, while
//! the replica's transaction head moved about ten times an hour. Reads queued
//! behind that cost in the socket backlog.
//!
//! The memo holds store-level answers only (an entity's current facts, a
//! current-state query's rows, a status selection, one decoded status index per
//! board graph), never an engine result, so nothing time-dependent (deferral
//! expiry, due dates) is cached. It is
//! keyed by the store's transaction head. Replica frames without a commit
//! preserve it. General mutable store access still clears it immediately.
//!
//! A commit used to drop all of it, so on a busy board every `ready` scanned
//! the whole board again, closed history included. Now the next read takes the
//! memo along ([`QuipuBackend::carry_memo`]): the store's change feed names
//! the entities the commits touched, and only those are read again. An
//! entity's facts, its place in a status index and its part of the ready
//! candidates depend on that entity's facts alone, so the rest is what a new
//! scan would find. Query rows and status selections are dropped: what a commit
//! changes in them is not known. Whatever cannot be taken along exactly (too
//! many changes, a feed that refuses, a term interned since) starts empty, as
//! before.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use quipu::sparql::QueryResult;
use quipu::store::changes::Capture;

use super::ready_index::Candidates;
use super::status_defaults::StatusIndex;
use super::QuipuBackend;
use crate::error::Result;
use crate::model::Fact;
use crate::vocab;

/// Entries the memo holds. A full memo stops taking new answers (they are still
/// served, uncached) and starts over at the next read, so an unusual read mix
/// cannot grow it without bound, even within one read.
const MAX_ENTRIES: usize = 200_000;

/// The most transactions and changed facts a memo is taken across. Past this a
/// new scan is not much dearer, and its cost is known.
const CARRY_TXS: usize = 256;
const CARRY_ROWS: u64 = 4_096;
/// The most fact entries that are taken across a commit. A `ready` at live size
/// holds about three thousand; one read of all closed items must not stay in
/// memory for as long as the reader lives.
const CARRY_FACTS: usize = 16_384;

#[derive(Default)]
pub(super) struct Memo {
    head: Option<i64>,
    ready: Option<Vec<String>>,
    candidates: Option<Arc<Candidates>>,
    facts: HashMap<(i64, String), Option<Arc<Vec<Fact>>>>,
    rows: HashMap<String, Arc<QueryResult>>,
    status: HashMap<(String, String), Arc<BTreeSet<String>>>,
    index: HashMap<String, Arc<StatusIndex>>,
}

impl Memo {
    fn len(&self) -> usize {
        self.facts.len()
            + self.rows.len()
            + self.status.len()
            + self.index.len()
            + usize::from(self.ready.is_some())
            + usize::from(self.candidates.is_some())
    }

    fn has_room(&self) -> bool {
        self.head.is_some() && self.len() < MAX_ENTRIES
    }

    /// Keep the memo only while the store is at `head`.
    pub(super) fn at(&mut self, head: i64) {
        if self.head != Some(head) || self.len() >= MAX_ENTRIES {
            *self = Self {
                head: Some(head),
                ..Self::default()
            };
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn facts(&self, g: i64, iri: &str) -> Option<Option<Arc<Vec<Fact>>>> {
        self.head?;
        self.facts.get(&(g, iri.to_string())).cloned()
    }

    pub(super) fn put_facts(&mut self, g: i64, iri: &str, facts: Option<Arc<Vec<Fact>>>) {
        if self.has_room() {
            self.facts.insert((g, iri.to_string()), facts);
        }
    }

    pub(super) fn ready(&self) -> Option<Vec<String>> {
        self.ready.clone()
    }

    pub(super) fn put_ready(&mut self, ids: &[String]) {
        if self.has_room() {
            self.ready = Some(ids.to_vec());
        }
    }

    /// The candidates read at `head`, and only if this memo is there.
    pub(super) fn candidates(&self, head: i64) -> Option<Arc<Candidates>> {
        self.candidates.clone().filter(|_| self.head == Some(head))
    }

    /// Take candidates read at `head`, and only at this memo's own head.
    pub(super) fn put_candidates(&mut self, head: i64, candidates: Arc<Candidates>) {
        if self.head == Some(head) && self.has_room() {
            self.candidates = Some(candidates);
        }
    }

    pub(super) fn rows(&self, sparql: &str) -> Option<Arc<QueryResult>> {
        self.head?;
        self.rows.get(sparql).cloned()
    }

    pub(super) fn put_rows(&mut self, sparql: &str, rows: Arc<QueryResult>) {
        if self.has_room() {
            self.rows.insert(sparql.to_string(), rows);
        }
    }

    pub(super) fn status(&self, key: &(String, String)) -> Option<Arc<BTreeSet<String>>> {
        self.head?;
        self.status.get(key).cloned()
    }

    /// The head the held status indexes were read at; `None` while a ready read
    /// has not scanned the board yet, so other reads keep their own plan.
    pub(super) fn index_head(&self) -> Option<i64> {
        self.head.filter(|_| !self.index.is_empty())
    }

    pub(super) fn index(&self, graph: &str) -> Option<Arc<StatusIndex>> {
        self.head?;
        self.index.get(graph).cloned()
    }

    /// Take an index read at `head`, and only at this memo's own head.
    pub(super) fn put_index(&mut self, head: i64, graph: &str, index: Arc<StatusIndex>) {
        if self.head == Some(head) && self.has_room() {
            self.index.insert(graph.to_string(), index);
        }
    }

    pub(super) fn put_status(&mut self, key: (String, String), subjects: Arc<BTreeSet<String>>) {
        if self.has_room() {
            self.status.insert(key, subjects);
        }
    }
}

impl QuipuBackend {
    /// Take `memo` from its own head to `head`. `false`, or an error, leaves it
    /// at its old head, so [`Memo::at`] then starts it empty.
    pub(super) fn carry_memo(&self, memo: &mut Memo, head: i64) -> Result<bool> {
        let store = &self.store;
        let Some(since) = memo.head.filter(|held| *held < head) else {
            return Ok(false);
        };
        if memo.len() >= MAX_ENTRIES || !store.attachments().is_empty() {
            return Ok(false);
        }
        let mut graphs = BTreeMap::new();
        for iri in [
            self.graph_iri.clone(),
            vocab::ephemeral_graph(&self.graph_iri),
        ] {
            if let Some(g) = store.lookup(&iri)? {
                graphs.insert(iri, g);
            }
        }
        let ids: Vec<i64> = graphs.values().copied().collect();
        // Count first, so that a large change is never decoded only to be refused.
        let sizes = store.tx_rows_in_graphs(since, CARRY_TXS + 1, &ids)?;
        if sizes.len() > CARRY_TXS || sizes.iter().map(|(_, rows)| rows).sum::<u64>() > CARRY_ROWS {
            return Ok(false);
        }
        // A retraction is a row of its own transaction, so the feed names every
        // entity whose current facts changed: replicas are built from it.
        let page = store.changes_in_graphs(since, CARRY_TXS, Capture::NewValues, &ids)?;
        let mut touched: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for record in &page.records {
            let (Some(graph), Some(entity)) = (record["graph"].as_str(), record["entity"].as_str())
            else {
                return Ok(false);
            };
            touched.entry(graph).or_default().insert(entity);
        }

        for (graph, iris) in &touched {
            let Some(g) = graphs.get(*graph).copied() else {
                return Ok(false);
            };
            let mut entities = Vec::new();
            for iri in iris {
                memo.facts.remove(&(g, (*iri).to_string()));
                entities.extend(store.lookup(iri)?);
            }
            // An index that was read before one of its terms existed is read anew.
            let terms = self.status_terms()?;
            if memo.index.get(*graph).is_some_and(|i| *i.terms() != terms) {
                memo.index.remove(*graph);
            }
            if let Some(index) = memo.index.get_mut(*graph) {
                let facts = store.current_facts_for_attributes_and_entities_in_graphs(
                    &terms.attributes(),
                    &entities,
                    &[g],
                )?;
                Arc::make_mut(index).replace(&entities, &facts);
            }
            if **graph != self.graph_iri {
                continue;
            }
            let terms = self.candidate_terms()?;
            memo.candidates = memo
                .candidates
                .take()
                .filter(|held| terms.as_ref() == Some(held.terms()));
            if let Some(candidates) = memo.candidates.as_mut() {
                let facts = store.current_facts_for_attributes_and_entities_in_graphs(
                    &candidates.terms().attributes(),
                    &entities,
                    &[g],
                )?;
                Arc::make_mut(candidates).replace(&entities, &facts);
            }
        }
        memo.ready = None;
        memo.rows.clear();
        memo.status.clear();
        if memo.facts.len() > CARRY_FACTS {
            memo.facts.clear();
        }
        // Everything above was read at one cut only if nobody wrote meanwhile.
        if store.transaction_head()? != head {
            return Ok(false);
        }
        memo.head = Some(head);
        Ok(true)
    }
}

/// The memo slot a backend carries: `None` unless the reader enabled it.
pub(super) type Slot = Option<Mutex<Memo>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_memo_takes_no_more_entries_within_one_read() {
        let mut memo = Memo::default();
        memo.at(7);
        for i in 0..MAX_ENTRIES + 25 {
            memo.put_facts(1, &format!("urn:e{i}"), None);
        }
        assert_eq!(memo.len(), MAX_ENTRIES);
        assert!(memo.facts(1, "urn:e0").is_some());
        assert!(memo
            .facts(1, &format!("urn:e{}", MAX_ENTRIES + 1))
            .is_none());
        // The next read at the same head starts over instead of staying full.
        memo.at(7);
        assert_eq!(memo.len(), 0);
    }

    /// A commit on the board, then the carry to it.
    fn carried(backend: &mut QuipuBackend, memo: &mut Memo) -> bool {
        let store = backend.store_mut();
        let g = store.graph_create("urn:board").unwrap();
        let datum = quipu::store::Datum {
            entity: store.intern("urn:e1").unwrap(),
            attribute: store.intern("urn:p").unwrap(),
            value: quipu::types::Value::Int(store.transaction_head().unwrap()),
            valid_from: "2026-01-01T00:00:00Z".into(),
            valid_to: None,
            op: quipu::types::Op::Assert,
        };
        store
            .transact_to_graph(&[datum], "2026-01-01T00:00:00Z", None, None, g)
            .unwrap();
        let head = backend.store().transaction_head().unwrap();
        backend.carry_memo(memo, head).unwrap()
    }

    #[test]
    fn a_carry_keeps_what_no_commit_touched_but_never_an_unbounded_memo() {
        let store = quipu::Store::open_in_memory().unwrap();
        let mut backend = QuipuBackend::read_only(store, "urn:board");
        let g = backend.store_mut().graph_create("urn:board").unwrap();
        let mut memo = Memo::default();
        memo.at(backend.store().transaction_head().unwrap());
        for i in 0..CARRY_FACTS {
            memo.put_facts(g, &format!("urn:e{i}"), None);
        }
        assert!(carried(&mut backend, &mut memo));
        assert!(memo.facts(g, "urn:e1").is_none(), "touched");
        assert!(memo.facts(g, "urn:e2").is_some(), "not touched");

        memo.put_facts(g, "urn:more1", None);
        memo.put_facts(g, "urn:more2", None);
        assert!(carried(&mut backend, &mut memo));
        assert_eq!(memo.facts.len(), 0, "past the limit");
    }

    #[test]
    fn a_carry_to_a_head_the_store_is_not_at_is_refused() {
        let store = quipu::Store::open_in_memory().unwrap();
        let mut backend = QuipuBackend::read_only(store, "urn:board");
        let mut memo = Memo::default();
        memo.at(backend.store().transaction_head().unwrap());
        assert!(carried(&mut backend, &mut memo));
        let head = backend.store().transaction_head().unwrap();
        assert!(!backend.carry_memo(&mut memo, head + 1).unwrap());
        assert_eq!(memo.head, Some(head), "still at its own head");
        assert!(!backend.carry_memo(&mut memo, head).unwrap(), "no step");
        assert!(!backend.carry_memo(&mut memo, head - 1).unwrap(), "back");
    }
}
