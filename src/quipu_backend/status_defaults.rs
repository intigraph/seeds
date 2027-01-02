//! Current local status presence, without a correlated absence scan per seed.
use super::*;
use std::collections::HashSet;
use std::sync::Arc;

/// The interned terms a [`StatusIndex`] is decoded with. An absent term is one
/// the store never interned, so no fact can carry it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StatusTerms {
    /// `rdf:type` and the WorkItem class.
    pub(super) item: Option<(i64, i64)>,
    pub(super) issue_type: Option<i64>,
    pub(super) status: Option<i64>,
}

impl StatusTerms {
    pub(super) fn attributes(&self) -> Vec<i64> {
        let mut attributes: Vec<i64> = self.item.iter().map(|(ty, _)| *ty).collect();
        attributes.extend(self.issue_type);
        attributes.extend(self.status);
        attributes
    }
}

/// Which entities of ONE graph carry which status, decoded from one attribute
/// scan. It answers every status selection a ready read makes: deferred,
/// blocked and the hidden-kind footer. It holds stored facts only, so whether
/// a deferral or gate has lapsed is still decided per request.
///
/// What it holds of one entity comes from that entity's facts alone, so after a
/// commit [`Self::replace`] for the touched entities equals a new scan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StatusIndex {
    terms: StatusTerms,
    items: HashSet<i64>,
    hidden: HashSet<i64>,
    /// Entities with a plain literal status; the others read as `open`.
    explicit: HashSet<i64>,
    /// An entity with several statuses is under each of them (a superset).
    by_status: BTreeMap<String, HashSet<i64>>,
}

impl StatusIndex {
    pub(super) fn from_facts(facts: &[quipu::types::Fact], terms: StatusTerms) -> Self {
        let mut index = Self {
            terms,
            ..Self::default()
        };
        index.add(facts);
        index
    }

    pub(super) fn terms(&self) -> &StatusTerms {
        &self.terms
    }

    fn add(&mut self, facts: &[quipu::types::Fact]) {
        for fact in facts {
            if self
                .terms
                .item
                .is_some_and(|(ty, class)| fact.attribute == ty && fact.value == Value::Ref(class))
            {
                self.items.insert(fact.entity);
            }
            if Some(fact.attribute) == self.terms.issue_type
                && matches!(&fact.value, Value::Str(kind) if matches!(kind.as_str(), "ask" | "ops" | "haul"))
            {
                self.hidden.insert(fact.entity);
            }
            if Some(fact.attribute) == self.terms.status {
                if let Value::Str(value) = &fact.value {
                    self.explicit.insert(fact.entity);
                    if let Some(entities) = self.by_status.get_mut(value) {
                        entities.insert(fact.entity);
                    } else {
                        self.by_status
                            .insert(value.clone(), HashSet::from([fact.entity]));
                    }
                }
            }
        }
    }

    /// Put `facts`, all that `entities` now hold, in place of what was held.
    pub(super) fn replace(&mut self, entities: &[i64], facts: &[quipu::types::Fact]) {
        for entity in entities {
            self.items.remove(entity);
            self.hidden.remove(entity);
            self.explicit.remove(entity);
            for held in self.by_status.values_mut() {
                held.remove(entity);
            }
        }
        self.by_status.retain(|_, held| !held.is_empty());
        self.add(facts);
    }

    /// Entities matching the status part of `q`, among WorkItems or, for the
    /// footer, among the hidden kinds.
    fn select(&self, q: &crate::backend::SeedQuery, hidden_only: bool) -> BTreeSet<i64> {
        let accepts = |value: &str| {
            q.statuses.as_ref().is_none_or(|wanted| {
                wanted.contains(value)
                    || (q.other_statuses && !crate::model::STATUSES.contains(&value))
            })
        };
        let members = if hidden_only {
            &self.hidden
        } else {
            &self.items
        };
        let mut selected: BTreeSet<i64> = self
            .by_status
            .iter()
            .filter(|(value, _)| accepts(value))
            .flat_map(|(_, entities)| entities)
            .copied()
            .filter(|entity| members.contains(entity))
            .collect();
        if accepts("open") {
            selected.extend(members.difference(&self.explicit));
        }
        selected
    }
}

