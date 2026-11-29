//! Advisory operator-directive evidence. Unknown always preserves ordinary order.
use crate::{backend::Backend, model::Seed, vocab};
use serde_json::Value;
use std::collections::BTreeSet;

pub const MAX_CANDIDATES: usize = 256;
const A: &str = "http://aegis.gastown.local/ontology/";

/// One bounded request, never a lookup per item. Property-path evaluation is
/// cycle-safe; the candidate/result bounds and transport bound remain in force.
pub fn query(graph: &str, ids: &BTreeSet<String>) -> Option<String> {
    if ids.is_empty()
        || ids.len() > MAX_CANDIDATES
        || crate::blockers::condition::validate_iri(graph).is_err()
        || ids.iter().any(|id| {
            id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
        })
    {
        return None;
    }
    let values = ids
        .iter()
        .map(|id| format!("(\"{id}\" <{}> <{A}{id}>)", vocab::item_iri(id)))
        .collect::<Vec<_>>()
        .join(" ");
    Some(format!(
        r#"SELECT DISTINCT ?id WHERE {{ VALUES (?id ?item ?direct) {{ {values} }} {{ {{ ?directive a <{A}Directive> ; <{A}directiveKind> "operator" ; <{A}trackedBy> ?direct . }} UNION {{ GRAPH <{graph}> {{ ?item <{}>+ ?epic . ?epic a <https://schema.org/Action> ; <{}> "epic" ; <{}> ?epic_id . FILTER(isLiteral(?epic_id) && sameTerm(?epic_id, STR(?epic_id))) FILTER(STR(?epic) = CONCAT("https://seeds.local/item/", STR(?epic_id))) }} FILTER NOT EXISTS {{ GRAPH <{graph}> {{ ?item <https://schema.org/isPartOf>* ?via . ?via <https://schema.org/isPartOf>* ?epic . }} GRAPH <{graph}#seeds-ephemeral> {{ ?via ?shadow_p ?shadow_o }} }} BIND(IRI(CONCAT("{A}", STR(?epic_id))) AS ?target) ?directive a <{A}Directive> ; <{A}directiveKind> "operator" ; <{A}trackedBy> ?target . }} }} }} LIMIT {}"#,
        vocab::term::child_of(),
        vocab::term::issue_type(),
        vocab::term::identifier(),
        MAX_CANDIDATES + 1
    ))
}

pub fn decode(value: &Value, candidates: &BTreeSet<String>) -> Option<BTreeSet<String>> {
    if value.get("rows").is_some() {
        if value.get("truncated") != Some(&Value::Bool(false))
            || value.get("error").is_some()
            || value
                .get("partial")
                .is_some_and(|v| v != &Value::Bool(false))
        {
            return None;
        }
        let rows = value.get("rows")?.as_array()?;
        if rows.len() > MAX_CANDIDATES || value.get("count")?.as_u64()? != rows.len() as u64 {
            return None;
        }
        let mut result = BTreeSet::new();
        for row in rows {
            if row.as_object()?.len() != 1 {
                return None;
            }
            let id = row.get("id")?.as_str()?;
            if !candidates.contains(id) {
                return None;
            }
            result.insert(id.to_string());
        }
        return Some(result);
    }
    if value.get("head")? != &serde_json::json!({"vars":["id"]})
        || value.get("error").is_some()
        || value
            .get("truncated")
            .is_some_and(|v| v != &Value::Bool(false))
        || value
            .get("partial")
            .is_some_and(|v| v != &Value::Bool(false))
    {
        return None;
    }
    let rows = value.get("results")?.get("bindings")?.as_array()?;
    if rows.len() > MAX_CANDIDATES {
        return None;
    }
    let mut result = BTreeSet::new();
    for row in rows {
        if row.as_object()?.len() != 1 {
            return None;
        }
        let cell = row.get("id")?;
        if cell.get("type")?.as_str()? != "literal"
            || cell.get("xml:lang").is_some()
            || cell
                .get("datatype")
                .is_some_and(|v| v.as_str() != Some("http://www.w3.org/2001/XMLSchema#string"))
        {
            return None;
        }
        let id = cell.get("value")?.as_str()?;
        if !candidates.contains(id) {
            return None;
        }
        result.insert(id.to_string());
    }
    Some(result)
}

