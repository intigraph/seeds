//! Read-only board consumer of the shared Quipu bootstrap and stream applier.
//!
//! The caller supplies a manifest and stream key obtained through its trusted
//! bootstrap channel. This adapter does not authenticate that channel or fetch
//! a snapshot. It owns the store and applier together; caller-provided progress
//! can never be substituted for the progress of the store being read.

use crate::backend::Ctx;
use crate::engine::{self, ListReq, Page, ReadyReq};
use crate::error::{Result, SdError};
use crate::projection::{AppliedProgress, Projected, SourceBinding};
use crate::quipu_backend::QuipuBackend;
use crate::vocab;
use quipu::applier::{Applier, BootstrapTrust, Outcome, Source};
use quipu::asof_share::{self, Manifest};
use quipu::Store;
use serde_json::Value as Json;
use std::collections::BTreeSet;

/// A replica that serves board reads only with verified, bounded freshness.
/// No writable backend or mutable store is exposed.
pub struct StreamBoard {
    backend: QuipuBackend,
    applier: Applier,
    manifest: Manifest,
    bootstrapped: bool,
    #[cfg(unix)]
    debug_phases: bool,
}

impl StreamBoard {
    /// Prepare an empty replica for an independently trusted scoped manifest.
    /// The manifest must cover exactly the board and its ephemeral sibling.
    pub fn empty(
        graph: &str,
        manifest: Manifest,
        expected: &SourceBinding,
        key: &str,
    ) -> Result<Self> {
        let trust = Self::trust(graph, &manifest, expected, key)?;
        let store = Store::open_in_memory()?;
        let mut applier = Applier::open(&store)?;
        applier.require_signed_bootstrap(trust)?;
        Ok(Self::assemble(store, applier, graph, manifest, false))
    }

    /// Resume a replica from a [`Self::snapshot`] image instead of replaying
    /// the bootstrap cut. The image's persisted admission must be this exact
    /// operator pin (key, source, scope, policy and manifest hash), and its
    /// committed cursor at or past the pinned cut's watermark; anything else
    /// refuses, and the caller bootstraps from the pinned cut instead. The
    /// stream then resumes from the image's committed cursor, and reads stay
    /// refused until a fresh signed proof arrives, exactly as after bootstrap.
    pub fn resume(
        graph: &str,
        manifest: Manifest,
        expected: &SourceBinding,
        key: &str,
        image: &[u8],
    ) -> Result<Self> {
        let trust = Self::trust(graph, &manifest, expected, key)?;
        let store = Store::open_from_bytes(image)
            .map_err(|_| SdError::refused("replica snapshot is not a store image"))?;
        let mut applier = Applier::open(&store)?;
        applier
            .require_signed_bootstrap(trust)
            .map_err(|_| SdError::refused("replica snapshot is not this pinned bootstrap"))?;
        let resumable = applier.progress().is_some_and(|p| {
            p.source.store_id == manifest.source.store_id
                && p.source.log_epoch == manifest.source.log_epoch
                && p.source_tx >= manifest.watermark_tx
        });
        if !resumable {
            return Err(SdError::refused(
                "replica snapshot has no committed bootstrap",
            ));
        }
        Ok(Self::assemble(store, applier, graph, manifest, true))
    }

    /// The committed replica as a store image for [`Self::resume`]: only a
    /// bootstrapped replica, between frames. A chunked source transaction is
    /// buffered outside the store until its commit barrier, so the image never
    /// holds part of one; resuming replays it from the image's cursor.
    pub fn snapshot<T>(&self, write: impl FnOnce(&[u8]) -> T) -> Result<T> {
        if !self.bootstrapped {
            return Err(SdError::refused("replica bootstrap is incomplete"));
        }
        Ok(self.backend.store().with_serialized_db(write)?)
    }

    /// The committed source transaction this replica holds, if any.
    pub fn applied_source_tx(&self) -> Option<i64> {
        self.applier.progress().map(|p| p.source_tx)
    }

