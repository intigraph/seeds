//! Candidate selection for a single-writer board projection.
use super::status_defaults::{StatusIndex, StatusTerms};
use super::*;
use std::collections::HashSet;

impl QuipuBackend {
    /// Mirror ready_ids_current on the verified local head. Only candidate
    /// IDs survive a read. Gates, time-dependent filters and ranking still
    /// run on every request, before pagination.
    ///
    /// The same scan also reads the issue type and leaves a [`StatusIndex`] for
    /// the deferred, blocked and footer selections of this transaction head.
    pub(super) fn replica_ready_ids(&self) -> Result<Vec<String>> {
        if let Some(ids) = self.memo().and_then(|memo| memo.ready()) {
            return Ok(ids);
        }
        let store = &self.store;
        let (Some(graph), Some(ty), Some(action), Some(status), Some(identifier)) = (
            store.lookup(&self.graph_iri)?,
            store.lookup(vocab::RDF_TYPE)?,
            store.lookup(&term::work_item())?,
            store.lookup(&term::status())?,
            store.lookup(&term::identifier())?,
        ) else {
            return Ok(Vec::new());
        };
        let label = store.lookup(&term::label())?;
        let edge = store.lookup(&term::blocked_on())?;
        let issue_type = store.lookup(&term::issue_type())?;
        let head = store.transaction_head()?;
        let facts = {
            let _phase = self.phase(ReadPhase::SelectionQuery);
            let mut attrs = vec![ty, status, identifier];
            attrs.extend(label);
            attrs.extend(edge);
            attrs.extend(issue_type);
            store.current_facts_for_attributes_in_graph(&attrs, graph)?
        };
        let _phase = self.phase(ReadPhase::SelectionDecode);
        // One statement reads one cut; an unmoved head names which one.
        if store.transaction_head()? == head {
            let terms = StatusTerms {
                item: Some((ty, action)),
                issue_type,
                status: Some(status),
            };
            let index = std::sync::Arc::new(StatusIndex::from_facts(&facts, &terms));
            if let Some(mut memo) = self.memo() {
                memo.put_index(head, &self.graph_iri, index);
            }
        }
        let mut actions = HashSet::new();
        let mut open = HashSet::new();
        let mut blocking = HashSet::new();
        let mut excluded = HashSet::new();
        for fact in &facts {
            if fact.attribute == ty && fact.value == Value::Ref(action) {
                actions.insert(fact.entity);
            } else if fact.attribute == status {
                if matches!(&fact.value, Value::Str(s) if s == "open") {
                    open.insert(fact.entity);
                }
                // Any nonterminal status blocks, even alongside a terminal
                // one. A missing status produces no blocker join.
                if !matches!(&fact.value, Value::Str(s) if s == "closed" || s == "tombstone") {
                    blocking.insert(fact.entity);
                }
            } else if Some(fact.attribute) == label
                && matches!(&fact.value, Value::Str(s) if s == vocab::DEPLOY_OPERATION)
            {
                excluded.insert(fact.entity);
            }
        }
        for fact in &facts {
            if Some(fact.attribute) == edge
                && matches!(&fact.value, Value::Ref(target) if blocking.contains(target))
            {
                excluded.insert(fact.entity);
            }
        }
        let mut ids = Vec::new();
        for fact in facts {
            if fact.attribute == identifier
                && open.contains(&fact.entity)
                && actions.contains(&fact.entity)
                && !excluded.contains(&fact.entity)
            {
                if let Value::Str(id) = fact.value {
                    ids.push(id);
                }
            }
        }
        ids.sort();
        ids.dedup();
        if let Some(mut memo) = self.memo() {
            memo.put_ready(&ids);
        }
        Ok(ids)
    }
}
