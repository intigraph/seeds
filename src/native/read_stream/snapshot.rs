//! A restart resumes the replica from its own snapshot, not the bootstrap cut.
//!
//! Replaying a full-board cut writes every fact through quipu's guarded write
//! path: about 10k facts/s, so a ~2.1M-fact board takes minutes, and the socket
//! does not exist until it finishes. Every reader restart was a board outage
//! that long. With `snapshot` set in the operator packet, the reader writes
//! the committed replica image to that private file after bootstrap and
//! periodically while it runs, and a restart opens the image (seconds) and
//! resumes the signed stream from its cursor.
//!
//! The image is trusted like the packet itself: a private regular file owned
//! by this UID, in a private directory. It is accepted only for the exact
//! operator pin it was written under (the applier's persisted admission), and
//! only with a committed bootstrap. Reads stay refused until a fresh signed
//! proof arrives, as after a bootstrap. Any refusal falls back to the pinned
//! cut, and a stream that ends the lineage (rebootstrap, revoke, epoch end)
//! deletes the image, so a restart never resumes a lineage the source ended.
use super::*;

/// A snapshot is refreshed at most this often, and only after frames were
/// applied, so a restart replays at most this much of the stream. The write
/// runs on the apply loop (measured 1.3 s for a 540 MB image).
pub(super) const REFRESH_EVERY_MS: u64 = 15 * 60 * 1000;

/// What `--write-snapshot` wrote.
#[derive(Debug)]
pub(super) struct Offline {
    pub path: PathBuf,
    pub replay_ms: u128,
    pub write_ms: u128,
    pub bytes: u64,
    pub source_tx: i64,
}

/// Where a startup replica came from, for the startup log line.
pub(super) enum Origin {
    Snapshot,
    Bootstrap,
}

impl Config {
    /// The replica a starting reader serves: its snapshot when one resumes,
    /// else the pinned bootstrap cut (then snapshotted, when configured).
    pub(super) fn startup_board(&self) -> Result<(StreamBoard, Origin)> {
        if let Some(path) = &self.snapshot {
            match self.resume(path) {
                Ok(board) => return Ok((board, Origin::Snapshot)),
                Err(e) if path_exists(path) => {
                    eprintln!(
                        "sd read-stream: snapshot not resumed, replaying the pinned bootstrap: {}",
                        refusal_reason(&e.message)
                    );
                }
                Err(_) => {}
            }
        }
        let board = self.bootstrap()?;
        if let Some(path) = &self.snapshot {
            if let Err(e) = write(&board, path) {
                eprintln!(
                    "sd read-stream: snapshot not written: {}",
                    refusal_reason(&e.message)
                );
            }
        }
        Ok((board, Origin::Bootstrap))
    }

    /// `--write-snapshot`: replay the pinned cut (never an existing image),
    /// write its image to `staged`, then drop the board and resume the image
    /// strictly under this pin; the cursor must equal the bootstrap's. A staged
    /// image that fails that check is removed, so it can never be installed.
    pub(super) fn write_offline_snapshot(&self, staged: &Path) -> Result<Offline> {
        let active = self.snapshot.clone();
        self.write_offline_snapshot_with(staged, move |board, path| {
            write_guarded(board, path, active.as_deref())
        })
    }

    pub(super) fn write_offline_snapshot_with(
        &self,
        staged: &Path,
        write: impl FnOnce(&StreamBoard, &Path) -> Result<()>,
    ) -> Result<Offline> {
        private_parent(staged, "staged snapshot")?;
        // A symlink is refused even when it dangles: it could name the active
        // image before that image exists.
        if fs::symlink_metadata(staged).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(SdError::refused(
                "--write-snapshot refuses a symlinked staged path",
            ));
        }
        if let Some(active) = &self.snapshot {
            if same_image_path(active, staged) {
                return Err(SdError::refused(
                    "--write-snapshot refuses the packet's active snapshot path; stage the image elsewhere",
                ));
            }
        }
        let replaying = Instant::now();
        let board = self.bootstrap()?;
        let replay_ms = replaying.elapsed().as_millis();
        let replayed_tx = board
            .applied_source_tx()
            .ok_or_else(|| SdError::refused("replica bootstrap has no committed cursor"))?;
        let writing = Instant::now();
        write(&board, staged)?;
        let write_ms = writing.elapsed().as_millis();
        drop(board);
        // The reported cursor is the RESUMED image's, never the bootstrap's.
        let source_tx = self.verify_staged(staged, replayed_tx)?;
        let bytes = io(fs::symlink_metadata(staged))?.len();
        Ok(Offline {
            path: staged.to_path_buf(),
            replay_ms,
            write_ms,
            bytes,
            source_tx,
        })
    }

    /// A staged image must resume strictly under this pin at exactly
    /// `source_tx`; otherwise it is removed, so it can never be installed.
    pub(super) fn verify_staged(&self, staged: &Path, source_tx: i64) -> Result<i64> {
        let verified = self
            .resume(staged)
            .and_then(|resumed| match resumed.applied_source_tx() {
                Some(tx) if tx == source_tx => Ok(tx),
                other => Err(SdError::refused(format!(
                    "staged snapshot resumed at source_tx {other:?}, not the bootstrap's {source_tx}"
                ))),
            });
        if verified.is_err() {
            let _ = fs::remove_file(staged);
        }
        verified
    }

    pub(super) fn resume(&self, path: &Path) -> Result<StreamBoard> {
        let pinned = private_file(&self.manifest, 1024 * 1024)?;
        if super::super::attest::sha256_hex(&pinned) != self.manifest_sha256 {
            return Err(unknown("bootstrap manifest differs from its operator pin"));
        }
        let (file, len) = private_open(path, MAX_BOOTSTRAP)?;
        let mut image = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        io(file.take(len + 1).read_to_end(&mut image))?;
        if image.len() as u64 != len {
            return Err(unknown("snapshot changed while it was read"));
        }
        StreamBoard::resume(
            &self.graph,
            decode(&pinned)?,
            &self.binding(),
            &self.stream_key,
            &image,
        )
    }
}

