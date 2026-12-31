//! The reader's startup marker, so a read during its bootstrap is BUSY, not
//! UNKNOWN.
//!
//! The reader binds its socket only after it has replayed the pinned bootstrap
//! (or resumed its snapshot), which takes minutes on a production board. Until
//! then a client found no socket and was refused with the same `push read
//! UNKNOWN` as a broken binding, so callers could not tell "wait" from "page
//! an operator". The reader now writes a private marker next to its socket
//! before it starts loading and removes it once the socket is bound (or the
//! start fails). A client that finds no socket but a live marker gets a typed
//! BUSY (exit 9) with a retry hint. There is still no primary polling fallback.
//!
//! A reader that waits to take over writes the marker while the old reader
//! still serves. Clients look at it only when nobody answers.
use super::*;

/// The hint a BUSY read carries: long enough not to hammer a starting reader,
/// short enough that a caller is back within one freshness window of readiness.
pub(super) const RETRY_AFTER_MS: u64 = 5_000;
const MAX_MARKER: u64 = 256;
/// Releases that wrote the marker in place had half of one for a moment. One
/// that is still not whole after this was left by a start that died.
const WRITTEN_WITHIN: Duration = Duration::from_secs(1);
/// How many taken names a start passes over for its temporary file.
const TEMP_NAMES: usize = 64;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    pid: u32,
    started_unix_ms: u64,
}

/// The marker's path: beside the socket, in its private parent directory.
pub(super) fn marker_path(socket: &Path) -> PathBuf {
    let mut name = socket.file_name().unwrap_or_default().to_os_string();
    name.push(".starting");
    socket.with_file_name(name)
}

fn unix_ms(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A marker this process wrote. Dropped when the reader is ready or its start
/// failed, which removes it, unless another file has the path since.
pub(super) struct Starting {
    path: PathBuf,
    /// Kept open, so the inode cannot be reused while it is compared.
    file: fs::File,
}
impl Starting {
    /// The path still holds the marker this process wrote.
    pub(super) fn in_place(&self) -> bool {
        match (self.file.metadata(), fs::symlink_metadata(&self.path)) {
            (Ok(ours), Ok(named)) => (ours.dev(), ours.ino()) == (named.dev(), named.ino()),
            _ => false,
        }
    }
}
impl Drop for Starting {
    fn drop(&mut self) {
        if self.in_place() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Announce that this process is starting the reader for `socket`. Only the
/// socket's owner calls this, so a marker already there is replaced: it is
/// this process's own, or left by a start that died. The path never lacks a
/// whole marker in between.
pub(super) fn announce(socket: &Path) -> Result<Starting> {
    announce_at(socket, std::process::id(), SystemTime::now())
}
pub(super) fn announce_at(socket: &Path, pid: u32, at: SystemTime) -> Result<Starting> {
    let path = marker_path(socket);
    let mut marker = written(&path, pid, at)?;
    io(fs::rename(&marker.path, &path))?;
    marker.path = path;
    Ok(marker)
}

/// The same for a reader that does not own the socket: never over the marker
/// of a live process. One that is not whole names no process, so clients do not
/// believe it, and it is replaced. `None` when a live one is there, or on any
/// failure.
pub(super) fn announce_if_free(socket: &Path) -> Option<Starting> {
    let path = marker_path(socket);
    if let Ok(found) = fs::symlink_metadata(&path) {
        let bytes = private_file(&path, MAX_MARKER).ok()?;
        let in_use = match serde_json::from_slice::<Marker>(&bytes) {
            Ok(marker) => alive(marker.pid),
            Err(_) => found.modified().ok()?.elapsed().ok()? < WRITTEN_WITHIN,
        };
        let same = |m: fs::Metadata| (m.dev(), m.ino()) == (found.dev(), found.ino());
        if in_use || !fs::symlink_metadata(&path).is_ok_and(same) {
            return None;
        }
        fs::remove_file(&path).ok()?;
    }
    let temp = written(&path, std::process::id(), SystemTime::now()).ok()?;
    let file = temp.file.try_clone().ok()?;
    // A link never replaces a marker that appeared meanwhile.
    fs::hard_link(&temp.path, &path).ok()?;
    Some(Starting { path, file })
}

/// A whole marker in a private temporary file beside `path`, removed on drop
/// unless it was renamed. A name that is taken belongs to somebody else,
/// whatever it is, so it stays and the next one is tried.
fn written(path: &Path, pid: u32, at: SystemTime) -> Result<Starting> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let marker = encode(&Marker {
        pid,
        started_unix_ms: unix_ms(at),
    })?;
    for _ in 0..TEMP_NAMES {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}.{n}.tmp", std::process::id()));
        let temp = path.with_file_name(name);
        let file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)
        {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            other => io(other)?,
        };
        let mut temp = Starting { path: temp, file };
        io(temp.file.write_all(&marker))?;
        return Ok(temp);
    }
    Err(unknown("no free name for the start marker"))
}

fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists; nothing is sent.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

/// A client's step towards the reader's socket. Where nobody is there yet the
/// error is BUSY while a live reader announces its start, otherwise the
/// UNKNOWN it always was. A start removes its marker only once its socket is
/// there, so without a marker the step is tried once more.
pub(super) fn reach<T>(socket: &Path, step: impl Fn() -> std::io::Result<T>) -> Result<T> {
    for _ in 0..2 {
        match step() {
            Err(e) if absent(&e) => {}
            other => return io(other),
        }
        if let Some(busy) = busy(socket, SystemTime::now()) {
            return Err(busy);
        }
    }
    Err(unknown("local transport or pinned input unavailable"))
}

/// The client's error when its connection broke: BUSY when the reader ended
/// (nobody listens now) and another one has announced its start. A process that
/// is ending can close a connection some milliseconds before its socket.
pub(super) fn cut(socket: &Path, error: SdError) -> SdError {
    for _ in 0..5 {
        let Some(busy) = busy(socket, SystemTime::now()) else {
            break;
        };
        if ownership::vacant(socket).is_some() {
            return busy;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    error
}

/// BUSY while a live reader announces its start. A marker that is not private,
/// not ours, or names a process that is gone is not a start in progress.
pub(super) fn busy(socket: &Path, now: SystemTime) -> Option<SdError> {
    let marker = private_file(&marker_path(socket), MAX_MARKER)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Marker>(&bytes).ok())
        .filter(|m| alive(m.pid))?;
    let starting_ms = unix_ms(now).saturating_sub(marker.started_unix_ms);
    let error = SdError::new(
        ErrorKind::Busy,
        format!(
            "push read BUSY: the reader is starting (loading for {} s); nothing was read, \
             retry after {} s; no primary polling fallback",
            starting_ms / 1000,
            RETRY_AFTER_MS / 1000
        ),
    )
    .with_details(json!({
        "code": "reader_starting",
        "retryable": true,
        "retry_after_ms": RETRY_AFTER_MS,
        "starting_ms": starting_ms,
    }));
    Some(error)
}

/// Whether a failed socket open or connect means "nothing is listening yet"
/// (as opposed to a permission or type problem, which stays UNKNOWN).
pub(super) fn absent(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}
