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

    fn resume(&self, path: &Path) -> Result<StreamBoard> {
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

fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Write the committed replica to `path` atomically: a new private file next
/// to it, synced, then renamed over the old image.
pub(super) fn write(board: &StreamBoard, path: &Path) -> Result<()> {
    let partial = partial_path(path)?;
    // A partial left by a crash is ours; never follow or adopt it.
    let _ = fs::remove_file(&partial);
    let mut file = io(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&partial))?;
    let written = board.snapshot(|image| file.write_all(image).and_then(|()| file.sync_all()));
    let result = written
        .and_then(io)
        .and_then(|()| io(fs::rename(&partial, path)));
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// Delete the image: the stream ended the lineage it was written under.
pub(super) fn discard(path: &Path) {
    if fs::remove_file(path).is_ok() {
        eprintln!("sd read-stream: snapshot discarded: the stream ended its lineage");
    }
}

fn partial_path(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| unknown("snapshot path has no file name"))?;
    let mut partial = name.to_os_string();
    partial.push(".partial");
    Ok(path.with_file_name(partial))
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