impl QuipuBackend {
    /// Status-only current selections need no SPARQL join. Read the type and
    /// status indexes together, including missing/non-plain status defaults.
    /// Return a superset when external writers supplied multiple statuses;
    /// the engine still applies its exact filter after hydration.
    pub(super) fn status_subjects(
        &self,
        graph: &str,
        q: &crate::backend::SeedQuery,
    ) -> Result<BTreeSet<String>> {
        self.indexed_subjects(graph, q, false)
    }

    /// For footer counts the issue type index replaces the WorkItem index.
    /// All hidden kinds share a status filter and a single graph read.
    pub(super) fn indexed_subjects(
        &self,
        graph: &str,
        q: &crate::backend::SeedQuery,
        hidden_only: bool,
    ) -> Result<BTreeSet<String>> {
        let key = (
            graph.to_string(),
            format!("{hidden_only}/{:?}/{}", q.statuses, q.other_statuses),
        );
        if let Some(hit) = self.memo().and_then(|m| m.status(&key)) {
            return Ok(hit.as_ref().clone());
        }
        let subjects = match self.shared_status_index(graph)? {
            Some(index) => self.resolve_subjects(index.select(q, hidden_only))?,
            None => self.status_subjects_store(graph, q, hidden_only)?,
        };
        if let Some(mut m) = self.memo() {
            m.put_status(key, std::sync::Arc::new(subjects.clone()));
        }
        Ok(subjects)
    }

    fn status_subjects_store(
        &self,
        graph: &str,
        q: &crate::backend::SeedQuery,
        hidden_only: bool,
    ) -> Result<BTreeSet<String>> {
        let _phase = self.phase(ReadPhase::SelectionQuery);
        let Some(g) = self.store.lookup(graph)? else {
            return Ok(BTreeSet::new());
        };
        let mut terms = StatusTerms {
            item: None,
            issue_type: None,
            status: self.store.lookup(&term::status())?,
        };
        let member = if hidden_only {
            terms.issue_type = self.store.lookup(&term::issue_type())?;
            terms.issue_type
        } else {
            terms.item = self
                .store
                .lookup(vocab::RDF_TYPE)?
                .zip(self.store.lookup(&term::work_item())?);
            terms.item.map(|(ty, _)| ty)
        };
        let Some(member) = member else {
            return Ok(BTreeSet::new());
        };
        let mut attributes = vec![member];
        attributes.extend(terms.status);
        let facts = self
            .store
            .current_facts_for_attributes_in_graph(&attributes, g)?;
        self.resolve_subjects(StatusIndex::from_facts(&facts, terms).select(q, hidden_only))
    }

    fn resolve_subjects(&self, entities: BTreeSet<i64>) -> Result<BTreeSet<String>> {
        let mut subjects = BTreeSet::new();
        for entity in entities {
            subjects.insert(self.store.resolve(entity)?);
        }
        Ok(subjects)
    }

    /// The terms of an index shared by every status selection of a graph.
    pub(super) fn status_terms(&self) -> Result<StatusTerms> {
        Ok(StatusTerms {
            item: self
                .store
                .lookup(vocab::RDF_TYPE)?
                .zip(self.store.lookup(&term::work_item())?),
            issue_type: self.store.lookup(&term::issue_type())?,
            status: self.store.lookup(&term::status())?,
        })
    }

    /// The status index a ready read already paid for at this exact transaction
    /// head, or `None`: then the caller scans for itself, as it always did. The
    /// project graph's index comes with the ready candidates; the ephemeral
    /// graph is read once beside it. A moved head never answers from the old cut.
    fn shared_status_index(&self, graph: &str) -> Result<Option<Arc<StatusIndex>>> {
        let Some(head) = self.memo().and_then(|m| m.index_head()) else {
            return Ok(None);
        };
        if self.store.transaction_head()? != head {
            return Ok(None);
        }
        if let Some(index) = self.memo().and_then(|m| m.index(graph)) {
            return Ok(Some(index));
        }
        let index = match self.store.lookup(graph)? {
            None => StatusIndex::default(),
            Some(g) => {
                let _phase = self.phase(ReadPhase::SelectionQuery);
                let terms = self.status_terms()?;
                let facts = self
                    .store
                    .current_facts_for_attributes_in_graph(&terms.attributes(), g)?;
                StatusIndex::from_facts(&facts, terms)
            }
        };
        if self.store.transaction_head()? != head {
            return Ok(None);
        }
        let index = Arc::new(index);
        if let Some(mut memo) = self.memo() {
            memo.put_index(head, graph, index.clone());
        }
        Ok(Some(index))
    }