pub fn evidence(b: &dyn Backend, seeds: &[Seed], at: Option<u64>) -> BTreeSet<String> {
    // Never blend present operator evidence into a historical answer.
    if at.is_some() {
        return BTreeSet::new();
    }
    let read = || {
        let candidates = seeds.iter().map(|s| s.id.clone()).collect();
        let text = query(b.project_graph()?, &candidates)?;
        let value = b.directive_rank_query(&text).ok()?;
        decode(&value, &candidates)
    };
    read().unwrap_or_default()
}

/// Called only after ordinary rank validation, before paging.
pub fn order(seeds: &mut [Seed], boosted: &BTreeSet<String>) {
    if boosted.is_empty() {
        return;
    }
    seeds.sort_by_key(|s| {
        (
            s.priority,
            s.rank.is_none(),
            s.rank.as_deref().and_then(|r| crate::rank::parse(r).ok()),
            !boosted.contains(&s.id),
            s.rank.is_some() && s.due_at.is_none(),
            s.rank.as_ref().and(s.due_at.as_ref()).cloned(),
            s.created_at.clone(),
            s.id.clone(),
        )
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    fn seed(id: &str, priority: u8, rank: Option<&str>) -> Seed {
        Seed {
            id: id.into(),
            priority,
            rank: rank.map(str::to_string),
            ..Default::default()
        }
    }
    #[test]
    fn boost_breaks_ties_but_never_priority_or_explicit_rank() {
        let mut rows = vec![
            seed("plain", 2, Some("1")),
            seed("operator", 2, Some("1")),
            seed("earlier", 2, Some("0")),
            seed("urgent", 1, None),
        ];
        order(&mut rows, &["operator".to_string()].into());
        assert_eq!(
            rows.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["urgent", "earlier", "operator", "plain"]
        );
    }
    #[test]
    fn unknown_is_exactly_the_old_order() {
        let mut rows = vec![seed("z", 2, None), seed("a", 2, None)];
        let before = rows.clone();
        order(&mut rows, &BTreeSet::new());
        assert_eq!(rows, before);
    }
    #[test]
    fn incomplete_or_foreign_rows_are_not_evidence() {
        let ids = ["one".to_string()].into();
        let mut value = serde_json::json!({"head":{"vars":["id"]},"results":{"bindings":[{"id":{"type":"literal","value":"one"}}]}});
        assert_eq!(decode(&value, &ids), Some(ids.clone()));
        value["truncated"] = true.into();
        assert_eq!(decode(&value, &ids), None);
        value["truncated"] = false.into();
        value["results"]["bindings"][0]["id"]["value"] = "foreign".into();
        assert_eq!(decode(&value, &ids), None);
    }
    #[test]
    fn request_is_bounded_and_uses_explicit_operator_evidence() {
        let ids = ["one".to_string()].into();
        let q = query("urn:project", &ids).unwrap();
        assert!(q.contains("directiveKind> \"operator\""));
        assert!(q.contains("LIMIT 257"));
        assert!(q.contains("isPartOf>+"));
        assert!(query(
            "urn:project",
            &(0..257).map(|i| format!("id-{i}")).collect()
        )
        .is_none());
        assert!(query("urn:project", &["bad>".to_string()].into()).is_none());
    }
    struct Fixture {
        snap: crate::model::Snapshot,
        fail: bool,
        reads: std::cell::Cell<usize>,
    }
    impl Backend for Fixture {
        fn project_graph(&self) -> Option<&str> {
            Some("urn:project")
        }
        fn snapshot(&self, _: Option<u64>) -> crate::error::Result<crate::model::Snapshot> {
            Ok(self.snap.clone())
        }
        fn ready_ids(&self, _: Option<u64>) -> crate::error::Result<Vec<String>> {
            Ok(self.snap.seeds.keys().cloned().collect())
        }
        fn commit(
            &mut self,
            _: &crate::backend::WriteBatch,
            _: &crate::backend::Ctx,
        ) -> crate::error::Result<u64> {
            Err(crate::error::SdError::refused("read-only fixture"))
        }
        fn claims_of(&self, _: &str) -> crate::error::Result<Vec<(u64, crate::backend::Claims)>> {
            Ok(vec![])
        }
        fn directive_rank_query(&self, _: &str) -> crate::error::Result<Value> {
            self.reads.set(self.reads.get() + 1);
            if self.fail {
                return Err(crate::error::SdError::failed("fixture read refused"));
            }
            Ok(
                serde_json::json!({"head":{"vars":["id"]},"results":{"bindings":[{"id":{"type":"literal","value":"operator"}}]}}),
            )
        }
    }
    #[test]
    fn ready_reads_once_before_limit_and_read_failure_never_fails_ready() {
        let mut snap = crate::model::Snapshot::default();
        for (id, created) in [
            ("plain", "2020-01-01T00:00:00Z"),
            ("operator", "2021-01-01T00:00:00Z"),
        ] {
            let mut row = seed(id, 2, None);
            row.status = "open".into();
            row.issue_type = "task".into();
            row.created_at = created.into();
            snap.seeds.insert(id.into(), row);
        }
        let ctx = crate::backend::Ctx {
            now: "2026-01-01T00:00:00Z".into(),
            actor: "test".into(),
            prefix: "test".into(),
            claims: Default::default(),
        };
        for fail in [false, true] {
            let fixture = Fixture {
                snap: snap.clone(),
                fail,
                reads: std::cell::Cell::new(0),
            };
            let page = crate::engine::ready(
                &fixture,
                &ctx,
                &crate::engine::ReadyReq {
                    limit: Some(1),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
            assert_eq!(page.total, 2);
            assert_eq!(page.issues[0].id, if fail { "plain" } else { "operator" });
            assert_eq!(fixture.reads.get(), 1);
        }
    }

    #[test]
    fn historical_and_over_bound_candidates_skip_advisory_reads() {
        let fixture = Fixture {
            snap: Default::default(),
            fail: false,
            reads: std::cell::Cell::new(0),
        };
        let rows = vec![seed("operator", 2, None)];
        assert!(evidence(&fixture, &rows, Some(1)).is_empty());
        let rows: Vec<_> = (0..=MAX_CANDIDATES)
            .map(|i| seed(&format!("item-{i}"), 2, None))
            .collect();
        assert!(evidence(&fixture, &rows, None).is_empty());
        assert!(evidence(&fixture, &[], None).is_empty());
        assert_eq!(fixture.reads.get(), 0);
    }

    #[test]
    fn alternate_ready_sorts_do_not_read_operator_evidence() {
        let mut snap = crate::model::Snapshot::default();
        for (id, created) in [
            ("plain", "2020-01-01T00:00:00Z"),
            ("operator", "2021-01-01T00:00:00Z"),
        ] {
            let mut row = seed(id, 2, None);
            row.status = "open".into();
            row.issue_type = "task".into();
            row.created_at = created.into();
            snap.seeds.insert(id.into(), row);
        }
        let fixture = Fixture {
            snap,
            fail: false,
            reads: std::cell::Cell::new(0),
        };
        let ctx = crate::backend::Ctx {
            now: "2026-01-01T00:00:00Z".into(),
            actor: "test".into(),
            prefix: "test".into(),
            claims: Default::default(),
        };
        for sort in ["priority", "oldest", "hybrid"] {
            let page = crate::engine::ready(
                &fixture,
                &ctx,
                &crate::engine::ReadyReq {
                    sort: Some(sort.into()),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
            assert_eq!(page.issues[0].id, "plain", "{sort}");
        }
        assert_eq!(fixture.reads.get(), 0);
    }
}
