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
    cell::Cell,
    collections::BTreeSet,
    fs,
    os::{fd::AsRawFd, unix::fs::DirBuilderExt, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};

/// Views opened with a shared replica, one for each thread that renders.
pub(in crate::native) const VIEWS: usize = 2;

/// Times a view looks for a head its own transaction also has. Each try is two
/// short reads, so only a commit between them costs another.
const PIN_TRIES: usize = 64;

/// The open connections of a shared replica. Its file has no name any more, so
/// it goes away with the last of them, however the process ends.
pub(super) struct SharedDb {
    pub store: Store,
    pub image: Connection,
    pub witness: Connection,
    pub readers: Vec<(Store, Connection)>,
    /// None while the replica is built: it has no log then.
    pub log: Option<Log>,
}

/// The most that the write-ahead log beside a replica that serves may take. From
/// half of it on the reader empties the log, and at three quarters it takes no
/// transaction before that is done. The last quarter is for the transaction that
/// passes that mark.
const LOG_ROOM: u64 = 128 << 20;

/// See [`Log::patience`]. Far longer than any read whose answer still counts, and
/// than a slow one on a busy host: to end the reader costs more than to wait.
const PATIENCE: Duration = Duration::from_secs(60);

/// The write-ahead log of a shared replica. It is memory too, and SQLite uses it
/// again from its start only when no read needs it, and never makes it smaller.
pub(in crate::native) struct Log {
    /// A connection of its own, so that an image copy never keeps the log long.
    db: Connection,
    /// The log itself, which has no name any more.
    file: fs::File,
    room: u64,
    /// The longest that it may stay full, and that one read may use it.
    pub patience: Duration,
}

impl Log {
    /// The log beside the replica at `path`, which `db` has open.
    pub(in crate::native) fn open(db: Connection, path: &Path) -> Result<Self> {
        // The log's index has the locks, so closing this file releases none.
        let mut name = path.as_os_str().to_owned();
        name.push("-wal");
        let file = fs::File::open(name)
            .map_err(|_| SdError::refused("the replica's write-ahead log does not open"))?;
        db.busy_timeout(Duration::ZERO).map_err(image_error)?;
        let (room, patience) = (LOG_ROOM, PATIENCE);
        #[cfg(test)]
        let (room, patience) = tests::BENCH
            .with_borrow(|b| b.log)
            .unwrap_or((room, patience));
        Ok(Self {
            db,
            file,
            room,
            patience,
        })
    }
    /// The size of its file.
    pub fn bytes(&self) -> Result<u64> {
        let meta = self.file.metadata().map_err(|e| {
            SdError::refused(format!(
                "the size of the replica's write-ahead log is UNKNOWN: {e}"
            ))
        })?;
        Ok(meta.len())
    }
    /// It should be emptied.
    pub fn large(&self) -> Result<bool> {
        Ok(self.bytes()? > self.room / 2)
    }
    /// It must be emptied before the next transaction. So must one whose size is
    /// not known.
    pub fn full(&self) -> bool {
        !self.bytes().is_ok_and(|n| n <= self.room / 4 * 3)
    }
    /// Write all of it into the replica and make its file empty. Never waits:
    /// false when something uses it. Everything else that keeps it from being
    /// empty is an error, and trying again would not help.
    pub fn empty(&self) -> Result<bool> {
        let failed = |why: String| {
            SdError::refused(format!(
                "the replica's write-ahead log cannot be written back: {why}"
            ))
        };
        let busy: i64 = self
            .db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
            .map_err(|e| failed(e.to_string()))?;
        if busy != 0 {
            return Ok(false);
        }
        match self.bytes()? {
            0 => Ok(true),
            left => Err(failed(format!("{left} bytes are left"))),
        }
    }
    /// Pages in the replica without its log.
    pub fn pages(&self) -> Option<u64> {
        let pages: i64 = self
            .db
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .ok()?;
        u64::try_from(pages).ok()
    }
}

/// The most that a replica of `db` bytes takes: itself, half of that again for
/// what the stream adds, and the bound of its log. Filling one takes no more than
/// this. A snapshot is copied with no journal, and a bootstrap is built with a
/// rollback journal ([`build`]), which for a new database stays almost empty.
pub(super) fn room_for(db: u64) -> u64 {
    db.saturating_add(db / 2).saturating_add(LOG_ROOM)
}

