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
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use quipu::sparql::QueryResult;

use super::status_defaults::StatusIndex;
use crate::model::Fact;

/// Entries the memo holds. A full memo stops taking new answers (they are still
/// served, uncached) and starts over at the next read, so an unusual read mix
/// cannot grow it without bound, even within one read.
const MAX_ENTRIES: usize = 200_000;

#[derive(Default)]
pub(super) struct Memo {
    head: Option<i64>,
    ready: Option<Vec<String>>,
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
}
