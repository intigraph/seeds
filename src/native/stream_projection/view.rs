//! A replica that other threads can read while the applier writes it.
//!
//! The replica's database is a private file in memory (a tmpfs on Linux) in
//! WAL mode, and each [`BoardView`] has its own read-only connections to it.
//! A render holds ONE read transaction, and SQLite shows that transaction one
//! committed state however often the applier commits meanwhile. That is what
//! makes an answer a single state; it does not rest on which thread writes.
//!
//! The view proves which state it has: the local head, the source transaction
//! and the source identity come from one statement, and the render starts only
//! when its own transaction is at that same head. A source transaction and its
//! cursor commit together, so the label always belongs to the facts.
use super::{copy, image_error, AppliedProgress, QuipuBackend, Result, SdError, SourceBinding};
use quipu::Store;
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::BTreeSet,
    fs,
    os::{fd::AsRawFd, unix::fs::DirBuilderExt, unix::fs::MetadataExt},
    path::{Path, PathBuf},
};

/// Views opened with a shared replica, one for each thread that renders.
pub(in crate::native) const VIEWS: usize = 2;

/// Times a view looks for a head its own transaction also has. Each try is two
/// short reads, so only a commit between them costs another.
const PIN_TRIES: usize = 64;

/// Where a replica's database lives.
#[derive(Clone, Copy, Debug)]
pub(super) enum Place {
    /// Inside this process, for the one thread that owns the board.
    Memory,
    /// In a private in-memory file that views can read too, if it has room for
    /// this many bytes; otherwise as [`Place::Memory`].
    Shared { need: u64 },
}

/// The open connections of a shared replica. Its file has no name any more, so
/// it goes away with the last of them, however the process ends.
pub(super) struct SharedDb {
    pub store: Store,
    pub image: Connection,
    pub readers: Vec<(Store, Connection)>,
}

const NAME: &str = "sd-replica-";

/// The directory for shared replicas: one whose files are memory. Elsewhere
/// than on Linux there is none by a fixed name, so the temporary directory.
fn root() -> PathBuf {
    if cfg!(target_os = "linux") {
        PathBuf::from("/dev/shm")
    } else {
        std::env::temp_dir()
    }
}

