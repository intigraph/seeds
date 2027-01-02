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

#[cfg(unix)]
mod view;
#[cfg(all(unix, test))]
pub(in crate::native) use view::{bench, shared_replicas};
#[cfg(unix)]
pub(in crate::native) use view::{BoardView, VIEWS};

/// Which log a replica follows, and so which cursor its stream request sends.
/// The operator's packet states it; no response is ever taken as evidence of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceKind {
    /// The server's own store, resumed with a scalar `since`.
    #[default]
    Store,
    /// One routed graph-set owner, resumed with an `owner_cursor`.
    Owner,
}

/// Holds the source kind inside an owner replica, so that its images carry it.
/// Without this table an image is one of the server's own store: released
/// readers wrote no kind.
const KIND_TABLE: &str = "seeds_replica_source";

/// Why nothing is answered after a write to the replica failed.
const BROKEN: &str = "a write to the replica was not committed; no read is answered until the \
                      replica is built again";

/// What the source said changed, so that this replica is not the board now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    Graphs,
    Store,
    Epoch,
    /// The graphs moved between stores after this replica's cursor, so the
    /// admitted source never continues from it.
    Boundary,
}

impl Moved {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Graphs => {
                "the board source moved: the admitted source no longer owns these graphs"
            }
            Self::Store => "the board source moved: the source is not the admitted store",
            Self::Epoch => "the board source moved: the source log is not in the admitted epoch",
            Self::Boundary => {
                "a new copy is needed: the board graphs moved between stores after this reader's \
                 copy was made, and the source does not continue from it; waiting does not help"
            }
        }
    }

    /// The change a refusal text of the source names. Anything else, such as
    /// a refused cursor or a lost grant, is no evidence of a move.
    pub(crate) fn named(reason: &str) -> Option<Self> {
        const NAMES: [(&str, Moved); 6] = [
            ("graph moved to another owner", Moved::Graphs),
            ("requires one routed owner", Moved::Graphs),
            ("source store identity mismatch", Moved::Store),
            ("unknown store_id", Moved::Store),
            ("source log epoch changed", Moved::Epoch),
            ("unknown or stale log_epoch", Moved::Epoch),
        ];
        NAMES
            .iter()
            .find(|(name, _)| reason.contains(name))
            .map(|(_, moved)| *moved)
    }

    /// The change a frame states. Call it only for a frame that the applier
    /// answered with `Rebootstrap`: it verified these kinds' signatures first.
    fn signed(event: &str, data: &str, admitted: &asof_share::Source) -> Option<Self> {
        use quipu::replicate_wire::event::{CONTROL, COVERAGE, SESSION};
        if !matches!(event, SESSION | COVERAGE | CONTROL) {
            return None;
        }
        let frame: Json = serde_json::from_str(data).ok()?;
        if frame["source"]["store_id"] != admitted.store_id.as_str() {
            return Some(Self::Store);
        }
        if frame["source"]["log_epoch"] != admitted.log_epoch.as_str() {
            return Some(Self::Epoch);
        }
        (event == CONTROL && frame["kind"] == "epoch_end")
            .then(|| Self::named(frame["reason"].as_str()?).or(Some(Self::Epoch)))
            .flatten()
    }
}

/// A replica that serves board reads only with verified, bounded freshness.
/// No writable backend or mutable store is exposed.
pub struct StreamBoard {
    backend: QuipuBackend,
    /// A second connection to the replica's in-memory database, used only
    /// to copy it to and from an image file page by page (the online backup
    /// API). The image never passes through one buffer: SQLite refuses any
    /// single allocation over about 2 GiB, which a full board exceeds.
    image: ImageSource,
    /// A connection of its own that only reads the committed cursor. It sees
    /// nothing of a transaction the store has open, so it is what proves a commit.
    witness: rusqlite::Connection,
    /// The source transaction of the last commit the witness saw.
    committed: Option<i64>,
    /// A write failed, and this replica is not used again ([`Self::whole`]).
    broken: bool,
    applier: Applier,
    manifest: Manifest,
    bootstrapped: bool,
    kind: SourceKind,
    /// Set while the source is known not to be the admitted one. Only a fresh
    /// signed proof from the admitted source clears it.
    moved: Option<Moved>,
    /// The admitted source is back, but it ended this replica's log.
    returned: bool,
    #[cfg(unix)]
    debug_phases: bool,
    /// Read access for other threads; none when the replica is not shared.
    #[cfg(unix)]
    views: Vec<BoardView>,
    #[cfg(unix)]
    shared: bool,
    /// Set while a shared replica is filled from its bootstrap.
    #[cfg(unix)]
    building: Option<view::Building>,
}

