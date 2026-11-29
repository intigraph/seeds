//! Separate write authorization from post-commit dependency observation.
use super::*;
use base64::Engine as _;
use std::collections::BTreeSet;

impl Mode {
    /// Validate custody fields. Dependency mismatches are observations, never grants.
    pub(super) fn check_receipt(&self, receipt: &Value, tx: Option<u64>) -> Result<Value> {
        let owner = &receipt["owner"];
        let authorized = owner["write_authorized"]
            .as_array()
            .ok_or_else(|| invalid("receipt write authorization missing"))?;
        let names = authorized
            .iter()
            .map(|v| v.as_str().filter(|s| identifier(s)))
            .collect::<Option<BTreeSet<_>>>()
            .ok_or_else(|| invalid("receipt write authorization malformed"))?;
        let expected = self.profile.members();
        if names.len() != authorized.len() || names != expected.iter().map(String::as_str).collect()
        {
            return Err(invalid("receipt write authorization differs"));
        }
        if owner.get("write_mutated").is_none() || owner["write_mutated"] != receipt["graphs"] {
            return Err(invalid("receipt mutation echo missing or differs"));
        }
        let deltas = receipt["graphs"]
            .as_array()
            .ok_or_else(|| invalid("receipt mutation graphs missing"))?;
        let mut seen = BTreeSet::new();
        let mut asserted = 0u64;
        let mut retracted = 0u64;
        let mut last = None;
        for delta in deltas {
            let graph = delta["graph"]
                .as_str()
                .ok_or_else(|| invalid("mutation graph"))?;
            let n = delta["asserted"]
                .as_u64()
                .ok_or_else(|| invalid("mutation count"))?;
            let r = delta["retracted"]
                .as_u64()
                .ok_or_else(|| invalid("mutation count"))?;
            let local = delta["tx"].as_u64().ok_or_else(|| invalid("mutation tx"))?;
            if !names.contains(graph)
                || !seen.insert(graph)
                || local == 0
                || tx.is_none_or(|t| local > t)
                || n.checked_add(r).is_none_or(|v| v == 0)
            {
                return Err(invalid("mutation outside authorization or commit"));
            }
            asserted = asserted
                .checked_add(n)
                .ok_or_else(|| invalid("mutation count overflow"))?;
            retracted = retracted
                .checked_add(r)
                .ok_or_else(|| invalid("mutation count overflow"))?;
            last = Some(last.map_or(local, |old: u64| old.max(local)));
        }
        if (tx.is_none() && !receipt["tx"].is_null())
            || last != tx
            || receipt["tx"].as_u64() != tx
            || receipt["asserted"].as_u64() != Some(asserted)
            || receipt["retracted"].as_u64() != Some(retracted)
        {
            return Err(invalid("mutation totals or commit differ"));
        }
        let token = owner["dependency_cut"]
            .as_str()
            .ok_or_else(|| invalid("post-commit dependency cut missing"))?;
        if owner["dependency_cut_phase"] != "post_commit" || token.len() > 16384 {
            return Err(invalid("dependency capture phase or bound"));
        }
        let encoded = token
            .strip_prefix("qcut1.")
            .ok_or_else(|| invalid("dependency cut version"))?;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| invalid("dependency cut encoding"))?;
        let cut: Value =
            serde_json::from_slice(&bytes).map_err(|_| invalid("dependency cut JSON"))?;
        if serde_json::to_vec(&cut).map_err(|_| invalid("dependency canonicalization"))? != bytes
            || cut["version"] != 1
            || cut["catalog_revision"].as_u64().is_none()
            || cut.as_object().is_none_or(|o| o.len() != 3)
        {
            return Err(invalid("dependency cut malformed"));
        }
        let members = cut["members"]
            .as_object()
            .ok_or_else(|| invalid("dependency members"))?;
        for (graph, member) in members {
            if !identifier(graph)
                || member.as_object().is_none_or(|o| o.len() != 5)
                || member["store_id"].as_str().is_none_or(|s| !identifier(s))
                || member["log_epoch"].as_str().is_none_or(|s| !identifier(s))
                || member["policy"].as_str().is_none_or(|s| !identifier(s))
                || member["generation"].as_u64().is_none()
                || member["local_tx"].as_u64().is_none()
            {
                return Err(invalid("dependency member malformed"));
            }
        }
        let matches_expected = self
            .check_cut_for(token, &self.profile.read_graphs, tx)
            .is_ok();
        Ok(
            json!({"phase":"post_commit", "matches_expected":matches_expected,
            "expected_graphs":self.profile.read_graphs, "cut":token}),
        )
    }
}
