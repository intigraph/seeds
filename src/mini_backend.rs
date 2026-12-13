//! Explicit local proposal backend. No home registry or unrestricted writer is opened.
use crate::{
    backend::{Backend, Claims, Ctx, WriteBatch},
    error::Result,
    model::Snapshot,
    quipu_backend::QuipuBackend,
};
use quipu::store::graph_owner::mini_fork::{
    local::{
        unbound::{UnboundEntry, UnboundMini},
        MiniQuipu, StoreCursor,
    },
    MiniForkEntry,
};

/// A membership-checked mini; recorded identity grants local proposal authority only.
pub struct MiniBackend {
    inner: QuipuBackend,
}
impl MiniBackend {
    /// Wrap an already admitted mini without creating graphs or installing shapes.
    pub fn new(mini: MiniQuipu, graph: &str) -> Self {
        Self {
            inner: QuipuBackend::mini(mini, graph),
        }
    }
    /// Recorded identity and home base cut, never evidence of home authority.
    pub fn entry(&self) -> &MiniForkEntry {
        self.inner.mini_entry()
    }
    /// Validate the released v1 descriptor against recorded local identity and pins.
    /// The owner alias is a display label, never authenticated by this check.
    pub fn check_descriptor(e: &MiniForkEntry, descriptor: &serde_json::Value) -> Result<String> {
        use serde_json::json;
        let expected = json!({
            "schema": "quipu-mini-descriptor/v1",
            "fork_name": e.name,
            "home": {"store_id":e.base.store_id,"log_epoch":e.base.log_epoch},
            "mini": {"store_id":e.store_id,"log_epoch":e.log_epoch},
            "base": {"local_tx":e.base.local_tx,"catalog_revision":e.base.catalog_revision,
                "owner_generation":e.base.owner_generation,"policy_revision":e.base.policy_revision,
                "digest":e.base_digest,"shapes_hash":e.shapes_hash},
            "writable": e.writable.iter().map(|iri| json!({"iri":iri,"pinned_tx":e.base.local_tx})).collect::<Vec<_>>(),
            "references": e.references.iter().map(|r| json!({"iri":r.iri,"owner_store_id":r.owner_store_id,"pinned_tx":e.base.local_tx})).collect::<Vec<_>>()
        });
        for (key, value) in expected.as_object().expect("descriptor object") {
            if descriptor.get(key) != Some(value) {
                return Err(crate::error::SdError::refused(format!(
                    "mini descriptor {key} does not match the opened mini; nothing was written"
                )));
            }
        }
        descriptor
            .get("owner")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                crate::error::SdError::refused(
                    "mini descriptor owner must be an opaque string label",
                )
            })
    }
    /// The mini's read surface.
    pub fn store(&self) -> &quipu::Store {
        self.inner.store()
    }
    /// Refuse positions from another store or log epoch.
    pub fn admit_cursor(&self, cursor: &StoreCursor) -> Result<()> {
        cursor.admit(self.store())?;
        Ok(())
    }
}
impl Backend for MiniBackend {
    fn project_graph(&self) -> Option<&str> {
        Some(self.inner.graph_iri())
    }
    fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        self.inner.snapshot(at)
    }
    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
        self.inner.ready_ids(at)
    }
    fn claims_of(&self, id: &str) -> Result<Vec<(u64, Claims)>> {
        self.inner.claims_of(id)
    }
    fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> Result<u64> {
        // A new canonical identity already present anywhere in the declared
        // base must refuse, even when its graph is a reference member.
        for write in batch.seeds.iter().filter(|w| w.expected_revision.is_none()) {
            if let Some(entity) = self
                .store()
                .lookup(&crate::vocab::item_iri(&write.seed.id))?
            {
                for graph in self
                    .entry()
                    .writable
                    .iter()
                    .map(String::as_str)
                    .chain(self.entry().references.iter().map(|r| r.iri.as_str()))
                {
                    if let Some(g) = self.store().committed_graph_id(graph)? {
                        if !self.store().entity_facts_in_graph(entity, g)?.is_empty() {
                            return Err(crate::error::SdError::conflict(format!(
                                "{} already exists in the mini base; nothing was written",
                                write.seed.id
                            )));
                        }
                    }
                }
            }
        }
        self.inner.commit(batch, ctx)
    }
    fn legacy_present(&self) -> Result<bool> {
        self.inner.legacy_present()
    }
}

/// A standalone (UNBOUND) proposal mini. It has no home, base cut or pinned
/// shapes, so nothing written here can merge; it is retained for a lead decision.
pub struct UnboundBackend {
    inner: QuipuBackend,
}
impl UnboundBackend {
    /// Wrap an opened standalone mini without creating graphs or installing shapes.
    pub fn new(mini: UnboundMini, graph: &str) -> Self {
        Self {
            inner: QuipuBackend::unbound(mini, graph),
        }
    }
    /// The local identity recorded in the file; it grants no home authority.
    pub fn entry(&self) -> &UnboundEntry {
        self.inner.unbound_entry()
    }
    /// Validate a v1 standalone descriptor against the opened file's identity.
    /// The owner is the local configuration key, never authenticated here.
    pub fn check_descriptor(e: &UnboundEntry, descriptor: &serde_json::Value) -> Result<String> {
        use serde_json::json;
        let expected = json!({
            "schema": "quipu-mini-descriptor/v1",
            "fork_name": e.name,
            "owner": e.owner,
            "base": "UNBOUND",
            "state": "unbound",
            "home": null,
            "mini": {"store_id": e.store_id, "log_epoch": e.log_epoch},
            "writable": e.writable,
            "references": [],
        });
        for (key, value) in expected.as_object().expect("descriptor object") {
            if descriptor.get(key) != Some(value) {
                return Err(crate::error::SdError::refused(format!(
                    "mini descriptor {key} does not match the opened unbound mini; nothing was written"
                )));
            }
        }
        Ok(e.owner.clone())
    }
    /// The mini's read surface.
    pub fn store(&self) -> &quipu::Store {
        self.inner.store()
    }
}
impl Backend for UnboundBackend {
    fn project_graph(&self) -> Option<&str> {
        Some(self.inner.graph_iri())
    }
    fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        self.inner.snapshot(at)
    }
    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
        self.inner.ready_ids(at)
    }
    fn claims_of(&self, id: &str) -> Result<Vec<(u64, Claims)>> {
        self.inner.claims_of(id)
    }
    fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> Result<u64> {
        let graph = self.inner.graph_iri();
        let provenance = crate::vocab::provenance_graph(graph);
        let writable = &self.entry().writable;
        if writable.iter().any(|g| g == graph) && !writable.contains(&provenance) {
            return Err(crate::error::SdError::refused(format!(
                "unbound mini lacks writable provenance graph {provenance}; register both {graph} and {provenance} with a Quipu version that supports the pair; nothing was written"
            )));
        }
        // A new identity already present in a proposal graph must refuse.
        for write in batch.seeds.iter().filter(|w| w.expected_revision.is_none()) {
            if let Some(entity) = self
                .store()
                .lookup(&crate::vocab::item_iri(&write.seed.id))?
            {
                for graph in &self.entry().writable {
                    if let Some(g) = self.store().committed_graph_id(graph)? {
                        if !self.store().entity_facts_in_graph(entity, g)?.is_empty() {
                            return Err(crate::error::SdError::conflict(format!(
                                "{} already exists in the unbound mini; nothing was written",
                                write.seed.id
                            )));
                        }
                    }
                }
            }
        }
        self.inner.commit(batch, ctx)
    }
    fn legacy_present(&self) -> Result<bool> {
        self.inner.legacy_present()
    }
}
