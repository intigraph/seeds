//! One reader per socket, and how a new reader takes over from an old one.
//!
//! The owner of a socket holds an exclusive `flock` on a private file beside
//! it, from before it loads until its process ends. The kernel frees the lock
//! at every kind of end, so there is no stale lock to clean up, and the file is
//! never removed: a removed lock file could be locked twice.
//!
//! Releases before this lock take none. A socket that answers therefore always
//! belongs to somebody, even while the lock is free.
use super::*;
use std::os::fd::AsRawFd;

/// Between two looks at a socket that a reader without a lock still serves.
const LOOK_EVERY: Duration = Duration::from_millis(200);
/// A reader that has just been killed can close its socket a moment after its
/// lock, so a start looks this many times before it refuses.
const START_LOOKS: usize = 4;

pub(super) fn lock_path(socket: &Path) -> PathBuf {
    let mut name = socket.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    socket.with_file_name(name)
}

/// The held lock; closing the file (or ending the process) frees it.
#[derive(Debug)]
pub(super) struct Lock {
    _file: fs::File,
}

impl Lock {
    /// `None`: another process holds it. The file is never written.
    pub(super) fn try_take(socket: &Path) -> Result<Option<Self>> {
        let path = lock_path(socket);
        for _ in 0..8 {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
                .map_err(|_| bad_lock(&path))?;
            let meta = io(file.metadata())?;
            if !meta.is_file() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
                return Err(bad_lock(&path));
            }
            // SAFETY: `file` is open for the whole call; no memory is passed.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let e = std::io::Error::last_os_error();
                match e.kind() {
                    std::io::ErrorKind::WouldBlock => return Ok(None),
                    std::io::ErrorKind::Interrupted => continue,
                    _ => return Err(bad_lock(&path)),
                }
            }
            // Only the file that has the name now excludes the next reader.
            if fs::symlink_metadata(&path)
                .is_ok_and(|m| (m.dev(), m.ino()) == (meta.dev(), meta.ino()))
            {
                return Ok(Some(Self { _file: file }));
            }
        }
        Err(bad_lock(&path))
    }
}

fn bad_lock(path: &Path) -> SdError {
    SdError::refused(format!(
        "sd read-stream: the owner lock {} must be a private regular file of this user \
         that can be locked; nothing was changed",
        path.display()
    ))
}

fn answers(socket: &Path) -> SdError {
    SdError::refused(format!(
        "sd read-stream: a reader without the owner lock {} still answers on the socket; \
         nothing was changed",
        lock_path(socket).display()
    ))
}

/// What is at the socket path.
#[derive(Debug, PartialEq)]
enum Found {
    Nothing,
    /// This user's socket that nobody listens on, by device and inode.
    Dead(u64, u64),
    Answers,
}

/// Whether no process has the socket at `path` open: `ConnectionRefused` when
/// it was left behind, `NotFound` when there is none, `None` when somebody has
/// it or that cannot be told.
///
/// A stream connection cannot tell: with a full queue it blocks on Linux and is
/// refused on macOS, as if nobody were there. A datagram socket never gets as
/// far as the queue. Both kernels refuse it only when no process has the
/// socket, and otherwise say that the type is wrong. The reader sees nothing.
pub(super) fn vacant(path: &Path) -> Option<std::io::ErrorKind> {
    let asked = UnixDatagram::unbound().and_then(|s| s.connect(path));
    asked
        .err()
        .filter(starting::absent)
        .map(|absent| absent.kind())
}

fn look(socket: &Path) -> Result<Found> {
    let meta = match fs::symlink_metadata(socket) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Found::Nothing),
        Err(e) => return io(Err(e)),
    };
    if !meta.file_type().is_socket() || meta.uid() != uid() {
        return Err(SdError::refused(
            "sd read-stream: the socket path holds something that is not a socket of this user; \
             nothing was changed",
        ));
    }
    Ok(match vacant(socket) {
        Some(std::io::ErrorKind::NotFound) => Found::Nothing,
        Some(_) => Found::Dead(meta.dev(), meta.ino()),
        None => Found::Answers,
    })
}

/// Bind the socket, under the lock. A dead socket of this user is replaced;
/// `None` when somebody answers there or took the path meanwhile.
pub(super) fn bind(_held: &Lock, socket: &Path) -> Result<Option<UnixListener>> {
    match look(socket)? {
        Found::Answers => return Ok(None),
        Found::Nothing => {}
        Found::Dead(dev, ino) => {
            // Still the file that refused, not one put there since.
            if fs::symlink_metadata(socket).is_ok_and(|m| (m.dev(), m.ino()) == (dev, ino)) {
                io(fs::remove_file(socket))?;
            }
        }
    }
    let listener = match UnixListener::bind(socket) {
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return Ok(None),
        other => io(other)?,
    };
    io(fs::set_permissions(
        socket,
        fs::Permissions::from_mode(0o600),
    ))?;
    io(listener.set_nonblocking(true))?;
    Ok(Some(listener))
}

/// A normal start: own the socket before anything is loaded or announced.
pub(super) fn start(socket: &Path) -> Result<Lock> {
    let Some(lock) = Lock::try_take(socket)? else {
        return Err(SdError::refused(format!(
            "sd read-stream: another reader owns this socket (its lock {} is held); \
             nothing was changed",
            lock_path(socket).display()
        )));
    };
    // A dead socket stays until the bind: it keeps the path from a reader of
    // an older release, and its clients are told BUSY by the start marker.
    for ask in 1..=START_LOOKS {
        if look(socket)? != Found::Answers {
            return Ok(lock);
        }
        if ask < START_LOOKS {
            thread::sleep(LOOK_EVERY);
        }
    }
    Err(answers(socket))
}

