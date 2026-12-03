//! Current local status presence, without a correlated absence scan per seed.
use super::*;

impl QuipuBackend {
    /// Whether the selection's missing-plain-status arm has any subjects.
    /// Use the evaluator itself: a raw fact scan is not an absence proof for
    /// the graph and literal semantics of a SPARQL selection. No cache: external
    /// writes change the next check. The caller validates the transaction cut.
    pub(super) fn has_default_status_candidates(&self, graph: &str) -> Result<bool> {
        let pattern = format!(
            "?s a <{}> FILTER NOT EXISTS {{ ?s <{}> ?status FILTER(isLiteral(?status) && sameTerm(?status, STR(?status))) }}",
            term::work_item(), term::status(),
        );
        Ok(!self.subjects_matching(graph, &pattern)?.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_status_shapes_preserve_selection() {
        for values in [
            vec![Value::Str("open".into())],
            vec![Value::Typed {
                lexical: "open".into(),
                datatype: "http://www.w3.org/2001/XMLSchema#string".into(),
            }],
            vec![Value::Lang {
                lexical: "open".into(),
                lang: "en".into(),
            }],
            vec![Value::Int(2)],
            vec![],
            vec![Value::Str("open".into()), Value::Str("closed".into())],
        ] {
            let mut backend =
                QuipuBackend::read_only(Store::open_in_memory().unwrap(), "urn:board");
            let g = backend.store_mut().graph_create("urn:board").unwrap();
            let e = backend.store_mut().intern("urn:item:sample").unwrap();
            let ty = backend.store_mut().intern(vocab::RDF_TYPE).unwrap();
            let class = backend.store_mut().intern(&term::work_item()).unwrap();
            let status = backend.store_mut().intern(&term::status()).unwrap();
            let label = backend.store_mut().intern(&term::label()).unwrap();
            let id = backend.store_mut().intern(&term::identifier()).unwrap();
            let mut facts = vec![
                (id, Value::Str("sample".into())),
                (ty, Value::Ref(class)),
                (label, Value::Str("blocked:human".into())),
            ];
            facts.extend(values.iter().cloned().map(|v| (status, v)));
            let datums: Vec<_> = facts
                .into_iter()
                .map(|(attribute, value)| Datum {
                    entity: e,
                    attribute,
                    value,
                    valid_from: "2026-01-01T00:00:00Z".into(),
                    valid_to: None,
                    op: Op::Assert,
                })
                .collect();
            backend
                .store_mut()
                .transact_to_graph(&datums, "2026-01-01T00:00:00Z", None, None, g)
                .unwrap();
            let q = crate::backend::SeedQuery {
                statuses: Some(["open".into()].into()),
                labels: ["blocked:human".into()].into(),
                ..Default::default()
            };
            let original = vocab::seed_query_pattern(&q).unwrap();
            let narrowed = vocab::seed_query_pattern_var_with_status_defaults(
                &q,
                "?s",
                backend.has_default_status_candidates("urn:board").unwrap(),
            )
            .unwrap();
            assert!(
                backend
                    .snapshot_where(&q)
                    .unwrap()
                    .seeds
                    .contains_key("sample"),
                "{values:?}"
            );
            assert_eq!(
                backend.subjects_matching("urn:board", &original).unwrap(),
                backend.subjects_matching("urn:board", &narrowed).unwrap(),
                "{values:?}"
            );
        }
    }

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
            Some(Value::Typed {
                lexical: "open".into(),
                datatype: "http://www.w3.org/2001/XMLSchema#string".into(),
            }),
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
