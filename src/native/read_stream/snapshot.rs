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
use super::super::stream_projection::SNAPSHOT_RESTART_LIMIT;
use super::*;
use std::sync::{Arc, Mutex};
use xattr::FileExt;

/// Normal refresh interval after bootstrap or a completed write. A refresh
/// rewrites the whole image, so the interval sets the bytes written per day.
pub(super) const REFRESH_EVERY_MS: u64 = 60 * 60 * 1000;

/// The longest wait after a first copy that kept starting over.
const MAX_RETRY_MS: u64 = 15 * 60 * 1000;

const FIRST_RETRY_MS: u64 = 60_000;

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
#[derive(Clone, Copy)]
pub(super) enum Origin {
    Snapshot,
    Bootstrap,
}

impl Config {
    /// The replica a starting reader serves: its snapshot when one resumes,
    /// else the pinned bootstrap cut (then snapshotted, when configured).
    pub(super) fn startup_board(&self) -> Result<(StreamBoard, Origin)> {
        if let Some(path) = &self.snapshot {
            match self.resume_at(path, true) {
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
        let board = self.bootstrap_at(MAX_BOOTSTRAP, true)?;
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
        fill: impl FnOnce(&StreamBoard, &Path, &mut fs::File) -> Result<()>,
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

    /// A private copy of an image, opened in place to follow the stream.
    pub(super) fn follow_file(&self, path: &Path) -> Result<StreamBoard> {
        let pinned = private_file(&self.manifest, 1024 * 1024)?;
        if super::super::attest::sha256_hex(&pinned) != self.manifest_sha256 {
            return Err(unknown("bootstrap manifest differs from its operator pin"));
        }
        StreamBoard::follow_file_of(
            self.source_kind(),
            &self.graph,
            decode(&pinned)?,
            &self.binding(),
            &self.stream_key,
            path,
        )
    }

    pub(super) fn resume(&self, path: &Path) -> Result<StreamBoard> {
        self.resume_at(path, false)
    }

    /// `shared`: into a replica the render threads can read too, when there is
    /// room for it.
    fn resume_at(&self, path: &Path, shared: bool) -> Result<StreamBoard> {
        let pinned = private_file(&self.manifest, 1024 * 1024)?;
        if super::super::attest::sha256_hex(&pinned) != self.manifest_sha256 {
            return Err(unknown("bootstrap manifest differs from its operator pin"));
        }
        // The image is copied into memory page by page from its path, never
        // read into one buffer. The checked file must still be the one at
        // that path, unchanged, once the copy is done.
        let (file, len) = private_open(path, MAX_BOOTSTRAP)?;
        let (kind, manifest, binding) = (self.source_kind(), decode(&pinned)?, self.binding());
        let (graph, key) = (&self.graph, &self.stream_key);
        let board = if shared {
            let need = len.saturating_add(len / 2);
            StreamBoard::resume_shared(need, kind, graph, manifest, &binding, key, path)?
        } else {
            StreamBoard::resume_of(kind, graph, manifest, &binding, key, path)?
        };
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

/// Cancellation and rename share a gate. Neither copying nor syncing holds it,
/// so dropping the loop never joins a worker or waits for the image to flush.
#[derive(Default)]
struct Gate(Mutex<bool>);

impl Gate {
    fn cancel(&self) {
        *self.0.lock().unwrap() = true;
    }

    fn check(&self) -> Result<std::sync::MutexGuard<'_, bool>> {
        let guard = self.0.lock().unwrap();
        if *guard {
            return Err(unknown("snapshot cancelled"));
        }
        Ok(guard)
    }
}

/// Copy steps (up to 256 KiB each) between two releases of the image's pages.
const RELEASE_STEPS: usize = 64;

/// Write the image's dirty pages to disk and drop them from the page cache.
/// They count towards the reader's own memory limit, and an image is as large
/// as the replica: left to pile up they reach the limit, and then the kernel
/// stalls the copy while it holds the pager lock that every read needs. Call
/// it between steps, when the worker does not hold that lock.
/// Best effort: the final sync is what makes the image durable.
fn release_pages(file: &fs::File) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is open for the whole block and neither call touches
        // this process's memory. A zero length means to the end of the file.
        unsafe {
            libc::sync_file_range(
                fd,
                0,
                0,
                libc::SYNC_FILE_RANGE_WAIT_BEFORE
                    | libc::SYNC_FILE_RANGE_WRITE
                    | libc::SYNC_FILE_RANGE_WAIT_AFTER,
            );
            libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_DONTNEED);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;
}

struct Temporary {
    path: PathBuf,
    published: bool,
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
        // A store opened on the file leaves these beside it.
        for sibling in SIBLINGS {
            let mut name = self.path.clone().into_os_string();
            name.push(sibling);
            let _ = fs::remove_file(name);
        }
    }
}

/// What a store opened on a file can leave beside it.
const SIBLINGS: [&str; 3] = ["-wal", "-shm", ".writer-lease"];

#[derive(Default)]
struct Image {
    identity: Option<(u64, u64)>,
    modified: Option<SystemTime>,
    tx: Option<i64>,
    /// Set when the image was refreshed from the previous one.
    refreshed: Option<Refreshed>,
}

impl Image {
    fn sample(file: &fs::File, tx: Option<i64>) -> Self {
        let meta = file.metadata().ok();
        Self {
            identity: meta.as_ref().map(|m| (m.dev(), m.ino())),
            modified: meta.and_then(|m| m.modified().ok()),
            tx,
            refreshed: None,
        }
    }

    fn matches(&self, meta: &fs::Metadata) -> bool {
        self.identity == Some((meta.dev(), meta.ino())) && self.modified == meta.modified().ok()
    }
}

/// What one refresh of the image file did, for its log line.
#[derive(Clone, Copy, Debug)]
pub(super) struct Refreshed {
    /// Source transactions the copy advanced by.
    pub txs: i64,
    /// Bytes this refresh wrote: the copy of the old image and every write
    /// of the store on it (on Linux, the thread's own write count).
    pub bytes: u64,
}

// A backup can restart on a newer transaction, and the reader can advance
// again before reaping it. Sample the finished file on the worker. Missing
// telemetry must never prevent publication.
pub(super) fn image_tx(path: &Path) -> Option<i64> {
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    db.query_row(
        "SELECT source_tx FROM replica_progress WHERE id = 1",
        [],
        |row| row.get(0),
    )
    .ok()
}

struct Running {
    gate: Arc<Gate>,
    worker: thread::JoinHandle<(usize, Result<Image>)>,
    started: Instant,
    longest: Duration,
    previous: Instant,
}

impl Drop for Refresh {
    fn drop(&mut self) {
        if let Some(job) = &self.running {
            job.gate.cancel();
        }
    }
}

// A replacement inode starts a new failure streak. Metadata errors must
// never prevent a snapshot from being written or resumed.
const FAILURES: &str = "user.seeds.snapshot_failed_writes";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Status {
    snapshot_age_s: Option<u64>,
    snapshot_age_tx: Option<u64>,
    snapshot_source_tx: Option<u64>,
    snapshot_last_success_seconds: Option<u64>,
    snapshot_failed_writes: u64,
}

impl Status {
    fn fields(&self) -> [(&'static str, Option<u64>); 5] {
        [
            ("snapshot_age_s", self.snapshot_age_s),
            ("snapshot_age_tx", self.snapshot_age_tx),
            ("snapshot_source_tx", self.snapshot_source_tx),
            (
                "snapshot_last_success_seconds",
                self.snapshot_last_success_seconds,
            ),
            ("snapshot_failed_writes", Some(self.snapshot_failed_writes)),
        ]
    }

    pub(super) fn log(&self) -> String {
        self.fields()
            .map(|(key, v)| {
                format!(
                    "{key}={}",
                    v.map_or_else(|| "UNKNOWN".into(), |n| n.to_string())
                )
            })
            .join(" ")
    }

    pub(super) fn metrics(&self) -> String {
        self.fields()
            .into_iter()
            .map(|(key, v)| {
                let value = v.map_or_else(|| "NaN".into(), |n| n.to_string());
                format!("# TYPE seeds_push_read_{key} gauge\nseeds_push_read_{key} {value}\n")
            })
            .collect()
    }
}

pub(super) struct Refresh {
    at: u64,
    delay: u64,
    next_retry: u64,
    attempts: u64,
    restart_limits: u64,
    path: Option<PathBuf>,
    image: Image,
    failures: u64,
    dirty: bool,
    initial: bool,
    ended: bool,
    running: Option<Running>,
    follower: Option<Follower>,
    #[cfg(test)]
    pub(super) step_hook: Option<Box<dyn Fn(usize) + Send>>,
}

impl Refresh {
    pub(super) fn new(origin: Origin) -> Self {
        Self {
            initial: matches!(origin, Origin::Bootstrap),
            at: 0,
            delay: REFRESH_EVERY_MS,
            next_retry: FIRST_RETRY_MS,
            attempts: 0,
            restart_limits: 0,
            path: None,
            image: Image::default(),
            failures: 0,
            dirty: false,
            ended: false,
            running: None,
            follower: None,
            #[cfg(test)]
            step_hook: None,
        }
    }
    pub(super) fn startup(origin: Origin, path: Option<&Path>, board: &StreamBoard) -> Self {
        let mut refresh = Self::new(origin);
        if let Some(path) = path {
            sweep(path);
            refresh.path = Some(path.to_owned());
        }
        if let Some((file, _)) = path
            .filter(|_| !refresh.initial)
            .and_then(|p| private_open(p, MAX_BOOTSTRAP).ok())
        {
            // The board has just resumed this image, before any stream frames.
            refresh.image = Image::sample(&file, board.applied_source_tx());
            refresh.failures = file
                .get_xattr(FAILURES)
                .ok()
                .flatten()
                .and_then(|bytes| bytes.try_into().ok())
                .map(u64::from_le_bytes)
                .unwrap_or_default();
        }
        refresh
    }

    /// [`Self::startup`] for a reader that followed the stream before it owned
    /// the image: the old reader may have replaced the image since the load.
    pub(super) fn taken_over(origin: Origin, path: Option<&Path>, board: &StreamBoard) -> Self {
        let mut refresh = Self::startup(origin, path, board);
        if refresh.image.tx.is_some() {
            refresh.image.tx = path.and_then(image_tx);
        }
        refresh.dirty = refresh.image.tx < board.applied_source_tx();
        refresh
    }

    /// Refresh the image FILE after the first one: copy the last image to a
    /// private file, follow the stream into it, check it and rename it over
    /// the old one. Without a follower every write copies the live replica.
    pub(super) fn follow_with(&mut self, follower: Follower) {
        self.follower = Some(follower);
    }

    pub(super) fn status(&self, now: SystemTime, head: Option<i64>) -> Status {
        // A removed or externally replaced image no longer backs our sample.
        let current = self.path.as_ref().is_none_or(|path| {
            fs::symlink_metadata(path).is_ok_and(|meta| self.image.matches(&meta))
        });
        let modified = self.image.modified.filter(|_| current);
        let tx = self
            .image
            .tx
            .filter(|_| current)
            .and_then(|t| u64::try_from(t).ok());
        Status {
            snapshot_age_s: modified
                .and_then(|t| now.duration_since(t).ok())
                .map(|d| d.as_secs()),
            snapshot_age_tx: head.and_then(|h| u64::try_from(h).ok()?.checked_sub(tx?)),
            snapshot_source_tx: tx,
            snapshot_last_success_seconds: modified
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_secs()),
            snapshot_failed_writes: self.failures,
        }
    }

    pub(super) fn stats(&self, status: &Status) -> String {
        format!(
            "{} snapshot_attempts={} snapshot_restart_limits={}",
            status.log(),
            self.attempts,
            self.restart_limits
        )
    }

    fn finished(&mut self, now: u64, result: Result<Image>) -> String {
        self.at = now;
        self.delay = REFRESH_EVERY_MS;
        match result {
            Ok(image) => {
                self.next_retry = FIRST_RETRY_MS;
                if !self.ended {
                    self.image = image;
                    self.failures = 0;
                }
                "written".into()
            }
            Err(e) => {
                self.failures = self.failures.saturating_add(1);
                self.dirty = true;
                if e.message == SNAPSHOT_RESTART_LIMIT {
                    self.restart_limits += 1;
                    self.delay = self.next_retry;
                    self.next_retry = (self.delay * 2).min(MAX_RETRY_MS);
                }
                format!("not written: {}", refusal_reason(&e.message))
            }
        }
    }

    /// An image write is running, or finished and not yet reaped.
    pub(super) fn writing(&self) -> bool {
        self.running.is_some()
    }

    pub(super) fn applied(&mut self) {
        self.dirty = true;
    }

    /// Make the next pass start a write (tests).
    #[cfg(test)]
    pub(super) fn force_due(&mut self) {
        self.dirty = true;
        self.delay = 0;
    }
    pub(super) fn due(&self, now: u64) -> bool {
        !self.ended
            && self.running.is_none()
            && (self.initial || (self.dirty && now.saturating_sub(self.at) >= self.delay))
    }
    pub(super) fn end_lineage(&mut self, path: &Path) {
        self.ended = true;
        self.image = Image::default();
        if let Some(job) = &self.running {
            job.gate.cancel();
        }
        discard(path);
    }

    fn start(
        &mut self,
        board: &StreamBoard,
        path: &Path,
        started: Instant,
        first: bool,
    ) -> Result<()> {
        if let Some(follower) = self
            .follower
            .clone()
            .filter(|_| !first && path_exists(path))
        {
            let target = board
                .applied_source_tx()
                .ok_or_else(|| unknown("replica has no committed cursor"))?;
            let path = path.to_owned();
            let gate = Arc::new(Gate::default());
            let cancel = gate.clone();
            let worker = io(thread::Builder::new()
                .name("snapshot-refresh".into())
                .spawn(move || {
                    lower_priority();
                    (0, refresh_file(&follower, &path, target, &cancel))
                }))?;
            self.running = Some(Running {
                gate,
                worker,
                started,
                previous: started,
                longest: Duration::ZERO,
            });
            return Ok(());
        }
        let source = board.image_source()?;
        let path = path.to_owned();
        let gate = Arc::new(Gate::default());
        let cancel = gate.clone();
        #[cfg(test)]
        let hook = self.step_hook.take();
        let worker = io(thread::Builder::new()
            .name("snapshot".into())
            .spawn(move || {
                let mut steps = 0;
                let result = (|| {
                    let (temp, file) = create_temp(&path, None)?;
                    let mut temp = Temporary {
                        path: temp,
                        published: false,
                    };
                    source.write_steps(&temp.path, || {
                        #[cfg(test)]
                        if let Some(hook) = &hook {
                            hook(steps);
                        }
                        drop(cancel.check()?);
                        steps += 1;
                        if steps % RELEASE_STEPS == 0 {
                            release_pages(&file);
                        }
                        Ok(())
                    })?;
                    drop(cancel.check()?);
                    io(file.sync_all())?;
                    let image = Image::sample(&file, image_tx(&temp.path));
                    drop(file);
                    let _publish = cancel.check()?;
                    io(fs::rename(&temp.path, &path))?;
                    temp.published = true;
                    Ok(image)
                })();
                (steps, result)
            }))?;
        self.running = Some(Running {
            gate,
            worker,
            started,
            previous: started,
            longest: Duration::ZERO,
        });
        Ok(())
    }
}

/// Opens a replication stream for a board from its committed cursor.
pub(super) type OpenStream =
    Arc<dyn Fn(&StreamBoard) -> Result<mpsc::Receiver<Incoming>> + Send + Sync>;

/// What a refresh needs besides the old image: the pin that every image is
/// checked under, and a stream session of its own.
#[derive(Clone)]
pub(super) struct Follower {
    config: Config,
    open: OpenStream,
    /// How long the refresh may take to catch up before it gives up.
    limit: Duration,
}

/// A refresh stops following the stream after this time. What it applied by
/// then is published, so an old image catches up over several refreshes. If it
/// applied nothing, it fails and the old image stays.
pub(super) const FOLLOW_LIMIT: Duration = Duration::from_secs(5 * 60);

impl Follower {
    pub(super) fn new(config: Config, open: OpenStream, limit: Duration) -> Self {
        Self {
            config,
            open,
            limit,
        }
    }
}

/// Remove what an earlier refresh or copy left next to the image when its
/// process ended in the middle: its temporary file and that file's store
/// siblings. Only names this module creates for that image are touched.
pub(super) fn sweep(path: &Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let prefix = format!(".{name}.");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        let Some(rest) = file.strip_prefix(&prefix) else {
            continue;
        };
        let temp = SIBLINGS
            .iter()
            .fold(rest, |r, s| r.strip_suffix(s).unwrap_or(r));
        let ours = temp.strip_suffix(".tmp").is_some_and(|stem| {
            stem.split('.').count() == 3
                && stem
                    .split('.')
                    .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
        let mine = entry
            .metadata()
            .is_ok_and(|m| m.file_type().is_file() && m.uid() == uid());
        if ours && mine {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Run the refresh thread at the lowest CPU and disk priority (Linux: both
/// are per thread). Best effort: a refusal leaves the default.
fn lower_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: plain syscalls on this thread's own id; no memory is passed.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, 19);
        // IOPRIO_WHO_PROCESS (a thread id), IOPRIO_CLASS_IDLE.
        libc::syscall(libc::SYS_ioprio_set, 1, tid, 3 << 13);
    }
}

/// Bytes this thread has written so far (Linux), else `None`.
fn written_by_thread() -> Option<u64> {
    let io = fs::read_to_string("/proc/thread-self/io").ok()?;
    io.lines()
        .find_map(|l| l.strip_prefix("wchar: "))
        .and_then(|n| n.trim().parse().ok())
}

/// Refresh the image at `path` until it holds at least `target`: a private
/// copy of the last image, followed through its own stream session in place,
/// checked under the pin and renamed over the old image. The serving
/// replica's memory is never read. Whatever fails, the old image stays and
/// the copy and its siblings are removed.
fn refresh_file(f: &Follower, path: &Path, target: i64, cancel: &Gate) -> Result<Image> {
    let written = written_by_thread();
    let (old, _) = private_open(path, MAX_BOOTSTRAP)?;
    let (temp, mut file) = create_temp(path, None)?;
    let mut temp = Temporary {
        path: temp,
        published: false,
    };
    let copied = copy_image(&old, &mut file, cancel)?;
    drop(old);
    drop(file);
    let mut board = f.config.follow_file(&temp.path)?;
    let from = board
        .applied_source_tx()
        .ok_or_else(|| unknown("snapshot image has no committed cursor"))?;
    if from < target {
        follow(&mut board, f, target, cancel)?;
    }
    let tx = board
        .applied_source_tx()
        .ok_or_else(|| unknown("refreshed image has no committed cursor"))?;
    drop(board);
    drop(cancel.check()?);
    // The same guards as a resume, on the closed file in place.
    let checked = f.config.follow_file(&temp.path)?.applied_source_tx();
    if checked != Some(tx) {
        return Err(unknown("refreshed image does not resume at its cursor"));
    }
    close_image(&temp.path)?;
    if image_tx(&temp.path) != Some(tx) {
        return Err(unknown("refreshed image does not hold its cursor"));
    }
    let file = io(OpenOptions::new().read(true).open(&temp.path))?;
    io(file.sync_all())?;
    let image = Image::sample(&file, Some(tx));
    drop(file);
    let _publish = cancel.check()?;
    io(fs::rename(&temp.path, path))?;
    temp.published = true;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        if let Ok(dir) = fs::File::open(dir) {
            let _ = dir.sync_all();
        }
    }
    let bytes = written
        .zip(written_by_thread())
        .map_or(copied, |(before, after)| after.saturating_sub(before));
    Ok(Image {
        refreshed: Some(Refreshed {
            txs: tx - from,
            bytes,
        }),
        ..image
    })
}

/// Copy the old image in chunks, dropping both files' pages from the cache
/// as it goes: they count towards the reader's memory limit.
fn copy_image(from: &fs::File, to: &mut fs::File, cancel: &Gate) -> Result<u64> {
    const CHUNK: usize = 1 << 20;
    let mut buf = vec![0u8; CHUNK];
    let mut from = from;
    let mut copied = 0u64;
    loop {
        drop(cancel.check()?);
        let n = io(from.read(&mut buf))?;
        if n == 0 {
            break;
        }
        io(to.write_all(&buf[..n]))?;
        copied += n as u64;
        if copied % (64 * CHUNK as u64) < n as u64 {
            release_pages(to);
            release_pages(from);
        }
    }
    release_pages(to);
    Ok(copied)
}

/// Apply frames from a session of the refresh's own until the copy holds
/// `target`, or until the time limit if the copy advanced at all. A frame that ends the lineage fails the refresh: the serving
/// loop sees the same frame and discards the image.
fn follow(board: &mut StreamBoard, f: &Follower, target: i64, cancel: &Gate) -> Result<()> {
    let from = board.applied_source_tx();
    let incoming = (f.open)(board)?;
    let started = Instant::now();
    loop {
        drop(cancel.check()?);
        let elapsed = started.elapsed();
        if elapsed >= f.limit {
            if board.applied_source_tx() > from {
                return Ok(());
            }
            return Err(unknown("snapshot refresh did not catch up"));
        }
        let now = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        match incoming.recv_timeout(Duration::from_millis(200)) {
            Ok(Ok((event, data, _))) => {
                let outcome = board.apply_frame(&event, &data, now)?;
                if ends_lineage(&outcome) || board.needs_restart() {
                    return Err(unknown("snapshot refresh stream ended its lineage"));
                }
                if board.applied_source_tx().is_some_and(|tx| tx >= target) {
                    return Ok(());
                }
            }
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(unknown("snapshot refresh stream ended"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Fold the write-ahead log into the file and leave it in the rollback
/// journal format every image has, so any reader version opens it.
fn close_image(path: &Path) -> Result<()> {
    let db = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| unknown("refreshed image does not open"))?;
    let mode: String = db
        .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
        .map_err(|_| unknown("refreshed image journal not closed"))?;
    drop(db);
    if mode != "delete" {
        return Err(unknown("refreshed image journal not closed"));
    }
    for sibling in SIBLINGS {
        let mut name = path.to_path_buf().into_os_string();
        name.push(sibling);
        match fs::remove_file(name) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return io(Err(e)),
        }
    }
    Ok(())
}

/// Called once per pass. Only reap finished workers. Keep frames arriving
/// during a write dirty for the next interval, including after failure.
pub(super) fn refresh_if_due(
    board: &StreamBoard,
    path: &Path,
    refresh: &mut Refresh,
    now: u64,
) -> Option<bool> {
    let pass = Instant::now();
    if let Some(job) = &mut refresh.running {
        job.longest = job.longest.max(pass.duration_since(job.previous));
        job.previous = pass;
    }
    let (started, steps, longest, result) = if refresh
        .running
        .as_ref()
        .is_some_and(|job| job.worker.is_finished())
    {
        let job = refresh.running.take().unwrap();
        let (steps, result) = job
            .worker
            .join()
            .unwrap_or_else(|_| (0, Err(unknown("snapshot worker stopped"))));
        (job.started, steps, job.longest, result)
    } else if refresh.due(now) {
        refresh.attempts += 1;
        let first = std::mem::take(&mut refresh.initial);
        refresh.dirty = false;
        match refresh.start(board, path, pass, first) {
            Ok(()) => {
                refresh.running.as_mut().unwrap().longest = pass.elapsed();
                return None;
            }
            Err(e) => (pass, 0, Duration::ZERO, Err(e)),
        }
    } else {
        return None;
    };
    let success = result.is_ok();
    let refreshed = result.as_ref().ok().and_then(|image| image.refreshed);
    let status = refresh.finished(now, result);
    if !success && refresh.image.tx.is_some() {
        if let Some((file, _)) = private_open(path, MAX_BOOTSTRAP).ok().filter(|(file, _)| {
            file.metadata()
                .is_ok_and(|meta| refresh.image.matches(&meta))
        }) {
            if file
                .set_xattr(FAILURES, &refresh.failures.to_le_bytes())
                .is_err()
            {
                eprintln!("sd read-stream: snapshot failure count could not be saved");
            }
        } else {
            refresh.image = Image::default();
        }
    }
    let ms = started.elapsed().as_millis();
    let refreshed = refreshed.map_or_else(String::new, |r| {
        format!(" refresh_ms={ms} txs={} bytes={}", r.txs, r.bytes)
    });
    eprintln!(
        "sd read-stream: snapshot {status} steps={steps} ms={ms} max_pause_us={}{refreshed}",
        longest.max(pass.elapsed()).as_micros()
    );
    Some(success)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn released_pages_leave_the_cache_and_keep_their_content() {
        use std::os::fd::AsRawFd;
        const LEN: usize = 4 << 20;
        // Not the default temporary directory: a tmpfs never drops its pages.
        let mut file = tempfile::tempfile_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let cached = |file: &fs::File| {
            let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
            let mut seen = vec![0u8; LEN.div_ceil(page)];
            // SAFETY: a private read-only mapping of LEN bytes the file has,
            // unmapped here, with one result byte per page.
            unsafe {
                let map = libc::mmap(
                    std::ptr::null_mut(),
                    LEN,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    file.as_raw_fd(),
                    0,
                );
                assert_ne!(map, libc::MAP_FAILED);
                assert_eq!(libc::mincore(map, LEN, seen.as_mut_ptr().cast()), 0);
                libc::munmap(map, LEN);
            }
            seen.iter().filter(|p| **p & 1 == 1).count() * page
        };
        file.write_all(&vec![7; LEN]).unwrap();
        assert!(cached(&file) > LEN / 2);
        release_pages(&file);
        assert!(cached(&file) < LEN / 4, "{} bytes left", cached(&file));
        let mut back = vec![];
        std::io::Seek::rewind(&mut file).unwrap();
        file.read_to_end(&mut back).unwrap();
        assert!(back == vec![7; LEN]);
    }

    #[test]
    fn snapshot_retry_and_age() {
        let mut r = Refresh::new(Origin::Snapshot);
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        assert_eq!(r.stats(&r.status(time, Some(15))), "snapshot_age_s=UNKNOWN snapshot_age_tx=UNKNOWN snapshot_source_tx=UNKNOWN snapshot_last_success_seconds=UNKNOWN snapshot_failed_writes=0 snapshot_attempts=0 snapshot_restart_limits=0");
        let absent = r.status(time, Some(15));
        assert!(absent
            .metrics()
            .contains("seeds_push_read_snapshot_age_tx NaN\n"));
        assert_eq!(json!(absent)["snapshot_source_tx"], Value::Null);
        let limit = || Err(SdError::refused(SNAPSHOT_RESTART_LIMIT));
        for minutes in [1, 2, 4, 8, 15, 15] {
            r.finished(10, limit());
            assert!(!r.due(9 + minutes * 60_000));
            assert!(r.due(10 + minutes * 60_000));
        }
        r.finished(
            20,
            Ok(Image {
                identity: None,
                modified: Some(time),
                tx: Some(11),
                refreshed: None,
            }),
        );
        r.applied();
        assert!(!r.due(19 + REFRESH_EVERY_MS));
        assert!(r.due(20 + REFRESH_EVERY_MS));
        let saved = r.status(time, Some(13));
        assert_eq!(saved.snapshot_failed_writes, 0);
        assert_eq!(saved.snapshot_age_tx, Some(2));
        assert_eq!(r.status(time, Some(10)).snapshot_age_tx, None);
        r.finished(30, limit());
        assert_eq!(r.status(time, Some(14)).snapshot_failed_writes, 1);
        assert!(!r.due(60_029));
        assert!(r.due(60_030));
        r.finished(40, Err(unknown("snapshot source busy")));
        assert!(!r.due(39 + REFRESH_EVERY_MS));
        assert!(r.due(40 + REFRESH_EVERY_MS));
        assert_eq!(
            r.stats(&r.status(time + Duration::from_secs(27), Some(15))),
            "snapshot_age_s=27 snapshot_age_tx=4 snapshot_source_tx=11 snapshot_last_success_seconds=100 snapshot_failed_writes=2 snapshot_attempts=0 snapshot_restart_limits=7"
        );
    }
}