    /// Whether a WorkItem lacks a plain status literal, which reads as `open`.
    /// No cache: a newly applied external write changes the next selection.
    /// The caller validates the local transaction cut after selection; attached
    /// stores cannot use this probe to establish absence across files.
    pub(super) fn has_default_status_candidates(&self, graph: &str) -> Result<bool> {
        let _phase = self.phase(ReadPhase::SelectionQuery);
        let Some(g) = self.store.lookup(graph)? else {
            return Ok(false);
        };
        let Some(ty) = self.store.lookup(vocab::RDF_TYPE)? else {
            return Ok(false);
        };
        let Some(class) = self.store.lookup(&term::work_item())? else {
            return Ok(false);
        };
        let status = self.store.lookup(&term::status())?;
        let mut attributes = vec![ty];
        if let Some(status) = status {
            attributes.push(status);
        }
        let mut items = BTreeSet::new();
        let mut explicit = BTreeSet::new();
        for fact in self
            .store
            .current_facts_for_attributes_in_graph(&attributes, g)?
        {
            if fact.attribute == ty && fact.value == Value::Ref(class) {
                items.insert(fact.entity);
            }
            if Some(fact.attribute) == status && matches!(fact.value, Value::Str(_)) {
                explicit.insert(fact.entity);
            }
        }
        Ok(items.iter().any(|item| !explicit.contains(item)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_probe_preserves_selection_with_external_statuses() {
        let mut backend = QuipuBackend::read_only(Store::open_in_memory().unwrap(), "urn:board");
        let graph = backend.store_mut().graph_create("urn:board").unwrap();
        let ty = backend.store_mut().intern(vocab::RDF_TYPE).unwrap();
        let class = backend.store_mut().intern(&term::work_item()).unwrap();
        let status = backend.store_mut().intern(&term::status()).unwrap();
        for (n, value) in [
            Some(Value::Str("closed".into())),
            Some(Value::Str("open".into())),
            Some(Value::Str("external".into())),
            None,
            Some(Value::Int(2)),
            Some(Value::Lang {
                lexical: "closed".into(),
                lang: "en".into(),
            }),
        ]
        .into_iter()
        .enumerate()
        {
            let entity = backend
                .store_mut()
                .intern(&format!("urn:item:{n}"))
                .unwrap();
            let mut facts = vec![(ty, Value::Ref(class))];
            if let Some(value) = value {
                facts.push((status, value));
            }
            let datums: Vec<_> = facts
                .into_iter()
                .map(|(attribute, value)| Datum {
                    entity,
                    attribute,
                    value,
                    valid_from: "2026-01-01T00:00:00Z".into(),
                    valid_to: None,
                    op: Op::Assert,
                })
                .collect();
            backend
                .store_mut()
                .transact_to_graph(&datums, "2026-01-01T00:00:00Z", None, None, graph)
                .unwrap();
            for other_statuses in [false, true] {
                let query = crate::backend::SeedQuery {
                    statuses: Some(["open".into()].into()),
                    other_statuses,
                    ..Default::default()
                };
                let expected = backend
                    .subjects_matching("urn:board", &vocab::seed_query_pattern(&query).unwrap())
                    .unwrap();
                assert_eq!(
                    expected,
                    backend.status_subjects("urn:board", &query).unwrap()
                );
                let pattern = vocab::seed_query_pattern_var_with_status_defaults(
                    &query,
                    "?s",
                    backend.has_default_status_candidates("urn:board").unwrap(),
                )
                .unwrap();
                assert_eq!(
                    expected,
                    backend.subjects_matching("urn:board", &pattern).unwrap()
                );
            }
        }
    }

    #[test]
    fn status_presence_is_graph_local_current_and_plain_literal_only() {
        let mut backend = QuipuBackend::read_only(Store::open_in_memory().unwrap(), "urn:board");
        assert!(!backend.has_default_status_candidates("urn:absent").unwrap());
        let g = backend.store_mut().graph_create("urn:board").unwrap();
        let other = backend.store_mut().graph_create("urn:other").unwrap();
        let entity = backend.store_mut().intern("urn:seed").unwrap();
        let ty = backend.store_mut().intern(vocab::RDF_TYPE).unwrap();
        let class = backend.store_mut().intern(&term::work_item()).unwrap();
        let status = backend.store_mut().intern(&term::status()).unwrap();
        let datum = |attribute, value, op| Datum {
            entity,
            attribute,
            value,
            valid_from: "2026-01-01T00:00:00Z".into(),
            valid_to: None,
            op,
        };
        let apply = |backend: &mut QuipuBackend, graph, facts: Vec<Datum>| {
            backend
                .store_mut()
                .transact_to_graph(&facts, "2026-01-01T00:00:00Z", None, None, graph)
                .unwrap();
        };
        apply(
            &mut backend,
            g,
            vec![datum(ty, Value::Ref(class), Op::Assert)],
        );
        assert!(backend.has_default_status_candidates("urn:board").unwrap());
        apply(
            &mut backend,
            other,
            vec![datum(status, Value::Str("closed".into()), Op::Assert)],
        );
        assert!(backend.has_default_status_candidates("urn:board").unwrap());
        for value in [
            Value::Int(1),
            Value::Lang {
                lexical: "open".into(),
                lang: "en".into(),
            },
        ] {
            apply(&mut backend, g, vec![datum(status, value, Op::Assert)]);
            assert!(backend.has_default_status_candidates("urn:board").unwrap());
        }
        let plain = Value::Str("closed".into());
        apply(
            &mut backend,
            g,
            vec![datum(status, plain.clone(), Op::Assert)],
        );
        assert!(!backend.has_default_status_candidates("urn:board").unwrap());
        apply(&mut backend, g, vec![datum(status, plain, Op::Retract)]);
        assert!(backend.has_default_status_candidates("urn:board").unwrap());
    }

    /// Replacing what one entity holds equals a new scan, in both indexes that
    /// a commit changes in place.
    #[test]
    fn a_replaced_entity_leaves_the_indexes_as_a_new_scan_would() {
        use super::super::ready_index::Candidates;

        let mut backend = QuipuBackend::read_only(Store::open_in_memory().unwrap(), "urn:board");
        let g = backend.store_mut().graph_create("urn:board").unwrap();
        let store = backend.store();
        let term = |iri: &str| store.intern(iri).unwrap();
        let class = Value::Ref(term(&term::work_item()));
        let (one, two) = (term("urn:one"), term("urn:two"));
        let text = |s: &str| Value::Str(s.into());
        let before = vec![
            (term(vocab::RDF_TYPE), class.clone()),
            (term(&term::identifier()), text("one")),
            (term(&term::status()), text("open")),
            (term(&term::status()), text("deferred")),
            (term(&term::issue_type()), text("ops")),
            (term(&term::label()), text(vocab::DEPLOY_OPERATION)),
            (term(&term::blocked_on()), Value::Ref(two)),
        ];
        let after = [
            vec![],
            vec![(term(&term::status()), text("closed"))],
            vec![
                (term(vocab::RDF_TYPE), class),
                (term(&term::identifier()), text("uno")),
                (term(&term::status()), text("blocked")),
            ],
            before[1..4].to_vec(),
            before.clone(),
        ];
        let write = |backend: &mut QuipuBackend, entity, facts: &[(i64, Value)], op| {
            let datums: Vec<_> = facts
                .iter()
                .map(|(attribute, value)| Datum {
                    entity,
                    attribute: *attribute,
                    value: value.clone(),
                    valid_from: "2026-01-01T00:00:00Z".into(),
                    valid_to: None,
                    op,
                })
                .collect();
            backend
                .store_mut()
                .transact_to_graph(&datums, "2026-01-01T00:00:00Z", None, None, g)
                .unwrap();
        };
        let scan = |backend: &QuipuBackend| {
            let terms = backend.candidate_terms().unwrap().unwrap();
            let facts = backend
                .store()
                .current_facts_for_attributes_in_graph(&terms.attributes(), g)
                .unwrap();
            let index = StatusIndex::from_facts(&facts, terms.status_terms());
            (index, Candidates::from_facts(terms, &facts), facts)
        };
        write(&mut backend, two, &before, Op::Assert);
        write(&mut backend, one, &before, Op::Assert);
        let (mut index, mut candidates, _) = scan(&backend);
        let mut held = before;
        for new in after {
            write(&mut backend, one, &held, Op::Retract);
            write(&mut backend, one, &new, Op::Assert);
            let (new_index, new_candidates, mut facts) = scan(&backend);
            facts.retain(|f| f.entity == one);
            index.replace(&[one], &facts);
            candidates.replace(&[one], &facts);
            assert_eq!(index, new_index, "{new:?}");
            assert_eq!(candidates, new_candidates, "{new:?}");
            held = new;
        }
    }
}
