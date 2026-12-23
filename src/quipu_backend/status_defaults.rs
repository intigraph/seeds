//! Current local status presence, without a correlated absence scan per seed.
use super::*;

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
    /// Both hidden kinds share a status filter and a single graph read.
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
        let subjects = self.status_subjects_store(graph, q, hidden_only)?;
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
        let (attribute, class) = if hidden_only {
            (self.store.lookup(&term::issue_type())?, None)
        } else {
            let Some(class) = self.store.lookup(&term::work_item())? else {
                return Ok(BTreeSet::new());
            };
            (self.store.lookup(vocab::RDF_TYPE)?, Some(class))
        };
        let Some(ty) = attribute else {
            return Ok(BTreeSet::new());
        };
        let status = self.store.lookup(&term::status())?;
        let mut attributes = vec![ty];
        attributes.extend(status);
        let mut items = BTreeSet::new();
        let mut explicit = BTreeSet::new();
        let mut matches = BTreeSet::new();
        let accepts = |value: &str| {
            q.statuses.as_ref().is_none_or(|wanted| {
                wanted.contains(value)
                    || (q.other_statuses && !crate::model::STATUSES.contains(&value))
            })
        };
        for fact in self
            .store
            .current_facts_for_attributes_in_graph(&attributes, g)?
        {
            if fact.attribute == ty
                && match class {
                    Some(id) => fact.value == Value::Ref(id),
                    None => {
                        matches!(&fact.value, Value::Str(kind) if matches!(kind.as_str(), "ask" | "ops" | "haul"))
                    }
                }
            {
                items.insert(fact.entity);
            }
            if Some(fact.attribute) == status {
                if let Value::Str(value) = &fact.value {
                    explicit.insert(fact.entity);
                    if accepts(value) {
                        matches.insert(fact.entity);
                    }
                }
            }
        }
        let mut subjects = BTreeSet::new();
        for entity in items {
            if matches.contains(&entity) || (!explicit.contains(&entity) && accepts("open")) {
                subjects.insert(self.store.resolve(entity)?);
            }
        }
        Ok(subjects)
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
}
