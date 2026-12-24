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

/// Normal refresh interval after bootstrap or a completed write.
pub(super) const REFRESH_EVERY_MS: u64 = 15 * 60 * 1000;

const FIRST_RETRY_MS: u64 = 60_000;

/// The longest time applied frames wait for a running image copy.
///
/// The replica is an in-memory database, and SQLite's online backup of one
/// starts over from its first page at every commit to it: such a pager has no
/// file to write the committed pages through, so it cannot update the pages
/// already copied. Every source transaction is two commits here, its records
/// and the coverage that follows them. On a busy board a copy that takes
/// longer than the gap between two transactions never finishes. While a copy
/// runs, the serving loop leaves frames queued instead, for at most this long
/// and only while reads keep their full headroom, so no read waits for it.
pub(super) const HOLD_MS: u64 = 2_000;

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

    pub(super) fn resume(&self, path: &Path) -> Result<StreamBoard> {
        let pinned = private_file(&self.manifest, 1024 * 1024)?;
        if super::super::attest::sha256_hex(&pinned) != self.manifest_sha256 {
            return Err(unknown("bootstrap manifest differs from its operator pin"));
        }
        // The image is copied into memory page by page from its path, never
        // read into one buffer. The checked file must still be the one at
        // that path, unchanged, once the copy is done.
        let (file, len) = private_open(path, MAX_BOOTSTRAP)?;
        let board = StreamBoard::resume_of(
            self.source_kind(),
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
    }
}

#[derive(Default)]
struct Image {
    modified: Option<SystemTime>,
    tx: Option<i64>,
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

pub(super) struct Refresh {
    at: u64,
    delay: u64,
    next_retry: u64,
    attempts: u64,
    restart_limits: u64,
    image: Image,
    dirty: bool,
    initial: bool,
    ended: bool,
    running: Option<Running>,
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
            image: Image::default(),
            dirty: false,
            ended: false,
            running: None,
            #[cfg(test)]
            step_hook: None,
        }
    }
    pub(super) fn startup(origin: Origin, path: Option<&Path>, board: &StreamBoard) -> Self {
        let mut refresh = Self::new(origin);
        if !refresh.initial {
            refresh.image = Image {
                modified: path.and_then(|p| fs::symlink_metadata(p).ok()?.modified().ok()),
                tx: board.applied_source_tx(),
            };
        }
        refresh
    }

    pub(super) fn stats(&self, now: SystemTime, head: Option<i64>) -> String {
        let age = self
            .image
            .modified
            .and_then(|t| now.duration_since(t).ok())
            .map(|d| d.as_secs());
        let lag = head
            .zip(self.image.tx)
            .and_then(|(h, t)| u64::try_from(h.checked_sub(t)?).ok());
        let display = |v: Option<u64>| v.map_or_else(|| "UNKNOWN".into(), |n| n.to_string());
        format!(
            "snapshot_age_s={} snapshot_age_tx={} snapshot_attempts={} snapshot_restart_limits={}",
            display(age),
            display(lag),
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
                }
                "written".into()
            }
            Err(e) => {
                self.dirty = true;
                if e.message == SNAPSHOT_RESTART_LIMIT {
                    self.restart_limits += 1;
                    self.delay = self.next_retry;
                    self.next_retry = (self.delay * 2).min(REFRESH_EVERY_MS);
                }
                format!("not written: {}", refusal_reason(&e.message))
            }
        }
    }

    /// An image write is running, or finished and not yet reaped.
    pub(super) fn writing(&self) -> bool {
        self.running.is_some()
    }

    /// Whether the serving loop leaves frames queued in this pass: a copy is
    /// running, began less than [`HOLD_MS`] ago, and `fresh` says reads still
    /// have their full headroom and none is parked. Frames are never held
    /// while the projection is short of its freshness limit.
    pub(super) fn holds_frames(&self, fresh: bool) -> bool {
        fresh
            && self.running.as_ref().is_some_and(|job| {
                !job.worker.is_finished() && job.started.elapsed() < Duration::from_millis(HOLD_MS)
            })
    }

    /// Whether this pass may call [`refresh_if_due`]. A due copy starts just
    /// after a proof, when the hold has the most headroom to give it, or at
    /// once when reads have no headroom to keep (no proof, or a stale one).
    /// A running copy is always reaped.
    pub(super) fn may_start(&self, proved: bool, fresh: bool) -> bool {
        self.running.is_some() || proved || !fresh
    }
    pub(super) fn applied(&mut self) {
        self.dirty = true;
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

    fn start(&mut self, board: &StreamBoard, path: &Path, started: Instant) -> Result<()> {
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
                    let image = Image {
                        modified: file.metadata().ok().and_then(|m| m.modified().ok()),
                        tx: image_tx(&temp.path),
                    };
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
        refresh.initial = false;
        refresh.dirty = false;
        match refresh.start(board, path, pass) {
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
    let status = refresh.finished(now, result);
    eprintln!(
        "sd read-stream: snapshot {status} steps={steps} ms={} max_pause_us={}",
        started.elapsed().as_millis(),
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
        assert_eq!(r.stats(time, Some(15)), "snapshot_age_s=UNKNOWN snapshot_age_tx=UNKNOWN snapshot_attempts=0 snapshot_restart_limits=0");
        let limit = || Err(SdError::refused(SNAPSHOT_RESTART_LIMIT));
        for minutes in [1, 2, 4, 8, 15, 15] {
            r.finished(10, limit());
            assert!(!r.due(9 + minutes * 60_000));
            assert!(r.due(10 + minutes * 60_000));
        }
        r.finished(
            20,
            Ok(Image {
                modified: Some(time),
                tx: Some(11),
            }),
        );
        r.applied();
        assert!(!r.due(19 + REFRESH_EVERY_MS));
        assert!(r.due(20 + REFRESH_EVERY_MS));
        r.finished(30, limit());
        assert!(!r.due(60_029));
        assert!(r.due(60_030));
        r.finished(40, Err(unknown("snapshot source busy")));
        assert!(!r.due(39 + REFRESH_EVERY_MS));
        assert!(r.due(40 + REFRESH_EVERY_MS));
        assert_eq!(
            r.stats(time + Duration::from_secs(27), Some(15)),
            "snapshot_age_s=27 snapshot_age_tx=4 snapshot_attempts=0 snapshot_restart_limits=7"
        );
    }
}