/// [`bind`] for a normal start, where an answering socket is an error.
pub(super) fn bind_or_refuse(held: &Lock, socket: &Path) -> Result<UnixListener> {
    bind(held, socket)?.ok_or_else(|| answers(socket))
}

/// What the serving loop does after one pass of a waiting reader.
pub(super) enum Step {
    Wait,
    /// The old reader is gone: prove freshness now, not at the next interval.
    Prove,
    Bound(Lock, UnixListener),
}

/// A reader that is loaded and follows the stream, but owns nothing yet.
pub(super) struct TakeOver {
    socket: PathBuf,
    limit: Duration,
    started: Instant,
    // Before the lock, so that an end removes the marker while it is held.
    marker: Option<starting::Starting>,
    lock: Option<Lock>,
    /// When nobody had the socket any more, on the reader's clock.
    vacant: Option<u64>,
    look_at: Instant,
    ready: bool,
    waiting_for: &'static str,
}

impl TakeOver {
    pub(super) fn begin(socket: &Path, limit: Duration) -> Self {
        let started = Instant::now();
        let mut this = Self {
            socket: socket.to_owned(),
            limit,
            started,
            marker: None,
            lock: None,
            vacant: None,
            look_at: started,
            ready: false,
            waiting_for: "its own copy to load",
        };
        this.announce();
        this
    }

    /// Clients that find no reader are told BUSY from the first moment, so the
    /// marker is there before the old reader ends. A live marker of another
    /// reader is left alone, but this one is not ready while it is there. Tried
    /// again on every pass.
    fn announce(&mut self) {
        if self.marker.as_ref().is_none_or(|m| !m.in_place()) {
            self.marker = starting::announce_if_free(&self.socket);
        }
    }

    fn expired(&self) -> SdError {
        SdError::refused(format!(
            "sd read-stream: not taken over within {} s, still waiting for {}; nothing was changed",
            self.limit.as_secs(),
            self.waiting_for
        ))
    }

    /// Load on another thread, so that the limit also ends a slow load.
    pub(super) fn load(&self, c: &Config) -> Result<(StreamBoard, snapshot::Origin)> {
        let (done, loaded) = mpsc::sync_channel(1);
        let c = c.clone();
        io(thread::Builder::new().name("load".into()).spawn(move || {
            let _ = done.send(c.startup_board());
        }))?;
        match loaded.recv_timeout(self.limit.saturating_sub(self.started.elapsed())) {
            Ok(board) => board,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(self.expired()),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(unknown("load stopped")),
        }
    }

    /// One pass. `bound` is the staleness bound at `now` when the replica is
    /// current by the rules reads are held to, `clock` the same clock now.
    ///
    /// The old reader's last answer came before `vacant`. A proof whose
    /// challenge was sent after that covers every transaction the source had
    /// then, so no answer here can be older than one the old reader gave.
    pub(super) fn step(
        &mut self,
        now: u64,
        bound: Option<u64>,
        source_tx: Option<i64>,
        clock: impl FnOnce() -> u64,
    ) -> Result<Step> {
        if self.started.elapsed() >= self.limit {
            return Err(self.expired());
        }
        self.announce();
        let Some(bound) = bound else {
            self.waiting_for = "a fresh proof from the source";
            return Ok(Step::Wait);
        };
        if !self.ready {
            // Ready means that the old reader may end now, so its clients must
            // be told BUSY from then on. Ask what they will ask. Another
            // process's marker is no answer: it says BUSY only while that
            // process lives, and that may be the old reader.
            let told = starting::busy(&self.socket, SystemTime::now()).is_some();
            if !told || !self.marker.as_ref().is_some_and(|m| m.in_place()) {
                self.waiting_for = "a start marker of its own that clients can read";
                return Ok(Step::Wait);
            }
            self.ready = true;
            eprintln!(
                "sd read-stream: ready to take over: source_tx={} after_ms={} limit_s={}",
                source_tx.map_or_else(|| "UNKNOWN".into(), |t| t.to_string()),
                self.started.elapsed().as_millis(),
                self.limit.as_secs()
            );
        }
        if self.lock.is_none() {
            self.waiting_for = "the owner's lock";
            self.lock = Lock::try_take(&self.socket)?;
            if self.lock.is_none() {
                return Ok(Step::Wait);
            }
            // The wait clients are told about starts here. The marker already
            // there stays when a new one cannot be written.
            if self.marker.is_some() {
                if let Ok(marker) = starting::announce(&self.socket) {
                    self.marker = Some(marker);
                }
            }
        }
        let Some(vacant) = self.vacant else {
            self.waiting_for = "a reader without the lock that still answers";
            if Instant::now() < self.look_at {
                return Ok(Step::Wait);
            }
            self.look_at = Instant::now() + LOOK_EVERY;
            if look(&self.socket)? == Found::Answers {
                return Ok(Step::Wait);
            }
            self.vacant = Some(clock());
            self.waiting_for = "a fresh proof from the source";
            return Ok(Step::Prove);
        };
        if now.saturating_sub(bound) <= vacant {
            return Ok(Step::Wait);
        }
        // The steps above took time. Past the limit nothing may change.
        if self.started.elapsed() >= self.limit {
            return Err(self.expired());
        }
        let Some(lock) = self.lock.take() else {
            return Ok(Step::Wait);
        };
        let Some(listener) = bind(&lock, &self.socket)? else {
            (self.lock, self.vacant) = (Some(lock), None);
            return Ok(Step::Wait);
        };
        self.marker = None;
        eprintln!(
            "sd read-stream: took over: source_tx={} vacant_ms={}",
            source_tx.map_or_else(|| "UNKNOWN".into(), |t| t.to_string()),
            clock().saturating_sub(vacant)
        );
        Ok(Step::Bound(lock, listener))
    }
}
