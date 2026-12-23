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
use std::path::Path;

/// A replica that serves board reads only with verified, bounded freshness.
/// No writable backend or mutable store is exposed.
pub struct StreamBoard {
    backend: QuipuBackend,
    /// A second connection to the replica's in-memory database, used only
    /// to copy it to and from an image file page by page (the online backup
    /// API). The image never passes through one buffer: SQLite refuses any
    /// single allocation over about 2 GiB, which a full board exceeds.
    image: ImageSource,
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
        let (store, image) = replica_db(None)?;
        let mut applier = Applier::open(&store)?;
        applier.require_signed_bootstrap(trust)?;
        Ok(Self::assemble(
            store, image, applier, graph, manifest, false,
        ))
    }

    /// Resume a replica from a [`Self::snapshot`] image file instead of replaying
    /// the bootstrap cut. The image's persisted admission must be this exact
    /// operator pin (key, source, scope, policy and manifest hash), and its
    /// committed cursor at or past the pinned cut's watermark; anything else
    /// refuses, and the caller bootstraps from the pinned cut instead. The
    /// stream then resumes from the image's committed cursor, and reads stay
    /// refused until a fresh signed proof arrives, exactly as after bootstrap.
    ///
    /// The image is copied into memory page by page and opened read-only;
    /// the caller has already checked that the file is trusted.
    pub fn resume(
        graph: &str,
        manifest: Manifest,
        expected: &SourceBinding,
        key: &str,
        image: &Path,
    ) -> Result<Self> {
        let trust = Self::trust(graph, &manifest, expected, key)?;
        let (store, image) = replica_db(Some(image))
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
        Ok(Self::assemble(store, image, applier, graph, manifest, true))
    }

    /// Write the committed replica as a store image for [`Self::resume`] to
    /// `path`, an empty file the caller created and syncs: only a
    /// bootstrapped replica, between frames. A chunked source transaction is
    /// buffered outside the store until its commit barrier, so the image never
    /// holds part of one; resuming replays it from the image's cursor.
    ///
    /// The copy is page by page (the online backup API), never one buffer,
    /// so an image of any size can be written.
    pub fn snapshot(&self, path: &Path) -> Result<()> {
        let source = self.image_source()?;
        let mut file = ImageSource::destination(path)?;
        let connection = source.connection()?;
        copy(&connection, &mut file)
    }

    pub(super) fn image_source(&self) -> Result<ImageSource> {
        if !self.bootstrapped {
            return Err(SdError::refused("replica bootstrap is incomplete"));
        }
        Ok(self.image.clone())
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
        image: rusqlite::Connection,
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
        // Reuse store answers across proof renewals until the local head moves.
        backend.set_read_memo(true);
        Self {
            backend,
            image: ImageSource(std::sync::Arc::new(std::sync::Mutex::new(image))),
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
            .backend
            .apply_replica_frame(&mut self.applier, event, data, now_ms)
        {
            Ok(o) => o,
            Err(e) => {
                self.applier.end_session();
                return Err(e);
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
        self.backend.sync_read_memo()?;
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
        let value = render(&mut self.backend, progress.local_tx)?;
        Ok((value, progress, bound))
    }

    /// Board or plate using the existing engine definition at a committed cut.
    pub fn list(&self, request: &ListReq, now_ms: u64, max_ms: u64) -> Result<Projected<Page>> {
        let (progress, bound) = self.progress(now_ms, max_ms)?;
        // No applier write can interleave this borrow. The proven committed
        // cut is the head, so scoped current-state reads preserve that cut
        // without loading comment history through a temporal snapshot.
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
        let value = engine::ready(&self.backend, ctx, request, Some(progress.local_tx))?;
        Ok(Projected {
            value,
            progress,
            bounded_freshness_ms: Some(bound),
        })
    }
}

/// Pages copied per backup step: big enough to keep the copy fast, small
/// enough that no step needs much memory.
const COPY_PAGES: std::os::raw::c_int = 1024;

/// A new replica database: an in-memory store with a second connection to
/// the same database for image copies. With `image`, the database is filled
/// from that file before the store opens it, so the store initializes the
/// image exactly as it would a deserialized one.
///
/// The database is a named in-memory database with a shared cache, unique to
/// this process and call. It holds no file and lives as long as either
/// connection; unlike a `memdb` image, its pages are allocated one by one.
fn replica_db(image: Option<&Path>) -> Result<(Store, rusqlite::Connection)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let uri = format!(
        "file:sd-replica-{}-{n}?mode=memory&cache=shared",
        std::process::id()
    );
    let mut copies = rusqlite::Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_URI
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(image_error)?;
    if let Some(path) = image {
        let source = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(image_error)?;
        copy(&source, &mut copies)?;
    }
    let store = Store::open(&uri)?;
    Ok((store, copies))
}

/// Copy one whole database into another, a bounded number of pages per step.
fn copy(from: &rusqlite::Connection, to: &mut rusqlite::Connection) -> Result<()> {
    rusqlite::backup::Backup::new(from, to)
        .and_then(|b| b.run_to_completion(COPY_PAGES, std::time::Duration::ZERO, None))
        .map_err(image_error)
}

/// The same failure a store error is (`quipu: sqlite error: ...`).
fn image_error(e: rusqlite::Error) -> SdError {
    quipu::Error::from(e).into()
}

/// Owns only the backup connection. SQLite serializes access to the shared
/// in-memory pager for one step at a time. Its online backup updates copied
/// pages on commit, or restarts the copy when the source changes.
#[derive(Clone)]
pub(super) struct ImageSource(std::sync::Arc<std::sync::Mutex<rusqlite::Connection>>);

#[cfg(unix)]
pub(super) const SNAPSHOT_RESTART_LIMIT: &str = "snapshot restart limit reached";

impl ImageSource {
    fn destination(path: &Path) -> Result<rusqlite::Connection> {
        let file = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(image_error)?;
        // The new private file is synced by the caller after the copy.
        file.execute_batch("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;")
            .map_err(image_error)?;
        Ok(file)
    }

    fn connection(&self) -> Result<std::sync::MutexGuard<'_, rusqlite::Connection>> {
        self.0
            .lock()
            .map_err(|_| SdError::refused("snapshot connection unavailable"))
    }

    /// Copy the replica to `path` in short steps. Each step holds the pager
    /// that every read and commit needs, so `pause` says how long to leave it
    /// free after a step that took the given time.
    #[cfg(unix)]
    pub(super) fn write_steps(
        &self,
        path: &Path,
        mut before_step: impl FnMut() -> Result<()>,
        pause: impl Fn(std::time::Duration) -> std::time::Duration,
    ) -> Result<()> {
        use rusqlite::backup::{Backup, StepResult};
        let mut file = Self::destination(path)?;
        let source = self.connection()?;
        let backup = Backup::new(&source, &mut file).map_err(image_error)?;
        let mut budget = None;
        let mut busy = 0;
        let mut copied = 0;
        let mut restarts = 0;
        loop {
            before_step()?;
            // Start small to measure the source, then cap all work including
            // invisible restarts at three passes over its original size.
            const PAGES: i32 = 64;
            let pages = if budget.is_none() { 1 } else { PAGES };
            let stepping = std::time::Instant::now();
            match backup.step(pages).map_err(image_error)? {
                StepResult::Done => return Ok(()),
                StepResult::More => {
                    let progress = backup.progress();
                    let done = progress.pagecount - progress.remaining;
                    if done < copied + pages {
                        restarts += 1;
                    }
                    copied = done;
                    let left = budget.get_or_insert_with(|| 3 * i64::from(progress.pagecount));
                    *left -= i64::from(pages);
                    if restarts > 2 || *left <= 0 {
                        return Err(SdError::refused(SNAPSHOT_RESTART_LIMIT));
                    }
                    busy = 0;
                    std::thread::sleep(pause(stepping.elapsed()));
                }
                StepResult::Busy | StepResult::Locked if busy < 100 => {
                    busy += 1;
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                _ => return Err(SdError::refused("snapshot source busy")),
            }
        }
    }
}

#[cfg(all(test, unix))]
impl ImageSource {
    pub(super) fn pad_for_measurement(&self, mib: usize) {
        let conn = self.connection().unwrap();
        conn.execute_batch("CREATE TABLE padding(data BLOB);")
            .unwrap();
        for _ in 0..mib {
            conn.execute("INSERT INTO padding VALUES(zeroblob(1048576))", [])
                .unwrap();
        }
    }
}
