//! Candidate selection for a single-writer board projection.
use super::status_defaults::{StatusIndex, StatusTerms};
use super::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The interned terms [`Candidates`] are decoded with. A term that is absent
/// was never interned, so no fact carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CandidateTerms {
    ty: i64,
    action: i64,
    status: i64,
    identifier: i64,
    label: Option<i64>,
    edge: Option<i64>,
    issue_type: Option<i64>,
}

impl CandidateTerms {
    pub(super) fn attributes(&self) -> Vec<i64> {
        let mut attributes = vec![self.ty, self.status, self.identifier];
        attributes.extend(self.label);
        attributes.extend(self.edge);
        attributes.extend(self.issue_type);
        attributes
    }

    pub(super) fn status_terms(&self) -> StatusTerms {
        StatusTerms {
            item: Some((self.ty, self.action)),
            issue_type: self.issue_type,
            status: Some(self.status),
        }
    }
}

/// What the ready selection needs of the project graph, held per entity. The
/// state of one entity comes from that entity's own facts alone, so a commit
/// changes it by re-reading the entities it touched ([`Self::replace`]), and
/// the result equals a new scan. Which item is blocked depends on other
/// entities, so that is never held: [`Self::ready`] joins it on every read
/// after a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Candidates {
    terms: CandidateTerms,
    actions: HashSet<i64>,
    open: HashSet<i64>,
    /// Entities with a nonterminal status: they block what depends on them.
    blocking: HashSet<i64>,
    /// Entities with the reserved deploy label.
    reserved: HashSet<i64>,
    edges: HashMap<i64, Vec<i64>>,
    ids: HashMap<i64, Vec<String>>,
}

impl Candidates {
    pub(super) fn from_facts(terms: CandidateTerms, facts: &[quipu::types::Fact]) -> Self {
        let mut new = Self {
            terms,
            actions: HashSet::new(),
            open: HashSet::new(),
            blocking: HashSet::new(),
            reserved: HashSet::new(),
            edges: HashMap::new(),
            ids: HashMap::new(),
        };
        new.add(facts);
        new
    }

    pub(super) fn terms(&self) -> &CandidateTerms {
        &self.terms
    }

    fn add(&mut self, facts: &[quipu::types::Fact]) {
        let terms = &self.terms;
        for fact in facts {
            if fact.attribute == terms.ty && fact.value == Value::Ref(terms.action) {
                self.actions.insert(fact.entity);
            } else if fact.attribute == terms.status {
                if matches!(&fact.value, Value::Str(s) if s == "open") {
                    self.open.insert(fact.entity);
                }
                // Any nonterminal status blocks, even alongside a terminal
                // one. A missing status produces no blocker join.
                if !matches!(&fact.value, Value::Str(s) if s == "closed" || s == "tombstone") {
                    self.blocking.insert(fact.entity);
                }
            } else if Some(fact.attribute) == terms.label {
                if matches!(&fact.value, Value::Str(s) if s == vocab::DEPLOY_OPERATION) {
                    self.reserved.insert(fact.entity);
                }
            } else if Some(fact.attribute) == terms.edge {
                if let Value::Ref(target) = fact.value {
                    self.edges.entry(fact.entity).or_default().push(target);
                }
            } else if fact.attribute == terms.identifier {
                if let Value::Str(id) = &fact.value {
                    self.ids.entry(fact.entity).or_default().push(id.clone());
                }
            }
        }
    }

    /// Put `facts`, all that `entities` now hold, in place of what was held.
    pub(super) fn replace(&mut self, entities: &[i64], facts: &[quipu::types::Fact]) {
        for entity in entities {
            self.actions.remove(entity);
            self.open.remove(entity);
            self.blocking.remove(entity);
            self.reserved.remove(entity);
            self.edges.remove(entity);
            self.ids.remove(entity);
        }
        self.add(facts);
    }

    fn ready(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .open
            .iter()
            .filter(|e| self.actions.contains(e) && !self.reserved.contains(e))
            .filter(|e| {
                self.edges
                    .get(e)
                    .is_none_or(|targets| !targets.iter().any(|t| self.blocking.contains(t)))
            })
            .filter_map(|e| self.ids.get(e))
            .flatten()
            .cloned()
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }
}

impl QuipuBackend {
    /// The terms of the project graph, or `None` when it cannot hold an item.
    pub(super) fn candidate_terms(&self) -> Result<Option<CandidateTerms>> {
        let store = &self.store;
        let (Some(ty), Some(action), Some(status), Some(identifier)) = (
            store.lookup(vocab::RDF_TYPE)?,
            store.lookup(&term::work_item())?,
            store.lookup(&term::status())?,
            store.lookup(&term::identifier())?,
        ) else {
            return Ok(None);
        };
        Ok(Some(CandidateTerms {
            ty,
            action,
            status,
            identifier,
            label: store.lookup(&term::label())?,
            edge: store.lookup(&term::blocked_on())?,
            issue_type: store.lookup(&term::issue_type())?,
        }))
    }

    /// Mirror ready_ids_current on the verified local head. Only candidate
    /// IDs survive a read. Gates, time-dependent filters and ranking still
    /// run on every request, before pagination.
    ///
    /// The same scan also reads the issue type and leaves a [`StatusIndex`] for
    /// the deferred, blocked and footer selections of this transaction head.
    /// Later commits keep both up to date (see `read_memo`), so the whole
    /// graph is scanned once and not once per commit.
    pub(super) fn replica_ready_ids(&self) -> Result<Vec<String>> {
        if let Some(ids) = self.memo().and_then(|memo| memo.ready()) {
            return Ok(ids);
        }
        let store = &self.store;
        let head = store.transaction_head()?;
        let held = self.memo().and_then(|memo| memo.candidates(head));
        let candidates = if let Some(held) = held {
            held
        } else {
            let (Some(graph), Some(terms)) =
                (store.lookup(&self.graph_iri)?, self.candidate_terms()?)
            else {
                return Ok(Vec::new());
            };
            let facts = {
                let _phase = self.phase(ReadPhase::SelectionQuery);
                store.current_facts_for_attributes_in_graph(&terms.attributes(), graph)?
            };
            let _phase = self.phase(ReadPhase::SelectionDecode);
            let index = Arc::new(StatusIndex::from_facts(&facts, terms.status_terms()));
            let candidates = Arc::new(Candidates::from_facts(terms, &facts));
            // One statement reads one cut; an unmoved head names which one.
            if store.transaction_head()? == head {
                if let Some(mut memo) = self.memo() {
                    memo.put_index(head, &self.graph_iri, index);
                    memo.put_candidates(head, candidates.clone());
                }
            }
            candidates
        };
        let _phase = self.phase(ReadPhase::SelectionDecode);
        let ids = candidates.ready();
        if let Some(mut memo) = self.memo() {
            memo.put_ready(&ids);
        }
        Ok(ids)
    }
}