const NAME: &str = "sd-replica-";
const FILE: &str = "replica.db";

/// The directory for shared replicas: one whose files are memory. Elsewhere
/// than on Linux there is none by a fixed name, so the temporary directory.
fn root() -> PathBuf {
    if cfg!(target_os = "linux") {
        PathBuf::from("/dev/shm")
    } else {
        std::env::temp_dir()
    }
}

/// Bytes that a file of this process can have in `dir`: what is free for this
/// user, and never more than the process's own limit for one file.
#[allow(clippy::unnecessary_cast)] // the field types differ between systems
fn room(dir: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(room) = tests::BENCH.with_borrow(|b| b.room) {
        return Some(room);
    }
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    // SAFETY: room for one result, read only on success.
    let limit = unsafe {
        if libc::getrlimit(libc::RLIMIT_FSIZE, limit.as_mut_ptr()) != 0 {
            return None;
        }
        limit.assume_init()
    };
    Some(free(dir)?.min(limit.rlim_cur as u64))
}

#[allow(clippy::unnecessary_cast)] // the field types differ between systems
fn free(dir: &Path) -> Option<u64> {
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

/// Open a shared replica, filled from `image`. `None` when there is no place for
/// it: the caller then keeps the replica to itself.
pub(super) fn open(image: &Path, need: u64) -> Option<SharedDb> {
    let dir = place(need)?;
    connect(&dir.path.join(FILE), Some(image)).ok()
}

/// A private directory, if its file system has `need` bytes of room.
fn place(need: u64) -> Option<Opening> {
    let root = root();
    #[cfg(test)]
    let root = tests::BENCH.with_borrow(|b| b.root.clone()).unwrap_or(root);
    place_in(&root, need)
}

fn place_in(root: &Path, need: u64) -> Option<Opening> {
    (room(root)? >= need).then(|| Opening::new(root)).flatten()
}

/// A replica that is being filled from a bootstrap cut, before any other thread
/// reads it. The directory, and the file in it, go when this does.
pub(super) struct Building {
    dir: Opening,
}

/// Start to build a shared replica from a bootstrap. `None` when there is no
/// place for it.
///
/// A bootstrap is ONE transaction. In WAL mode all of it would be in the log
/// before the first page reached the database, so both would be there at once:
/// twice the replica, in memory. With a rollback journal the pages go straight
/// into the file, and the journal holds only the few that were there before.
/// SQLite has no WAL mode without locks, so `nolock` keeps the store from
/// choosing it. Nothing needs the locks: the file is private, and one thread has
/// every connection. But only the store may read while the bootstrap is open:
/// another one would take the journal for one that a crash left.
pub(super) fn build(need: u64) -> Option<(SharedDb, Building)> {
    let dir = place(need)?;
    let uri = format!("file:{}?nolock=1", escaped(&dir.path.join(FILE)));
    let store = Store::open(&uri).ok()?;
    store.apply_memory_allocation(page_cache()).ok()?;
    let open = || {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        Connection::open_with_flags(&uri, flags).ok()
    };
    let (image, witness) = (open()?, open()?);
    let mode: String = image
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .ok()?;
    let db = SharedDb {
        store,
        image,
        witness,
        readers: vec![],
        log: None,
    };
    (mode == "delete").then_some((db, Building { dir }))
}

impl Building {
    /// Open the filled replica for the threads that read it. Every connection of
    /// [`build`] must be closed before.
    pub(super) fn open(self) -> Result<SharedDb> {
        connect(&self.dir.path.join(FILE), None)
    }
}

/// A path as the path of a `file:` URI.
fn escaped(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str()
        .as_bytes()
        .iter()
        .map(|&b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'.' | b'-' | b'_' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The applier's page cache, as large as a pooled reader's.
fn page_cache() -> quipu::memory_budget::MemoryAllocation {
    quipu::memory_budget::MemoryAllocation {
        total_bytes: 32 << 20,
        connections: 1,
        cache_kib: 32 << 10,
        mmap_bytes: 0,
    }
}

/// Whether replicas this thread opens may be shared (tests).
#[cfg(test)]
pub(in crate::native) fn shared_replicas(allowed: bool) {
    bench(None, (!allowed).then_some(0));
}

/// Where this thread's shared replicas go, and how much room that place is said
/// to have; `None`: as it is (tests).
#[cfg(test)]
pub(in crate::native) fn bench(root: Option<&Path>, room: Option<u64>) {
    tests::BENCH.set(tests::Bench {
        root: root.map(Path::to_owned),
        room,
        log: None,
    });
}

/// How much room the logs of this thread's shared replicas have, and their
/// [`Log::patience`] (tests).
#[cfg(test)]
pub(in crate::native) fn bench_log(room: u64, patience: Duration) {
    tests::BENCH.with_borrow_mut(|b| b.log = Some((room, patience)));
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
    store.apply_memory_allocation(page_cache())?;
    // Every connection reads once here, which opens the log and its index too.
    // After that none of them needs the name again.
    let open = |flags| -> Result<Connection> {
        let db = Connection::open_with_flags(path, flags).map_err(image_error)?;
        db.query_row("SELECT COUNT(*) FROM sqlite_master", [], |_| Ok(()))
            .map_err(image_error)?;
        Ok(db)
    };
    let image = open(write)?;
    let witness = open(read)?;
    let log = Log::open(open(write)?, path)?;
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
        witness,
        readers,
        log: Some(log),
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
    /// The database failed a read: [`Self::lost`].
    lost: Cell<bool>,
}

/// Whether a render failed because the database did, and not because of what it
/// was asked. Busy counts: SQLite has waited its five seconds by then. Only the
/// text is left of the error here, and SQLite has one fixed text for each.
fn database_failed(e: &SdError) -> bool {
    use rusqlite::ffi;
    [
        ffi::SQLITE_BUSY,
        ffi::SQLITE_NOMEM,
        ffi::SQLITE_IOERR,
        ffi::SQLITE_CORRUPT,
        ffi::SQLITE_FULL,
        ffi::SQLITE_CANTOPEN,
        ffi::SQLITE_PROTOCOL,
        ffi::SQLITE_NOTADB,
    ]
    .into_iter()
    .any(|code| {
        // SAFETY: a constant C string for every code.
        let text = unsafe { std::ffi::CStr::from_ptr(ffi::sqlite3_errstr(code)) };
        e.message
            .ends_with(&format!("sqlite error: {}", text.to_string_lossy()))
    })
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
            lost: Cell::new(false),
        }
    }

    /// Whether this view could not read the replica. It is not used again then,
    /// because the next read would most likely find the same.
    pub(in crate::native) fn lost(&self) -> bool {
        self.lost.get()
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
            .map_err(|e| SdError::refused(format!("replica progress is UNKNOWN: {e}")))?;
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
        if result.as_ref().is_err_and(database_failed) {
            self.lost.set(true);
        }
        result
    }

    fn pinned<T>(
        &self,
        render: impl FnOnce(&QuipuBackend, u64) -> Result<T>,
    ) -> Result<(T, AppliedProgress)> {
        // The view's own statements never fail on a replica that is whole.
        let own = |e: SdError| {
            self.lost.set(true);
            e
        };
        let mut render = Some(render);
        for _ in 0..PIN_TRIES {
            let (head, source_tx) = self.cut().map_err(own)?;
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
            });
            if let Some(read) = read.map_err(|e| own(e.into()))? {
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

    pub(super) struct Bench {
        pub root: Option<PathBuf>,
        pub room: Option<u64>,
        pub log: Option<(u64, Duration)>,
    }
    thread_local! {
        pub(super) static BENCH: std::cell::RefCell<Bench> = const {
            std::cell::RefCell::new(Bench {
                root: None,
                room: None,
                log: None,
            })
        };
    }

    fn entries(root: &Path) -> usize {
        fs::read_dir(root).unwrap().count()
    }

    #[test]
    fn a_shared_replica_has_no_name_once_it_is_open_and_still_works() {
        let root = tempfile::tempdir().unwrap();
        let dir = place_in(root.path(), 0).unwrap();
        let db = connect(&dir.path.join(FILE), None).unwrap();
        drop(dir);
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
        assert!(place_in(root.path(), u64::MAX).is_none());
        assert!(place_in(&root.path().join("absent"), 0).is_none());
        // A damaged image leaves nothing behind.
        let image = root.path().join("image");
        fs::write(&image, b"not a database, and long enough to be refused").unwrap();
        bench(Some(root.path()), None);
        assert!(open(&image, 0).is_none());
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
