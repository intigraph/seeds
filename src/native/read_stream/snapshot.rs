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
    /// A temporary file that could not be removed after publication, and why.
    /// The image is published and verified; only the cleanup failed.
    pub temp_left: Option<(PathBuf, String)>,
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
        self.write_offline_snapshot_with(staged, |board, temp, file| {
            board.snapshot(temp)?;
            io(file.sync_all())
        })
    }

    /// `--write-snapshot`, with the image produced by `fill` into the
    /// temporary file it is given by path and open handle (tests).
    ///
    /// The staged path must not exist and must not name any input this
    /// command reads or the reader serves from. The image goes to a temporary
    /// file this call creates exclusively; it is resumed from there under the
    /// same pin, and only then published to `staged` with `link()`, which
    /// never replaces an existing file. Removal of the temporary file is always
    /// attempted, and nothing else is ever removed; a removal that fails is
    /// reported (see [`Self::write_offline_snapshot_using`]). On any error
    /// `staged` was never created.
    pub(super) fn write_offline_snapshot_with(
        &self,
        staged: &Path,
        fill: impl FnOnce(&StreamBoard, &Path, &mut fs::File) -> Result<()>,
    ) -> Result<Offline> {
        self.write_offline_snapshot_using(staged, fill, |temp| fs::remove_file(temp))
    }

    /// [`Self::write_offline_snapshot_with`], with the temporary file's removal
    /// injected (tests). A removal that fails is reported, never ignored: on
    /// error it is appended to the error; after publication the image stays
    /// published and [`Offline::temp_left`] names the file left behind.
    pub(super) fn write_offline_snapshot_using(
        &self,
        staged: &Path,
        fill: impl FnOnce(&StreamBoard, &mut fs::File) -> Result<()>,
        remove: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> Result<Offline> {
        private_parent(staged, "staged snapshot")?;
        if fs::symlink_metadata(staged).is_ok() {
            return Err(SdError::refused(
                "--write-snapshot refuses an existing staged path (file, directory or symlink); name a new one",
            ));
        }
        let inputs = [
            Some(&self.manifest),
            Some(&self.bootstrap),
            Some(&self.replication_credential_file),
            Some(&self.socket),
            self.snapshot.as_ref(),
        ];
        if inputs
            .into_iter()
            .flatten()
            .any(|input| same_image_path(input, staged))
        {
            return Err(SdError::refused(
                "--write-snapshot refuses a staged path that names a reader input or the active snapshot",
            ));
        }
        let replaying = Instant::now();
        let board = self.bootstrap()?;
        let replay_ms = replaying.elapsed().as_millis();
        let replayed_tx = board
            .applied_source_tx()
            .ok_or_else(|| SdError::refused("replica bootstrap has no committed cursor"))?;
        let writing = Instant::now();
        let (temp, mut file) = create_temp(staged, self.snapshot.as_deref())?;
        let published = fill(&board, &temp, &mut file)
            .and_then(|()| {
                drop(file);
                drop(board);
                // The reported cursor is the RESUMED image's, never the bootstrap's.
                self.verify_image(&temp, replayed_tx)
            })
            // The size is the verified temporary file's, read before
            // publication, so nothing after link() can fail the run.
            .and_then(|tx| io(fs::symlink_metadata(&temp)).map(|m| (tx, m.len())))
            .and_then(|(tx, bytes)| match fs::hard_link(&temp, staged) {
                Ok(()) => Ok((tx, bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(SdError::refused(
                    "staged path exists now (created after the check); it was not replaced",
                )),
                Err(e) => io(Err(e)),
            });
        let removed = remove(&temp).err().map(|r| r.to_string());
        let (source_tx, bytes) = match published {
            Ok(done) => done,
            Err(mut e) => {
                if let Some(r) = &removed {
                    e.message = format!(
                        "{}; the temporary file {} was not removed: {r}",
                        e.message,
                        temp.display()
                    );
                    e.details = Some(json!({"snapshot_cleanup": "failed", "published": false}));
                }
                return Err(e);
            }
        };
        let temp_left = removed.map(|r| (temp.clone(), r));
        Ok(Offline {
            path: staged.to_path_buf(),
            replay_ms,
            write_ms: writing.elapsed().as_millis(),
            bytes,
            source_tx,
            temp_left,
        })
    }

    /// An image must resume strictly under this pin at exactly `source_tx`.
    pub(super) fn verify_image(&self, image: &Path, source_tx: i64) -> Result<i64> {
        self.resume(image)
            .and_then(|resumed| match resumed.applied_source_tx() {
                Some(tx) if tx == source_tx => Ok(tx),
                other => Err(SdError::refused(format!(
                    "snapshot image resumed at source_tx {other:?}, not the bootstrap's {source_tx}"
                ))),
            })
    }

    pub(super) fn resume(&self, path: &Path) -> Result<StreamBoard> {
        let pinned = private_file(&self.manifest, 1024 * 1024)?;
        if super::super::attest::sha256_hex(&pinned) != self.manifest_sha256 {
            return Err(unknown("bootstrap manifest differs from its operator pin"));
        }
        // The image is copied into memory page by page from its path, never
        // read into one buffer. The checked file must still be the one at
        // that path, unchanged, once the copy is done.
        let (file, len) = private_open(path, MAX_BOOTSTRAP)?;
        let board = StreamBoard::resume(
            &self.graph,
            decode(&pinned)?,
            &self.binding(),
            &self.stream_key,
            path,
        )?;
        let checked = io(file.metadata())?;
        let named = io(fs::symlink_metadata(path))?;
        if checked.len() != len
            || named.dev() != checked.dev()
            || named.ino() != checked.ino()
            || named.len() != len
        {
            return Err(unknown("snapshot changed while it was read"));
        }
        Ok(board)
    }
}

/// One image path, however spelled: same name in the same resolved directory,
/// or the same file after symlinks (a symlink or hard link to it).
pub(super) fn same_image_path(active: &Path, staged: &Path) -> bool {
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
    let (temp, file) = create_temp(path, None)?;
    let written = board.snapshot(&temp).and_then(|()| io(file.sync_all()));
    drop(file);
    let result = written.and_then(|()| io(fs::rename(&temp, path)));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// A temporary file next to `path`, unique to this process and call (never
/// derived from the caller's name alone), created exclusively without
/// following a symlink, and never `active`. Only the file this returns may be
/// removed by its caller: a pre-existing file next to the image is untouched.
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

/// The serving loop's periodic image write, when one is due. Returns whether
/// an image was written, or `None` when none was due. A failed write is
/// logged and is never an error: the reader keeps serving, the previous
/// image stays in place, and the next attempt waits a full interval.
pub(super) fn refresh_if_due(
    board: &StreamBoard,
    path: &Path,
    refresh: &mut Refresh,
    now: u64,
) -> Option<bool> {
    if !refresh.due(now) {
        return None;
    }
    let started = Instant::now();
    let written = match write(board, path) {
        Ok(()) => {
            eprintln!(
                "sd read-stream: snapshot written ms={}",
                started.elapsed().as_millis()
            );
            true
        }
        Err(e) => {
            eprintln!(
                "sd read-stream: snapshot not written: {}",
                refusal_reason(&e.message)
            );
            false
        }
    };
    // A failed write retries at the next interval, not every pass.
    refresh.written(now);
    Some(written)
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
