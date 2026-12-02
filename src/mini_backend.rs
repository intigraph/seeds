//! Explicit local proposal backend. No home registry or unrestricted writer is opened.
use crate::{
    backend::{Backend, Claims, Ctx, WriteBatch},
    error::Result,
    model::Snapshot,
    quipu_backend::QuipuBackend,
};
use quipu::store::graph_owner::mini_fork::{
    local::{MiniQuipu, StoreCursor},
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