/// One image path, however spelled: same name in the same resolved directory,
/// or the same file after symlinks (a symlink or hard link to it).
fn same_image_path(active: &Path, staged: &Path) -> bool {
    let dir = |p: &Path| p.parent().and_then(|d| fs::canonicalize(d).ok());
    if active == staged
        || (active.file_name() == staged.file_name()
            && dir(active).is_some()
            && dir(active) == dir(staged))
    {
        return true;
    }
    match (fs::metadata(active), fs::metadata(staged)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Write the committed replica to `path` atomically: a new private file next
/// to it, synced, then renamed over the old image.
pub(super) fn write(board: &StreamBoard, path: &Path) -> Result<()> {
    write_guarded(board, path, None)
}

/// [`write`], refusing a temporary file that is (after symlinks) `active`.
///
/// The temporary name is unique to this process and call, never derived from a
/// caller-chosen name alone, and it is created exclusively (`O_EXCL`, no
/// symlink follow). Only the file this call created is ever removed: a
/// pre-existing file next to the image, whatever its name, is never touched.
pub(super) fn write_guarded(board: &StreamBoard, path: &Path, active: Option<&Path>) -> Result<()> {
    let (temp, mut file) = create_temp(path, active)?;
    let written = board.snapshot(|image| file.write_all(image).and_then(|()| file.sync_all()));
    drop(file);
    let result = written
        .and_then(io)
        .and_then(|()| io(fs::rename(&temp, path)));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn create_temp(path: &Path, active: Option<&Path>) -> Result<(PathBuf, fs::File)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = path
        .file_name()
        .ok_or_else(|| unknown("snapshot path has no file name"))?;
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for _ in 0..8 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut temp = std::ffi::OsString::from(".");
        temp.push(name);
        temp.push(format!(".{}.{nanos}.{n}.tmp", std::process::id()));
        let temp = path.with_file_name(temp);
        if active.is_some_and(|a| same_image_path(a, &temp)) {
            continue;
        }
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)
        {
            Ok(file) => return Ok((temp, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return io(Err(e)),
        }
    }
    Err(unknown("no unique snapshot temporary name"))
}

/// Delete the image: the stream ended the lineage it was written under.
pub(super) fn discard(path: &Path) {
    if fs::remove_file(path).is_ok() {
        eprintln!("sd read-stream: snapshot discarded: the stream ended its lineage");
    }
}

/// Whether an applied frame's outcome ends the lineage a snapshot holds.
pub(super) fn ends_lineage(outcome: &quipu::applier::Outcome) -> bool {
    use quipu::applier::Outcome as O;
    matches!(
        outcome,
        O::Rebootstrap { .. } | O::Revoked { .. } | O::Stopped { .. }
    )
}

/// The periodic refresh: due when frames were applied since the last image
/// and the interval has passed.
pub(super) struct Refresh {
    at: u64,
    dirty: bool,
}

impl Refresh {
    pub(super) fn new(now: u64) -> Self {
        Self {
            at: now,
            dirty: false,
        }
    }
    pub(super) fn applied(&mut self) {
        self.dirty = true;
    }
    pub(super) fn due(&self, now: u64) -> bool {
        self.dirty && now.saturating_sub(self.at) >= REFRESH_EVERY_MS
    }
    pub(super) fn written(&mut self, now: u64) {
        self.at = now;
        self.dirty = false;
    }
}