    /// Check the operator pin and build the applier's bootstrap trust.
    fn trust(
        graph: &str,
        manifest: &Manifest,
        expected: &SourceBinding,
        key: &str,
    ) -> Result<BootstrapTrust> {
        let mut graphs = vec![graph.to_owned(), vocab::ephemeral_graph(graph)];
        graphs.sort();
        let binding = SourceBinding {
            store_id: manifest.source.store_id.clone(),
            log_epoch: manifest.source.log_epoch.clone(),
            scope_digest: manifest.scope_digest.clone(),
            policy_digest: manifest.policy_digest.clone(),
        };
        if &binding != expected
            || binding.store_id.is_empty()
            || binding.log_epoch.is_empty()
            || binding.policy_digest.is_empty()
            || manifest.scope != graphs
            || !manifest.context_graphs.is_empty()
            || manifest.scope_digest != asof_share::scope_digest(&graphs, &[])
            || manifest
                .completeness
                .graphs
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                != graphs
            || !manifest.completeness.valid_time
            || manifest.completeness.bytes != "lossless"
            || key.len() != 64
            || !key.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(SdError::refused(
                "replica bootstrap binding or completeness mismatch",
            ));
        }
        // Signed bootstrap AND signed transaction bodies. The shared applier
        // checks each tx body's signature (session, store, epoch, scope,
        // frame sequence, source tx, records digest) only once bootstrap
        // authority is fixed; a bare stream key would verify the session but
        // apply unsigned or tampered bodies. Every field is the operator pin.
        let manifest_sha256 = format!(
            "sha256:{}",
            super::attest::sha256_hex(&quipu::replica_manifest::manifest_bytes(manifest)?)
        );
        Ok(BootstrapTrust {
            public_key_hex: key.to_owned(),
            source: Source {
                store_id: binding.store_id,
                log_epoch: binding.log_epoch,
            },
            scope_digest: binding.scope_digest,
            policy_digest: binding.policy_digest,
            manifest_sha256,
        })
    }

    fn assemble(
        store: Store,
        applier: Applier,
        graph: &str,
        manifest: Manifest,
        bootstrapped: bool,
    ) -> Self {
        let mut backend = QuipuBackend::read_only(store, graph);
        backend.set_read_observer(Some(super::list_spans::observe_backend));
        // The manifest admits exactly the board graphs (checked above), so
        // typed Directive links are outside this store.
        backend.set_board_scope_only(true);
        // Reads between two applied frames see one unchanged replica; memo
        // its store-level answers (frames clear it through store_mut).
        backend.set_read_memo(true);
        Self {
            backend,
            applier,
            manifest,
            bootstrapped,
            #[cfg(unix)]
            debug_phases: false,
        }
    }

    /// Feed an unchanged transport frame to the ONE shared applier.
    /// Legacy unsigned change pages are deliberately not an input here.
    pub fn apply_frame(&mut self, event: &str, data: &str, now_ms: u64) -> Result<Outcome> {
        if data.len() > quipu::feed_parts::MAX_FRAME_BYTES {
            self.applier.end_session();
            return Err(SdError::refused(
                "replica frame exceeds the shared frame budget",
            ));
        }
        if event.starts_with("quipu.asof") {
            if self.bootstrapped {
                return Err(SdError::refused(
                    "rebuild the replica before another bootstrap",
                ));
            }
            if matches!(event, "quipu.asof" | "quipu.asof.begin") {
                let frame: Json = serde_json::from_str(data)
                    .map_err(|_| SdError::refused("invalid bootstrap frame"))?;
                if frame["manifest"]
                    != serde_json::to_value(&self.manifest)
                        .map_err(|_| SdError::refused("invalid bootstrap manifest"))?
                {
                    return Err(SdError::refused(
                        "bootstrap frame differs from trusted manifest",
                    ));
                }
            }
        } else if !event.starts_with("quipu.replicate.") || !self.bootstrapped {
            return Err(SdError::refused(
                "replica needs its committed bootstrap and signed stream",
            ));
        }
        let outcome = match self
            .applier
            .apply_frame(self.backend.store_mut(), event, data, now_ms)
        {
            Ok(o) => o,
            Err(e) => {
                self.applier.end_session();
                return Err(e.into());
            }
        };
        match &outcome {
            Outcome::Bootstrapped { source_tx } => {
                self.bootstrapped = *source_tx == self.manifest.watermark_tx;
            }
            Outcome::Rebootstrap { .. } | Outcome::Revoked { .. } | Outcome::Stopped { .. } => {
                self.bootstrapped = false;
                self.applier.end_session();
            }
            _ => {}
        }
        Ok(outcome)
    }

    /// Register a caller-generated nonce before its transport sends it.
    pub fn challenge(&mut self, nonce: [u8; 16], now_ms: u64) -> Result<String> {
        let session = self
            .applier
            .session()
            .ok_or_else(|| SdError::refused("replica stream is not open"))?
            .to_owned();
        self.applier
            .challenge(&session, nonce, now_ms)
            .map_err(|e| SdError::refused(&e))?;
        Ok(session)
    }

    /// A closed transport invalidates every freshness proof immediately.
    pub fn disconnect(&mut self) {
        self.applier.end_session();
    }

    /// Discard proofs after a caller-observed monotonic clock discontinuity.
    pub fn clock_discontinuity(&mut self) {
        self.applier.clock_discontinuity();
    }

    /// Build the next stream request from committed source progress, never a
    /// local transaction. A disconnect retains this cursor but no proof.
    pub fn stream_request(&self) -> Result<quipu::replicate_source::StreamRequest> {
        if !self.bootstrapped {
            return Err(SdError::refused("replica bootstrap is incomplete"));
        }
        let applied = self.applier.progress().map_or(0, |p| p.source_tx);
        Ok(quipu::replicate_source::StreamRequest {
            graphs: self.manifest.scope.clone(),
            context_graphs: self.manifest.context_graphs.clone(),
            since: applied.max(self.applier.coverage().unwrap_or(0)),
            expected_store_id: self.manifest.source.store_id.clone(),
        })
    }

    /// The current staleness bound (ms since the latest answered challenge was
    /// sent), or None while freshness is UNKNOWN.
    pub(crate) fn staleness_bound(&self, now_ms: u64) -> Option<u64> {
        if !self.bootstrapped {
            return None;
        }
        self.applier.freshness(now_ms).staleness_bound_ms
    }

    /// One line on where the replica stands, for a refusal after a wait:
    /// the staleness bound, the last frame's age and both cursors, each
    /// UNKNOWN when it is not known (aegis-az3d.2).
    pub(crate) fn lag(&self, now_ms: u64) -> String {
        let fresh = self.applier.freshness(now_ms);
        let ms = |v: Option<u64>| v.map_or("UNKNOWN".to_owned(), |v| format!("{v} ms"));
        let source_tx = self
            .applier
            .progress()
            .map_or("UNKNOWN".to_owned(), |p| p.source_tx.to_string());
        let local_tx = self
            .backend
            .store()
            .transaction_head()
            .map_or("UNKNOWN".to_owned(), |t| t.to_string());
        format!(
            "staleness bound {}, last frame {} ago, source tx {source_tx}, local tx {local_tx}",
            ms(fresh.staleness_bound_ms),
            ms(fresh.last_frame_age_ms),
        )
    }

    fn progress(&self, now_ms: u64, max_ms: u64) -> Result<(AppliedProgress, u64)> {
        let fresh = self.applier.freshness(now_ms);
        if !self.bootstrapped || max_ms == 0 || !fresh.within(max_ms) {
            return Err(SdError::refused("replica bounded freshness is UNKNOWN"));
        }
        let p = self
            .applier
            .progress()
            .ok_or_else(|| SdError::refused("replica progress is UNKNOWN"))?;
        if p.source.store_id != self.manifest.source.store_id
            || p.source.log_epoch != self.manifest.source.log_epoch
        {
            return Err(SdError::refused("replica source or epoch changed"));
        }
        let local_tx = u64::try_from(self.backend.store().transaction_head()?)
            .map_err(|_| SdError::refused("invalid local replica cursor"))?;
        let source_tx = u64::try_from(p.source_tx)
            .map_err(|_| SdError::refused("invalid source replica cursor"))?;
        Ok((
            AppliedProgress {
                source: SourceBinding {
                    store_id: p.source.store_id.clone(),
                    log_epoch: p.source.log_epoch.clone(),
                    scope_digest: self.manifest.scope_digest.clone(),
                    policy_digest: self.manifest.policy_digest.clone(),
                },
                source_tx,
                local_tx,
                graphs: self.manifest.scope.iter().cloned().collect::<BTreeSet<_>>(),
                complete: true,
                heartbeat_age_ms: fresh.last_frame_age_ms,
            },
            fresh
                .staleness_bound_ms
                .ok_or_else(|| SdError::refused("replica proof missing"))?,
        ))
    }

    /// Drop the read memo, so the next read is cold (tests that measure
    /// phases a warm read legitimately skips).
    #[cfg(test)]
    pub(crate) fn drop_read_memo(&mut self) {
        let _ = self.backend.store_mut();
    }

    #[cfg(unix)]
    pub(super) fn debug_phases(&mut self, enabled: bool) {
        self.debug_phases = enabled;
        self.backend.set_read_observer(Some(if enabled {
            super::read_stream::debug_phases::observe
        } else {
            super::list_spans::observe_backend
        }));
    }

    /// Render an existing CLI read against this applier's committed local cut.
    /// The backend itself is read-only; no transport exposes a writer.
    #[cfg(unix)]
    pub(crate) fn read<T>(
        &mut self,
        now_ms: u64,
        max_ms: u64,
        render: impl FnOnce(&mut QuipuBackend, u64) -> Result<T>,
    ) -> Result<(T, AppliedProgress, u64)> {
        let (progress, bound) = if self.debug_phases {
            super::read_stream::debug_phases::proof(|| self.progress(now_ms, max_ms))?
        } else {
            self.progress(now_ms, max_ms)?
        };
        self.backend.sync_read_memo()?;
        let value = render(&mut self.backend, progress.local_tx)?;
        Ok((value, progress, bound))
    }

    /// Board or plate using the existing engine definition at a committed cut.
    pub fn list(&self, request: &ListReq, now_ms: u64, max_ms: u64) -> Result<Projected<Page>> {
        let (progress, bound) = self.progress(now_ms, max_ms)?;
        // No applier write can interleave this borrow. The proven committed
        // cut is the head, so scoped current-state reads preserve that cut
        // without loading comment history through a temporal snapshot.
        self.backend.sync_read_memo()?;
        let value = engine::list(&self.backend, request, None)?;
        Ok(Projected {
            value,
            progress,
            bounded_freshness_ms: Some(bound),
        })
    }

    /// Readiness remains advisory; claims always go to the authoritative writer.
    pub fn ready(
        &self,
        ctx: &Ctx,
        request: &ReadyReq,
        now_ms: u64,
        max_ms: u64,
    ) -> Result<Projected<Page>> {
        let (progress, bound) = self.progress(now_ms, max_ms)?;
        self.backend.sync_read_memo()?;
        let value = engine::ready(&self.backend, ctx, request, Some(progress.local_tx))?;
        Ok(Projected {
            value,
            progress,
            bounded_freshness_ms: Some(bound),
        })
    }
}
