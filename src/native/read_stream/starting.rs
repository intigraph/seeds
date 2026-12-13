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
use super::*;

/// The hint a BUSY read carries: long enough not to hammer a starting reader,
/// short enough that a caller is back within one freshness window of readiness.
pub(super) const RETRY_AFTER_MS: u64 = 5_000;
const MAX_MARKER: u64 = 256;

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

/// Removes the marker when the reader is ready or its start failed.
pub(super) struct Starting(PathBuf);
impl Drop for Starting {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Announce that this process is starting the reader for `socket`. A marker
/// left by an earlier start that died is replaced: the parent is private to
/// this UID, so only this UID's reader can have written it.
pub(super) fn announce(socket: &Path) -> Result<Starting> {
    announce_at(socket, std::process::id(), SystemTime::now())
}
pub(super) fn announce_at(socket: &Path, pid: u32, at: SystemTime) -> Result<Starting> {
    let path = marker_path(socket);
    let _ = fs::remove_file(&path);
    let mut file = io(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path))?;
    io(file.write_all(&encode(&Marker {
        pid,
        started_unix_ms: unix_ms(at),
    })?))?;
    Ok(Starting(path))
}

fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists; nothing is sent.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

/// The client's error when the socket is absent or refuses connections: BUSY
/// when a live reader has announced its start, otherwise the UNKNOWN the
/// caller would have returned. A marker that is not private, not ours, or
/// names a process that is gone is not a start in progress.
pub(super) fn not_ready(socket: &Path, now: SystemTime) -> SdError {
    let Some(marker) = private_file(&marker_path(socket), MAX_MARKER)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Marker>(&bytes).ok())
        .filter(|m| alive(m.pid))
    else {
        return unknown("local transport or pinned input unavailable");
    };
    let starting_ms = unix_ms(now).saturating_sub(marker.started_unix_ms);
    SdError::new(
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
    }))
}

/// Whether a failed socket open or connect means "nothing is listening yet"
/// (as opposed to a permission or type problem, which stays UNKNOWN).
pub(super) fn absent(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}