/// Bytes free for this user on the file system that holds `dir`.
#[allow(clippy::unnecessary_cast)] // the field types differ between systems
fn room(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: a valid C string and room for one result, read only on success.
    let stat = unsafe {
        if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    (stat.f_bavail as u64).checked_mul(stat.f_frsize as u64)
}

/// A private directory that exists only while a replica opens. The lock on it
/// says that its creator still runs: what a killed one left is removed by the
/// next start.
struct Opening {
    path: PathBuf,
    _lock: fs::File,
}

fn lock(dir: &Path) -> Option<fs::File> {
    let file = fs::File::open(dir).ok()?;
    // SAFETY: flock on a descriptor that is open for the call.
    (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(file)
}

impl Opening {
    fn new(root: &Path) -> Option<Self> {
        sweep(root);
        let mut random = [0u8; 8];
        getrandom::getrandom(&mut random).ok()?;
        let name = format!(
            "{NAME}{}-{:016x}",
            std::process::id(),
            u64::from_le_bytes(random)
        );
        let path = root.join(name);
        fs::DirBuilder::new().mode(0o700).create(&path).ok()?;
        match lock(&path) {
            Some(lock) => Some(Self { path, _lock: lock }),
            None => {
                let _ = fs::remove_dir(&path);
                None
            }
        }
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Remove this user's directories whose creator ended before it removed them.
fn sweep(root: &Path) {
    // SAFETY: getter only.
    let uid = unsafe { libc::geteuid() };
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(NAME));
        let path = entry.path();
        // Another start holds no lock for an instant after it makes its
        // directory, and the directory is empty then: leave an empty one.
        if ours
            && fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && m.uid() == uid)
            && fs::read_dir(&path).is_ok_and(|mut files| files.next().is_some())
            && lock(&path).is_some()
        {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// Open a shared replica, filled from `image` when given. `None` when there is
/// no place for it: the caller then keeps the replica to itself.
pub(super) fn open(image: Option<&Path>, need: u64) -> Option<SharedDb> {
    #[cfg(test)]
    if REFUSED.get() {
        return None;
    }
    open_in(&root(), image, need)
}

#[cfg(test)]
thread_local! {
    static REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether replicas this thread opens may be shared (tests).
#[cfg(test)]
pub(in crate::native) fn shared_replicas(allowed: bool) {
    REFUSED.set(!allowed);
}

fn open_in(root: &Path, image: Option<&Path>, need: u64) -> Option<SharedDb> {
    if room(root)? < need {
        return None;
    }
    let dir = Opening::new(root)?;
    connect(&dir.path.join("replica.db"), image).ok()
}

fn connect(path: &Path, image: Option<&Path>) -> Result<SharedDb> {
    let name = path
        .to_str()
        .ok_or_else(|| SdError::refused("replica path is not UTF-8"))?;
    let write = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let read = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if let Some(image) = image {
        let source = Connection::open_with_flags(image, read).map_err(image_error)?;
        let mut file = Connection::open_with_flags(path, write | OpenFlags::SQLITE_OPEN_CREATE)
            .map_err(image_error)?;
        file.execute_batch("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;")
            .map_err(image_error)?;
        copy(&source, &mut file)?;
    }
    let store = Store::open(name)?;
    // The applier's page cache, as large as a pooled reader's.
    store.apply_memory_allocation(quipu::memory_budget::MemoryAllocation {
        total_bytes: 32 << 20,
        connections: 1,
        cache_kib: 32 << 10,
        mmap_bytes: 0,
    })?;
    // Every connection reads once here, which opens the log and its index too.
    // After that none of them needs the name again.
    let open = |flags| -> Result<Connection> {
        let db = Connection::open_with_flags(path, flags).map_err(image_error)?;
        db.query_row("SELECT COUNT(*) FROM sqlite_master", [], |_| Ok(()))
            .map_err(image_error)?;
        Ok(db)
    };
    let image = open(write)?;
    let readers = (0..VIEWS)
        .map(|_| {
            let mut reader = Store::open_read_only(name)?;
            reader.adopt_read_config_from(&store);
            reader.transaction_head()?;
            Ok((reader, open(read)?))
        })
        .collect::<Result<_>>()?;
    Ok(SharedDb {
        store,
        image,
        readers,
    })
}

/// One thread's read access to a shared replica. It cannot write, and it holds
/// no freshness: the caller brings a proof that it read BEFORE this read.
pub(in crate::native) struct BoardView {
    backend: QuipuBackend,
    /// Names the committed state; it never answers a board read.
    cut: Connection,
    binding: SourceBinding,
    graphs: BTreeSet<String>,
}

impl BoardView {
    pub(super) fn new(
        backend: QuipuBackend,
        cut: Connection,
        binding: SourceBinding,
        graphs: BTreeSet<String>,
    ) -> Self {
        Self {
            backend,
            cut,
            binding,
            graphs,
        }
    }

    pub(in crate::native) fn debug_phases(&mut self, enabled: bool) {
        self.backend
            .set_read_observer(Some(super::observer(enabled)));
    }

    /// The newest committed state: `(local head, source transaction)`.
    fn cut(&self) -> Result<(i64, i64)> {
        // One statement reads one state.
        let (store, epoch, source_tx, head) = self
            .cut
            .query_row(
                "SELECT store_id, log_epoch, source_tx, \
                 (SELECT COALESCE(MAX(id), 0) FROM transactions) \
                 FROM replica_progress WHERE id = 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get(2)?,
                        r.get(3)?,
                    ))
                },
            )
            .map_err(|_| SdError::refused("replica progress is UNKNOWN"))?;
        if store != self.binding.store_id || epoch != self.binding.log_epoch {
            return Err(SdError::refused("replica source or epoch changed"));
        }
        Ok((head, source_tx))
    }

    /// The newest local head, for a message only.
    pub(in crate::native) fn local_tx(&self) -> Option<i64> {
        self.cut().ok().map(|(head, _)| head)
    }

    /// Run `render` on one committed state, and say which one it was.
    /// `typed` is this request's side-read and is gone when it ends.
    pub(in crate::native) fn read<T>(
        &mut self,
        typed: Option<(BTreeSet<String>, u64)>,
        render: impl FnOnce(&QuipuBackend, u64) -> Result<T>,
    ) -> Result<(T, AppliedProgress)> {
        self.backend.set_typed_directive(typed);
        let result = self.pinned(render);
        self.backend.set_typed_directive(None);
        result
    }

    fn pinned<T>(
        &self,
        render: impl FnOnce(&QuipuBackend, u64) -> Result<T>,
    ) -> Result<(T, AppliedProgress)> {
        let mut render = Some(render);
        for _ in 0..PIN_TRIES {
            let (head, source_tx) = self.cut()?;
            let read = self.backend.store().query_snapshot(|held| {
                // A commit came in between: neither state is the other's.
                if held != head {
                    return None;
                }
                let render = render.take()?;
                Some((|| {
                    self.backend.sync_read_memo()?;
                    let local_tx = u64::try_from(head)
                        .map_err(|_| SdError::refused("invalid local replica cursor"))?;
                    let source_tx = u64::try_from(source_tx)
                        .map_err(|_| SdError::refused("invalid source replica cursor"))?;
                    let value = render(&self.backend, local_tx)?;
                    Ok((
                        value,
                        AppliedProgress {
                            source: self.binding.clone(),
                            source_tx,
                            local_tx,
                            graphs: self.graphs.clone(),
                            complete: true,
                            heartbeat_age_ms: None,
                        },
                    ))
                })())
            })?;
            if let Some(read) = read {
                return read;
            }
        }
        Err(SdError::refused(
            "replica commits faster than a read can start",
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn entries(root: &Path) -> usize {
        fs::read_dir(root).unwrap().count()
    }

    #[test]
    fn a_shared_replica_has_no_name_once_it_is_open_and_still_works() {
        let root = tempfile::tempdir().unwrap();
        let db = open_in(root.path(), None, 0).unwrap();
        assert_eq!(entries(root.path()), 0);
        let count = |c: &Connection| -> i64 {
            c.query_row("SELECT COUNT(*) FROM made_up", [], |r| r.get(0))
                .unwrap()
        };
        db.image
            .execute_batch("CREATE TABLE made_up(x); INSERT INTO made_up VALUES (1);")
            .unwrap();
        assert_eq!(count(&db.readers[0].1), 1);
        // A read transaction keeps its state while another connection commits.
        db.readers[0].1.execute_batch("BEGIN").unwrap();
        assert_eq!(count(&db.readers[0].1), 1);
        db.image
            .execute_batch("INSERT INTO made_up VALUES (2);")
            .unwrap();
        assert_eq!(count(&db.readers[0].1), 1);
        assert_eq!(count(&db.readers[1].1), 2);
        db.readers[0].1.execute_batch("COMMIT").unwrap();
        assert_eq!(count(&db.readers[0].1), 2);
        assert!(db.readers[0]
            .1
            .execute_batch("INSERT INTO made_up VALUES (3);")
            .is_err());
    }

    #[test]
    fn no_room_or_no_directory_means_no_shared_replica() {
        let root = tempfile::tempdir().unwrap();
        assert!(open_in(root.path(), None, u64::MAX).is_none());
        assert!(open_in(&root.path().join("absent"), None, 0).is_none());
        // A damaged image leaves nothing behind.
        let image = root.path().join("image");
        fs::write(&image, b"not a database, and long enough to be refused").unwrap();
        assert!(open_in(root.path(), Some(&image), 0).is_none());
        assert_eq!(entries(root.path()), 1);
    }

    #[test]
    fn a_start_removes_what_a_killed_one_left_and_nothing_else() {
        let root = tempfile::tempdir().unwrap();
        let make = |name: &str, file: bool| {
            let dir = root.path().join(name);
            fs::create_dir(&dir).unwrap();
            if file {
                fs::write(dir.join("replica.db"), b"left").unwrap();
            }
            dir
        };
        let left = make("sd-replica-1-0", true);
        let running = make("sd-replica-2-0", true);
        let _held = lock(&running).unwrap();
        let new = make("sd-replica-3-0", false);
        let other = make("other", true);
        sweep(root.path());
        assert!(!left.exists());
        assert!(running.exists() && new.exists() && other.exists());
    }
}