/// What the replica can prove about its freshness, without its database: for
/// threads that read a [`BoardView`]. Nothing here is a read permission for a
/// state older than the proof; the reader takes it first and its state after.
#[cfg(unix)]
#[derive(Clone, Debug)]
pub(super) struct Standing {
    /// When the challenge that the latest proof answers was sent, or why no
    /// read may be served.
    pub proven: std::result::Result<u64, String>,
    pub source_tx: Option<i64>,
    pub last_frame: Option<u64>,
}

/// The observer a board's backend reports its read phases to.
#[cfg(unix)]
fn observer(debug: bool) -> crate::quipu_backend::ReadObserver {
    if debug {
        super::read_stream::debug_phases::observe
    } else {
        super::list_spans::observe_backend
    }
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
        Self::empty_of(SourceKind::Store, graph, manifest, expected, key)
    }

    /// [`Self::empty`] for a source of the given kind.
    pub fn empty_of(
        kind: SourceKind,
        graph: &str,
        manifest: Manifest,
        expected: &SourceBinding,
        key: &str,
    ) -> Result<Self> {
        Self::empty_at(memory_db(None)?, kind, graph, manifest, expected, key)
    }

    /// [`Self::empty_of`] in a place where other threads can read it once its
    /// bootstrap is complete ([`Self::share`]). `None` without room for a replica
    /// of `db` bytes.
    #[cfg(unix)]
    pub(super) fn empty_shared(
        db: u64,
        kind: SourceKind,
        graph: &str,
        manifest: Manifest,
        expected: &SourceBinding,
        key: &str,
    ) -> Result<Option<Self>> {
        let Some((replica, building)) = view::build(view::room_for(db)) else {
            return Ok(None);
        };
        let mut board = Self::empty_at(replica.into(), kind, graph, manifest, expected, key)?;
        board.building = Some(building);
        Ok(Some(board))
    }

    /// Open a replica from [`Self::empty_shared`], its bootstrap complete, for
    /// other threads to read too. It passes the guards of a resumed image.
    #[cfg(unix)]
    pub(super) fn share(
        mut self,
        graph: &str,
        expected: &SourceBinding,
        key: &str,
    ) -> Result<Self> {
        let building = self
            .building
            .take()
            .filter(|_| self.bootstrapped && !self.broken)
            .ok_or_else(|| SdError::refused("replica bootstrap is incomplete"))?;
        let (kind, manifest) = (self.kind, self.manifest.clone());
        // Closes every connection of the builder.
        drop(self);
        let trust = Self::trust(graph, &manifest, expected, key)?;
        Self::resumed(kind, graph, manifest, trust, building.open()?.into())
    }

    fn empty_at(
        replica: Replica,
        kind: SourceKind,
        graph: &str,
        manifest: Manifest,
        expected: &SourceBinding,
        key: &str,
    ) -> Result<Self> {
        let trust = Self::trust(graph, &manifest, expected, key)?;
        if kind == SourceKind::Owner {
            replica
                .image
                .execute_batch(&format!(
                    "CREATE TABLE {KIND_TABLE} (id INTEGER PRIMARY KEY CHECK (id = 1), \
                     kind TEXT NOT NULL); INSERT INTO {KIND_TABLE} VALUES (1, 'owner');"
                ))
                .map_err(image_error)?;
        }
        let mut applier = Applier::open(&replica.store)?;
        applier.require_signed_bootstrap(trust)?;
        Ok(Self::assemble(
            replica, applier, graph, manifest, None, kind,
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
        Self::resume_of(SourceKind::Store, graph, manifest, expected, key, image)
    }

    /// [`Self::resume`] for a source of the given kind. An image of the other
    /// kind refuses, whatever else matches: its cursor counts another log.
    pub fn resume_of(
        kind: SourceKind,
        graph: &str,
        manifest: Manifest,
        expected: &SourceBinding,
        key: &str,
        image: &Path,
    ) -> Result<Self> {
        let trust = Self::trust(graph, &manifest, expected, key)?;
        let replica = memory_db(Some(image))
            .map_err(|_| SdError::refused("replica snapshot is not a store image"))?;
        Self::resumed(kind, graph, manifest, trust, replica)
    }

    /// [`Self::resume_of`], for other threads to read too ([`Self::views`]) if
    /// there is room for a replica of `db` bytes. Whatever fails there, a replica
    /// in this process's own memory decides whether the image is good.
    #[cfg(unix)]
    pub(super) fn resume_shared(
        db: u64,
        kind: SourceKind,
        graph: &str,
        manifest: Manifest,
        expected: &SourceBinding,
        key: &str,
        image: &Path,
    ) -> Result<Self> {
        let trust = Self::trust(graph, &manifest, expected, key)?;
        if let Some(shared) = view::open(image, view::room_for(db)) {
            let board = Self::resumed(kind, graph, manifest.clone(), trust, shared.into());
            if board.is_ok() {
                return board;
            }
        }
        Self::resume_of(kind, graph, manifest, expected, key, image)
    }

    /// [`Self::resume_of`], but the replica is the image FILE itself, opened
    /// in place: every frame applied commits to that file. Only for a private
    /// copy of an image that no other process reads.
    pub fn follow_file_of(
        kind: SourceKind,
        graph: &str,
        manifest: Manifest,
        expected: &SourceBinding,
        key: &str,
        image: &Path,
    ) -> Result<Self> {
        let trust = Self::trust(graph, &manifest, expected, key)?;
        let replica = file_db(image)
            .map_err(|_| SdError::refused("replica snapshot is not a store image"))?;
        Self::resumed(kind, graph, manifest, trust, replica)
    }

    /// The guards every resumed image passes, wherever its pages live.
    fn resumed(
        kind: SourceKind,
        graph: &str,
        manifest: Manifest,
        trust: BootstrapTrust,
        replica: Replica,
    ) -> Result<Self> {
        if image_kind(&replica.image)? != kind {
            return Err(SdError::refused(match kind {
                SourceKind::Store => {
                    "replica snapshot has another source kind: a graph-set owner's, not the \
                     server's own store"
                }
                SourceKind::Owner => {
                    "replica snapshot has another source kind: the server's own store, not a \
                     graph-set owner's"
                }
            }));
        }
        let mut applier = Applier::open(&replica.store)?;
        if let Some(held) = applier.progress().map(|p| &p.source) {
            if held.store_id != manifest.source.store_id {
                return Err(SdError::refused("replica snapshot is of another store"));
            }
            if held.log_epoch != manifest.source.log_epoch {
                return Err(SdError::refused("replica snapshot is of another log epoch"));
            }
        }
        applier
            .require_signed_bootstrap(trust)
            .map_err(|_| SdError::refused("replica snapshot is not this pinned bootstrap"))?;
        let resumable = applier.progress().is_some_and(|p| {
            p.source.store_id == manifest.source.store_id
                && p.source.log_epoch == manifest.source.log_epoch
                && p.source_tx >= manifest.watermark_tx
        });
        let committed = applier
            .progress()
            .filter(|p| resumable && witnessed(&replica.witness, p))
            .map(|p| p.source_tx);
        if committed.is_none() {
            return Err(SdError::refused(
                "replica snapshot has no committed bootstrap",
            ));
        }
        Ok(Self::assemble(
            replica, applier, graph, manifest, committed, kind,
        ))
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
        copy(&connection, &mut file)?;
        plain_journal(&file)
    }

    pub(super) fn image_source(&self) -> Result<ImageSource> {
        if !self.bootstrapped {
            return Err(SdError::refused("replica bootstrap is incomplete"));
        }
        if self.broken {
            return Err(SdError::refused(BROKEN));
        }
        Ok(self.image.clone())
    }

    /// The source transaction this replica holds, if any: of the last commit
    /// that was seen from outside the connection that made it.
    pub fn applied_source_tx(&self) -> Option<i64> {
        self.committed
    }

    /// Why this replica answers nothing any more, if a write to it failed.
    pub fn broken(&self) -> Option<&'static str> {
        self.broken.then_some(BROKEN)
    }

    /// Whether the replica is whole after a frame, with every write committed.
    ///
    /// A commit that fails leaves the store inside its transaction, with no way
    /// to end it from here. Every later frame would then be applied in there and
    /// answer `Ok`, while no other connection sees any of it. So an `Ok` is not
    /// taken as a commit: the witness must see the cursor. And a write that
    /// failed in the database itself is never repaired in place, because what the
    /// store still has in its memory may be from the lost transaction.
    fn whole(&mut self, applied: &quipu::Result<Outcome>) -> bool {
        match applied {
            Err(quipu::Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
                if !matches!(
                    e.code,
                    rusqlite::ErrorCode::ConstraintViolation | rusqlite::ErrorCode::TooBig
                ) =>
            {
                return false
            }
            Ok(Outcome::Bootstrapped { .. }) => {}
            // Nothing is committed before the end of the bootstrap, and until
            // then the witness must not look.
            _ if !self.bootstrapped => return true,
            // Held outside the store.
            Ok(Outcome::Buffered { .. } | Outcome::Ignored) => return true,
            // The applier undid what it had begun. Opening another one refuses a
            // store that still has a transaction open.
            Err(_)
            | Ok(Outcome::Refused { .. } | Outcome::Resume { .. } | Outcome::Stopped { .. }) => {
                let closed = Applier::open(self.backend.store())
                    .is_ok_and(|again| again.progress() == self.applier.progress());
                if !closed {
                    return false;
                }
            }
            Ok(_) => {}
        }
        let Some(progress) = self.applier.progress() else {
            return false;
        };
        let seen = witnessed(&self.witness, progress);
        if seen {
            self.committed = Some(progress.source_tx);
        }
        seen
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
        for (held, admitted, what) in [
            (&binding.store_id, &expected.store_id, "store"),
            (&binding.log_epoch, &expected.log_epoch, "log epoch"),
        ] {
            if held != admitted {
                return Err(SdError::refused(format!(
                    "replica bootstrap binding mismatch: it is of another {what}"
                )));
            }
        }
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

    /// `committed`: the cursor of a complete bootstrap, as the witness saw it.
    fn assemble(
        replica: Replica,
        applier: Applier,
        graph: &str,
        manifest: Manifest,
        committed: Option<i64>,
        kind: SourceKind,
    ) -> Self {
        let Replica {
            store,
            image,
            witness,
            readers,
        } = replica;
        let backend = |store| {
            let mut backend = QuipuBackend::read_only(store, graph);
            backend.set_read_observer(Some(super::list_spans::observe_backend));
            // The manifest admits exactly the board graphs (checked above), so
            // typed Directive links are outside this store.
            backend.set_board_scope_only(true);
            // Reuse store answers across proof renewals until the local head moves.
            backend.set_read_memo(true);
            backend
        };
        #[cfg(unix)]
        let views: Vec<BoardView> = readers
            .into_iter()
            .map(|(store, cut)| {
                let binding = SourceBinding {
                    store_id: manifest.source.store_id.clone(),
                    log_epoch: manifest.source.log_epoch.clone(),
                    scope_digest: manifest.scope_digest.clone(),
                    policy_digest: manifest.policy_digest.clone(),
                };
                let graphs = manifest.scope.iter().cloned().collect();
                BoardView::new(backend(store), cut, binding, graphs)
            })
            .collect();
        #[cfg(not(unix))]
        drop(readers);
        Self {
            backend: backend(store),
            image: ImageSource(std::sync::Arc::new(std::sync::Mutex::new(image))),
            witness,
            bootstrapped: committed.is_some(),
            committed,
            broken: false,
            applier,
            manifest,
            kind,
            moved: None,
            returned: false,
            #[cfg(unix)]
            debug_phases: false,
            #[cfg(unix)]
            shared: !views.is_empty(),
            #[cfg(unix)]
            views,
            #[cfg(unix)]
            building: None,
        }
    }

    /// Take the read access for other threads: [`VIEWS`] of them, or none when
    /// the replica is not shared or they were taken before.
    #[cfg(unix)]
    pub(super) fn views(&mut self) -> Vec<BoardView> {
        std::mem::take(&mut self.views)
    }

    /// The proof other threads read under, as of `now_ms`.
    #[cfg(unix)]
    pub(super) fn standing(&self, now_ms: u64) -> Standing {
        let fresh = self.applier.freshness(now_ms);
        Standing {
            proven: self
                .proven(now_ms, u64::MAX)
                .map(|(_, bound)| now_ms.saturating_sub(bound))
                .map_err(|e| e.message),
            source_tx: self.committed,
            last_frame: fresh.last_frame_age_ms.map(|a| now_ms.saturating_sub(a)),
        }
    }

    /// Pages in the shared replica's write-ahead log and in the replica. With
    /// `reset`, which is for when nobody reads, the log is also emptied: it is
    /// memory, and SQLite only ever reuses it. Never waits for anything.
    #[cfg(unix)]
    pub(super) fn log_pages(&self, reset: bool) -> Option<(u64, u64)> {
        if !self.shared {
            return None;
        }
        // An image copy is using the connection: another time.
        let db = self.image.0.try_lock().ok()?;
        db.busy_timeout(std::time::Duration::ZERO).ok()?;
        let mode = if reset { "TRUNCATE" } else { "PASSIVE" };
        let log: i64 = db
            .query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |r| r.get(1))
            .ok()?;
        let pages: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).ok()?;
        Some((u64::try_from(log).ok()?, u64::try_from(pages).ok()?))
    }

    /// Feed an unchanged transport frame to the ONE shared applier.
    /// Legacy unsigned change pages are deliberately not an input here.
    /// After a write that failed, every frame is refused ([`Self::broken`]).
    pub fn apply_frame(&mut self, event: &str, data: &str, now_ms: u64) -> Result<Outcome> {
        if self.broken {
            return Err(SdError::refused(BROKEN));
        }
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
        } else if !event.starts_with("quipu.replicate.")
            || !(self.bootstrapped || self.moved.is_some())
        {
            return Err(SdError::refused(
                "replica needs its committed bootstrap and signed stream",
            ));
        }
        let applied = self
            .backend
            .apply_replica_frame(&mut self.applier, event, data, now_ms);
        if !self.whole(&applied) {
            self.broken = true;
            self.applier.end_session();
            return Err(SdError::refused(match applied {
                Err(e) => format!("{BROKEN} ({e})"),
                Ok(_) => BROKEN.into(),
            }));
        }
        let outcome = match applied {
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
                let moved = matches!(outcome, Outcome::Rebootstrap { .. })
                    .then(|| Moved::signed(event, data, &self.manifest.source))
                    .flatten();
                // Graphs that moved away leave the source's log as it was: if
                // they come back, it continues after this replica's cursor.
                // Every other end is final for this replica.
                if moved != Some(Moved::Graphs) {
                    self.bootstrapped = false;
                }
                self.moved = moved.or(self.moved);
                self.applier.end_session();
            }
            Outcome::SessionOpened { .. } if !self.bootstrapped => {
                // The admitted source signed this, so it is back. Its log ended
                // for this replica, which must be built again.
                self.returned = true;
                self.applier.end_session();
            }
            Outcome::ProofAccepted { .. } => self.moved = None,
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

    /// The source refused as no longer the admitted one: refuse every read
    /// until it proves itself again.
    pub fn source_moved(&mut self, moved: Moved) {
        self.moved = Some(moved);
        self.disconnect();
    }

    /// Why reads are refused although the replica itself is whole, if the
    /// source moved.
    pub fn moved(&self) -> Option<Moved> {
        self.moved
    }

    /// The source ended the log this replica holds; it can never continue.
    pub fn lineage_ended(&self) -> bool {
        !self.bootstrapped
    }

    /// The admitted source returned after it ended this replica's log.
    pub fn needs_restart(&self) -> bool {
        self.returned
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
        if self.broken {
            return Err(SdError::refused(BROKEN));
        }
        let applied = self.applier.progress().map_or(0, |p| p.source_tx);
        Ok(quipu::replicate_source::StreamRequest {
            graphs: self.manifest.scope.clone(),
            context_graphs: self.manifest.context_graphs.clone(),
            since: applied.max(self.applier.coverage().unwrap_or(0)),
            expected_store_id: self.manifest.source.store_id.clone(),
        })
    }

    /// The `/replicate/stream` body that continues this replica, in the form
    /// of its source kind. The two forms are never mixed, and the store and
    /// epoch are always the admitted ones the cursor counts in.
    #[cfg(unix)]
    pub(super) fn stream_body(&self) -> Result<Json> {
        let since = if self.bootstrapped || self.moved.is_none() {
            self.stream_request()?.since
        } else {
            // Only asks whether the admitted source is back: a rebuilt replica
            // would start here.
            self.manifest.watermark_tx
        };
        let (scope, context) = (&self.manifest.scope, &self.manifest.context_graphs);
        let source = &self.manifest.source;
        Ok(match self.kind {
            SourceKind::Store => serde_json::json!({
                "graphs": scope, "context_graphs": context,
                "since": since, "expected_store_id": source.store_id,
            }),
            SourceKind::Owner => serde_json::json!({
                "graphs": scope, "context_graphs": context,
                "owner_cursor": {
                    "store_id": source.store_id, "log_epoch": source.log_epoch, "local_tx": since,
                },
            }),
        })
    }

    /// The current staleness bound (ms since the latest answered challenge was
    /// sent), or None while freshness is UNKNOWN.
    pub(crate) fn staleness_bound(&self, now_ms: u64) -> Option<u64> {
        if !self.bootstrapped || self.moved.is_some() || self.broken {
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
            .committed
            .map_or("UNKNOWN".to_owned(), |tx| tx.to_string());
        // A broken replica's own head can be one that no commit has.
        let local_tx = self
            .backend
            .store()
            .transaction_head()
            .ok()
            .filter(|_| !self.broken)
            .map_or("UNKNOWN".to_owned(), |t| t.to_string());
        format!(
            "staleness bound {}, last frame {} ago, source tx {source_tx}, local tx {local_tx}",
            ms(fresh.staleness_bound_ms),
            ms(fresh.last_frame_age_ms),
        )
    }

    /// The applier's cursor and the staleness bound, when a read may be served.
    fn proven(&self, now_ms: u64, max_ms: u64) -> Result<(&quipu::applier::Progress, u64)> {
        if self.broken {
            return Err(SdError::refused(BROKEN));
        }
        if self.returned {
            return Err(SdError::refused(
                "the board source moved and is back, but it ended this replica's log: restart the \
                 reader to rebuild it from the pinned bootstrap",
            ));
        }
        if let Some(moved) = self.moved {
            return Err(SdError::refused(moved.message()));
        }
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
        let bound = fresh
            .staleness_bound_ms
            .ok_or_else(|| SdError::refused("replica proof missing"))?;
        Ok((p, bound))
    }

    fn progress(&self, now_ms: u64, max_ms: u64) -> Result<(AppliedProgress, u64)> {
        let (p, bound) = self.proven(now_ms, max_ms)?;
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
                heartbeat_age_ms: self.applier.freshness(now_ms).last_frame_age_ms,
            },
            bound,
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
        self.backend.set_read_observer(Some(observer(enabled)));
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

/// A replica database: the applier's store, the connection that copies images,
/// the one that proves commits, and a pair of read-only connections for each
/// other thread that reads it.
struct Replica {
    store: Store,
    image: rusqlite::Connection,
    witness: rusqlite::Connection,
    readers: Vec<(Store, rusqlite::Connection)>,
}

#[cfg(unix)]
impl From<view::SharedDb> for Replica {
    fn from(db: view::SharedDb) -> Self {
        Self {
            store: db.store,
            image: db.image,
            witness: db.witness,
            readers: db.readers,
        }
    }
}

/// Whether `witness` sees `progress` committed. What it cannot read is not.
fn witnessed(witness: &rusqlite::Connection, progress: &quipu::applier::Progress) -> bool {
    witness
        .prepare_cached(
            "SELECT 1 FROM replica_progress \
             WHERE id = 1 AND store_id = ?1 AND log_epoch = ?2 AND source_tx = ?3",
        )
        .and_then(|mut cursor| {
            cursor.exists(rusqlite::params![
                progress.source.store_id,
                progress.source.log_epoch,
                progress.source_tx
            ])
        })
        .unwrap_or(false)
}

/// A new replica database: an in-memory store with a second connection to
/// the same database for image copies. With `image`, the database is filled
/// from that file before the store opens it, so the store initializes the
/// image exactly as it would a deserialized one.
///
/// The database is a named in-memory database with a shared cache, unique to
/// this process and call. It holds no file and lives as long as either
/// connection; unlike a `memdb` image, its pages are allocated one by one.
fn memory_db(image: Option<&Path>) -> Result<Replica> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let uri = format!(
        "file:sd-replica-{}-{n}?mode=memory&cache=shared",
        std::process::id()
    );
    let open = || {
        rusqlite::Connection::open_with_flags(
            &uri,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                | rusqlite::OpenFlags::SQLITE_OPEN_URI
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(image_error)
    };
    let mut copies = open()?;
    if let Some(path) = image {
        let source = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(image_error)?;
        copy(&source, &mut copies)?;
    }
    let store = Store::open(&uri)?;
    Ok(Replica {
        store,
        image: copies,
        witness: open()?,
        readers: vec![],
    })
}

/// A replica that is an image file opened in place, with a second connection
/// to the same file.
fn file_db(path: &Path) -> Result<Replica> {
    let name = path
        .to_str()
        .ok_or_else(|| SdError::refused("replica snapshot path is not UTF-8"))?;
    let open = || {
        rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(image_error)
    };
    let copies = open()?;
    // Refuse what is not a database before the store would initialize it.
    image_kind(&copies)?;
    let store = Store::open(name)?;
    Ok(Replica {
        store,
        image: copies,
        witness: open()?,
        readers: vec![],
    })
}

/// The source kind an image was written for.
fn image_kind(db: &rusqlite::Connection) -> Result<SourceKind> {
    let stated: bool = db
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [KIND_TABLE],
            |r| r.get(0),
        )
        .map_err(image_error)?;
    if !stated {
        return Ok(SourceKind::Store);
    }
    let kind = db.query_row(&format!("SELECT kind FROM {KIND_TABLE}"), [], |r| {
        r.get::<_, String>(0)
    });
    match kind.as_deref() {
        Ok("owner") => Ok(SourceKind::Owner),
        _ => Err(SdError::refused(
            "replica snapshot states an unknown source kind",
        )),
    }
}

/// Copy one whole database into another, a bounded number of pages per step.
fn copy(from: &rusqlite::Connection, to: &mut rusqlite::Connection) -> Result<()> {
    rusqlite::backup::Backup::new(from, to)
        .and_then(|b| b.run_to_completion(COPY_PAGES, std::time::Duration::ZERO, None))
        .map_err(image_error)
}

/// Leave a copied image in the rollback journal format every image has, so any
/// reader version opens it read-only. A copy of a shared replica says WAL.
fn plain_journal(image: &rusqlite::Connection) -> Result<()> {
    let mode: String = image
        .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
        .map_err(image_error)?;
    if mode != "delete" {
        return Err(SdError::refused("replica image journal not closed"));
    }
    Ok(())
}

/// The same failure a store error is (`quipu: sqlite error: ...`).
fn image_error(e: rusqlite::Error) -> SdError {
    quipu::Error::from(e).into()
}

/// Owns only the backup connection. SQLite serializes access to the shared
/// in-memory pager for one step at a time. Its online backup of an in-memory
/// database starts over at every commit to it, by any connection: the pager
/// has no file to write committed pages through, so it cannot update the
/// pages already copied (the serving loop holds frames for a copy instead).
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

    #[cfg(unix)]
    pub(super) fn write_steps(
        &self,
        path: &Path,
        mut before_step: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let mut file = Self::destination(path)?;
        let source = self.connection()?;
        Self::copy_steps(&source, &mut file, &mut before_step)?;
        plain_journal(&file)
    }

    #[cfg(unix)]
    fn copy_steps(
        source: &rusqlite::Connection,
        file: &mut rusqlite::Connection,
        mut before_step: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        use rusqlite::backup::{Backup, StepResult};
        let backup = Backup::new(source, file).map_err(image_error)?;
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
                    // Let a queued reader acquire the shared pager before
                    // the next batch, even when the writer stays runnable.
                    std::thread::sleep(std::time::Duration::from_micros(50));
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

#[cfg(all(test, unix))]
impl ImageSource {
    /// Copy part of the image, run `between`, copy one more step, and say
    /// whether the copy started over.
    pub(super) fn restarted_by(&self, path: &Path, between: impl FnOnce()) -> bool {
        use rusqlite::backup::Backup;
        std::fs::File::create(path).unwrap();
        let mut file = Self::destination(path).unwrap();
        let source = self.connection().unwrap();
        let backup = Backup::new(&source, &mut file).unwrap();
        backup.step(8).unwrap();
        let before = backup.progress();
        let done = before.pagecount - before.remaining;
        // The store writes through its own connection, not this mutex.
        between();
        backup.step(1).unwrap();
        let after = backup.progress();
        after.pagecount - after.remaining < done + 1
    }
}
