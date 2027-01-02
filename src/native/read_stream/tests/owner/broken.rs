//! A shared replica that cannot be written: it is full, its commit fails or
//! even its rollback does, while it serves and while it is built.
//!
//! The faults are real ones, on the store's own connection: SQLite's page
//! limit, its authorizer and the process's limit for a file. An extension that
//! SQLite runs for each new connection puts them there, only for connections
//! that a thread with a [`Faults`] opens on a file.
use super::super::super::super::stream_projection::{bench, database_failed};
use super::slow::{ask, wait, Gate, LIST, READY};
use super::*;
use rusqlite::ffi;
use std::{
    cell::RefCell,
    ffi::{c_char, c_int, c_void, CStr},
    sync::atomic::{AtomicI64, AtomicPtr},
};

#[derive(Default)]
struct Faults {
    /// The end of an applied transaction fails.
    commit: AtomicBool,
    /// Its rollback fails too.
    rollback: AtomicBool,
    /// Every connection opened on a shared replica from now on has at most this many pages; 0: any.
    pages: AtomicI64,
    /// The connection that applied a transaction last.
    writer: AtomicPtr<ffi::sqlite3>,
    /// No connection that only reads can read the cursor.
    blind: AtomicBool,
    /// Every connection opened on a shared replica.
    opened: Mutex<Vec<AtomicPtr<ffi::sqlite3>>>,
}
struct Watched {
    faults: Arc<Faults>,
    db: *mut ffi::sqlite3,
}
thread_local! {
    static FAULTS: RefCell<Option<Arc<Faults>>> = const { RefCell::new(None) };
}

unsafe extern "C" fn allow(
    watched: *mut c_void,
    action: c_int,
    operation: *const c_char,
    savepoint: *const c_char,
    _: *const c_char,
    _: *const c_char,
) -> c_int {
    if action == ffi::SQLITE_READ {
        // SAFETY: as below; the first string is the table here.
        let hidden = unsafe {
            let watched = &*watched.cast::<Watched>();
            watched.faults.blind.load(Ordering::Acquire)
                && CStr::from_ptr(operation) == c"replica_progress"
                && ffi::sqlite3_db_readonly(watched.db, c"main".as_ptr()) == 1
        };
        return if hidden {
            ffi::SQLITE_DENY
        } else {
            ffi::SQLITE_OK
        };
    }
    if action != ffi::SQLITE_SAVEPOINT {
        return ffi::SQLITE_OK;
    }
    // SAFETY: SQLite passes two C strings for this action, and the pointer set
    // with the authorizer, which is never freed.
    let (watched, operation, savepoint) = unsafe {
        (
            &*watched.cast::<Watched>(),
            CStr::from_ptr(operation),
            CStr::from_ptr(savepoint),
        )
    };
    let faults = &watched.faults;
    let denied = savepoint == c"replica_apply"
        && match operation.to_bytes() {
            b"BEGIN" => {
                faults.writer.store(watched.db, Ordering::Release);
                false
            }
            b"RELEASE" => faults.commit.load(Ordering::Acquire),
            _ => faults.rollback.load(Ordering::Acquire),
        };
    if denied {
        ffi::SQLITE_DENY
    } else {
        ffi::SQLITE_OK
    }
}

unsafe extern "C" fn opened(
    db: *mut ffi::sqlite3,
    _: *mut *mut c_char,
    _: *const ffi::sqlite3_api_routines,
) -> c_int {
    let Ok(Some(faults)) = FAULTS.try_with(|f| f.borrow().clone()) else {
        return ffi::SQLITE_OK;
    };
    // SAFETY: a connection that SQLite has just opened on this thread.
    unsafe {
        let name = ffi::sqlite3_db_filename(db, c"main".as_ptr());
        if name.is_null() || CStr::from_ptr(name).is_empty() {
            return ffi::SQLITE_OK;
        }
        let shared = CStr::from_ptr(name).to_bytes().ends_with(b"/replica.db");
        let pages = faults.pages.load(Ordering::Acquire);
        if shared && pages > 0 {
            limit_pages(db, pages);
        }
        if shared {
            faults.opened.lock().unwrap().push(AtomicPtr::new(db));
        }
        let watched = Box::into_raw(Box::new(Watched { faults, db }));
        ffi::sqlite3_set_authorizer(db, Some(allow), watched.cast())
    }
}

/// Run one statement on a connection of the calling test's own board.
fn run(db: *mut ffi::sqlite3, sql: &CStr) {
    let none = std::ptr::null_mut();
    // SAFETY: only this thread uses the board and so its connections.
    let done = unsafe { ffi::sqlite3_exec(db, sql.as_ptr(), None, none, none.cast()) };
    assert_eq!(done, ffi::SQLITE_OK);
}

/// SAFETY: `db` is open and only this thread uses it.
unsafe fn limit_pages(db: *mut ffi::sqlite3, pages: i64) {
    let sql = std::ffi::CString::new(format!("PRAGMA max_page_count={pages}")).unwrap();
    let none = std::ptr::null_mut();
    // SAFETY: as above, and a valid C string.
    let done = unsafe { ffi::sqlite3_exec(db, sql.as_ptr(), None, none, none.cast()) };
    assert_eq!(done, ffi::SQLITE_OK);
}

impl Faults {
    /// Replicas this thread opens from now on have these faults.
    fn here(self: &Arc<Self>) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        // SAFETY: the function has the signature SQLite calls it with.
        ONCE.call_once(|| unsafe {
            assert_eq!(ffi::sqlite3_auto_extension(Some(opened)), ffi::SQLITE_OK);
        });
        FAULTS.set(Some(self.clone()));
    }
    /// The image connection and the witness of the replica opened last. It
    /// opens them before the log's own and two for each view.
    fn helpers(&self) -> [*mut ffi::sqlite3; 2] {
        let opened = self.opened.lock().unwrap();
        let found = [7, 6].map(|back| opened[opened.len() - back].load(Ordering::Acquire));
        // SAFETY: open connections of the calling test's own board.
        let readonly = found.map(|db| unsafe { ffi::sqlite3_db_readonly(db, c"main".as_ptr()) });
        assert_eq!(readonly, [0, 1]);
        found
    }
    /// The applier's database cannot grow past the pages it has.
    fn full(&self, full: bool) {
        let db = self.writer.load(Ordering::Acquire);
        assert!(!db.is_null());
        // SAFETY: the board, and so this connection, is of the calling test.
        unsafe { limit_pages(db, if full { 1 } else { 1 << 30 }) };
    }
}

/// A board on a shared replica with these faults, and a session to follow.
struct Shared {
    f: Fixture,
    view: BoardView,
    now: u64,
    nonce: u8,
}
impl Shared {
    fn new(faults: &Arc<Faults>) -> Self {
        faults.here();
        let mut f = Fixture::new();
        f.board = f.config.startup_board().unwrap().0;
        let view = f.board.views().pop().expect("a shared replica");
        let mut shared = Self {
            f,
            view,
            now: 10,
            nonce: 0,
        };
        shared.session();
        shared
    }
    /// Follow the source from the board's own cursor.
    fn session(&mut self) {
        self.nonce += 1;
        let request = self.f.board.stream_request().unwrap();
        let id = format!("broken-{}", self.nonce);
        let source = self.f.source.store();
        let (session, open) = Session::open(source, &request, id, self.f.identity.clone()).unwrap();
        self.f.session = session;
        self.f
            .board
            .apply_frame(open.event, &open.data, self.now)
            .unwrap();
    }
    /// One commit at the source, its frames given to the board.
    fn title(&mut self, title: &str) -> Vec<Result<quipu::applier::Outcome>> {
        self.now += 1;
        let update = UpdateReq {
            title: Some(title.into()),
            // More than the free pages of a small replica hold.
            description: Some(format!("{title} ").repeat(20_000)),
            force: true,
            ..Default::default()
        };
        let id = std::slice::from_ref(&self.f.id);
        engine::update(&mut self.f.source, &context(), id, &update).unwrap();
        let frames = self.f.session.poll(self.f.source.store(), 100, None);
        let board = &mut self.f.board;
        let frames = frames.unwrap().0;
        assert!(!frames.is_empty());
        frames
            .iter()
            .map(|frame| board.apply_frame(frame.event, &frame.data, self.now))
            .collect()
    }
    fn prove(&mut self) {
        self.now += 2;
        self.nonce += 1;
        self.f.prove(self.nonce, self.now);
    }
    /// What another connection sees: the title, and its source transaction.
    fn seen(&mut self) -> (String, i64) {
        let id = self.f.id.clone();
        let (title, progress) = self
            .view
            .read(None, |b, _| Ok(b.snapshot(None)?.seeds[&id].title.clone()))
            .unwrap();
        (title, progress.source_tx as i64)
    }
    /// The board holds `title` at `tx` and answers with its true age.
    fn right(&mut self, title: &str, tx: i64) {
        assert_eq!(self.f.board.applied_source_tx(), Some(tx));
        assert_eq!(self.seen(), (title.to_owned(), tx));
        let sent = self.now;
        self.now += 7;
        let id = self.f.id.clone();
        let (own, progress, bound) = self
            .f
            .board
            .read(self.now, MAX_FRESH_MS, |b, _| {
                Ok(b.snapshot(None)?.seeds[&id].title.clone())
            })
            .unwrap();
        assert_eq!((own.as_str(), progress.source_tx as i64), (title, tx));
        assert_eq!(bound, self.now - sent);
        assert_eq!(self.f.board.broken(), None);
    }
    /// Nothing is answered, nothing says it is fresh, and no cursor is past the
    /// last commit, `tx`.
    fn refused(&mut self, title: &str, tx: i64) {
        let why = self
            .f
            .board
            .broken()
            .expect("the replica is not whole")
            .to_owned();
        let board = &mut self.f.board;
        let e = board.read(self.now, MAX_FRESH_MS, |_, _| Ok(()));
        assert_eq!(e.unwrap_err().message, why);
        assert_eq!(board.standing(self.now).proven.unwrap_err(), why);
        assert_eq!(board.standing(self.now).source_tx, Some(tx));
        assert_eq!(board.staleness_bound(self.now), None);
        assert_eq!(board.applied_source_tx(), Some(tx));
        assert!(board.lag(self.now).contains(&format!("source tx {tx},")));
        // Neither a stream, nor a proof, nor an image comes from it.
        assert!(board.stream_request().is_err() && board.stream_body().is_err());
        assert!(board.challenge([9; 16], self.now).is_err());
        assert!(board.image_source().is_err());
        assert_eq!(self.seen(), (title.to_owned(), tx));
    }
    /// As after the end of the process: only the files are left.
    fn restart(mut self) {
        FAULTS.set(None);
        let (board, origin) = self.f.config.startup_board().unwrap();
        assert!(matches!(origin, snapshot::Origin::Bootstrap));
        self.f.board = board;
        self.view = self.f.board.views().pop().unwrap();
        self.session();
        self.prove();
        let head = source_head(&self.f);
        self.right("lost 4", head);
        for outcome in self.title("after the restart") {
            outcome.unwrap();
        }
        self.prove();
        let head = source_head(&self.f);
        self.right("after the restart", head);
    }
}

/// A write fails, several more frames follow, the fault goes away, more frames
/// follow, and the process starts again. After every step the board is right or
/// refuses, and its cursor is never past what is committed.
fn a_failed_write(faults: &Arc<Faults>, fault: impl Fn(&Faults, bool)) {
    let mut s = Shared::new(faults);
    assert!(s.title("kept").iter().all(|o| o.is_ok()));
    s.prove();
    let tx = source_head(&s.f);
    s.right("kept", tx);
    fault(faults, true);
    for n in 0..5 {
        if n == 3 {
            fault(faults, false);
        }
        // Each one is refused, also once it could be written again.
        let outcomes = s.title(&format!("lost {n}"));
        assert!(outcomes.iter().any(|o| o.is_err()), "{outcomes:?}");
        s.refused("kept", tx);
    }
    s.restart();
}

#[test]
fn a_commit_that_fails_refuses_everything_until_the_replica_is_built_again() {
    a_failed_write(&Arc::default(), |faults, on| {
        faults.commit.store(on, Ordering::Release);
    });
}

#[test]
fn a_rollback_that_fails_too_refuses_everything() {
    a_failed_write(&Arc::default(), |faults, on| {
        faults.commit.store(on, Ordering::Release);
        faults.rollback.store(on, Ordering::Release);
    });
}

#[test]
fn a_replica_with_no_room_for_a_write_refuses_everything() {
    a_failed_write(&Arc::default(), |faults, on| faults.full(on));
}

/// The applier's `Ok` is no proof: a store left inside a transaction answers it
/// for a write that nobody else sees.
#[test]
fn an_ok_that_was_not_committed_is_found() {
    let faults = Arc::new(Faults::default());
    let mut s = Shared::new(&faults);
    assert!(s.title("kept").iter().all(|o| o.is_ok()));
    let tx = source_head(&s.f);
    // What a failed commit leaves behind, with nothing that reported it.
    let db = faults.writer.load(Ordering::Acquire);
    run(db, c"BEGIN");
    let outcomes = s.title("lost");
    let e = outcomes.into_iter().find_map(|o| o.err()).unwrap();
    assert!(e.message.contains("was not committed"), "{}", e.message);
    s.refused("kept", tx);
}

/// Another connection keeps the lock that the applier needs. It waits as long as
/// SQLite does, and then a busy database is a failed write like any other.
#[test]
fn a_write_lock_that_is_never_free_refuses_everything_after_a_limited_wait() {
    let faults = Arc::new(Faults::default());
    let mut s = Shared::new(&faults);
    assert!(s.title("kept").iter().all(|o| o.is_ok()));
    let tx = source_head(&s.f);
    let [image, _] = faults.helpers();
    run(image, c"BEGIN IMMEDIATE");
    let started = Instant::now();
    let outcomes = s.title("lost");
    let waited = started.elapsed();
    let e = outcomes.into_iter().find_map(|o| o.err()).unwrap();
    assert!(e.message.contains("database is locked"), "{}", e.message);
    assert!(waited < Duration::from_secs(15), "{waited:?}");
    run(image, c"ROLLBACK");
    s.refused("kept", tx);
}

/// The commit is there, and the connection that must see it cannot look.
#[test]
fn a_witness_that_cannot_read_refuses_everything() {
    unsafe extern "C" fn deny(
        _: *mut c_void,
        _: c_int,
        _: *const c_char,
        _: *const c_char,
        _: *const c_char,
        _: *const c_char,
    ) -> c_int {
        ffi::SQLITE_DENY
    }
    let faults = Arc::new(Faults::default());
    let mut s = Shared::new(&faults);
    assert!(s.title("kept").iter().all(|o| o.is_ok()));
    let tx = source_head(&s.f);
    let [_, witness] = faults.helpers();
    // SAFETY: the connection is of this thread's board.
    unsafe { ffi::sqlite3_set_authorizer(witness, Some(deny), std::ptr::null_mut()) };
    assert!(s.title("unseen").iter().any(|o| o.is_err()));
    assert!(s.f.board.broken().is_some());
    assert_eq!(s.f.board.applied_source_tx(), Some(tx));
}

/// A render thread that cannot read the replica: its read is refused with the
/// cause, and the reader ends.
#[test]
fn a_reader_that_cannot_read_its_replica_ends() {
    let world = World::new();
    let faults = Arc::new(Faults::default());
    let own = faults.clone();
    let reader = world.start_with(&world.legacy, move || own.here());
    let c = Config::load(&world.legacy, &world.cfg).unwrap();
    world.answered(&world.legacy, "before");
    faults.blind.store(true, Ordering::Release);
    let e = ask(&c, &LIST).err().expect("an answer from nowhere");
    assert!(e.contains("replica progress is UNKNOWN"), "{e}");
    wait("the reader to end", || reader.running.is_finished());
    let e = reader.running.join().unwrap().unwrap_err();
    assert!(
        e.message.contains("a read of the replica failed"),
        "{}",
        e.message
    );
}

/// Which error of a render ends the reader: what the database could not do, and
/// never what a client asked for.
#[test]
fn only_a_failure_of_the_database_ends_the_reader_and_not_one_of_a_read() {
    let error = |code| {
        quipu::Error::from(rusqlite::Error::SqliteFailure(
            ffi::Error::new(code),
            // SAFETY: a constant C string for every code.
            Some(
                unsafe { CStr::from_ptr(ffi::sqlite3_errstr(code)) }
                    .to_str()
                    .unwrap()
                    .into(),
            ),
        ))
    };
    let mut s = Shared::new(&Arc::default());
    for (code, lost) in [
        (ffi::SQLITE_IOERR, true),
        (ffi::SQLITE_CORRUPT, true),
        (ffi::SQLITE_FULL, true),
        (ffi::SQLITE_BUSY, true),
        (ffi::SQLITE_ERROR, false),
        (ffi::SQLITE_INTERRUPT, false),
        (ffi::SQLITE_TOOBIG, false),
    ] {
        let read = s
            .view
            .read(None, |_, _| -> Result<()> { Err(error(code).into()) });
        assert_eq!(database_failed(&read.unwrap_err()), lost, "{code}");
    }
}

/// An image that another process keeps locked does not hold up a start without
/// end: the cut is used.
#[test]
fn a_locked_image_is_given_up_after_a_limited_wait() {
    let mut f = Fixture::new();
    f.board = f.config.startup_board().unwrap().0;
    let image = f._dir.path().join("image");
    fs::write(&image, b"").unwrap();
    f.board.snapshot(&image).unwrap();
    private_write(&image, &fs::read(&image).unwrap());
    let other = rusqlite::Connection::open(&image).unwrap();
    other.execute_batch("BEGIN EXCLUSIVE").unwrap();
    f.config.snapshot = Some(image);
    let started = Instant::now();
    let (_, origin) = f.config.startup_board().unwrap();
    assert!(matches!(origin, snapshot::Origin::Bootstrap));
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "{:?}",
        started.elapsed()
    );
}

/// The same for the copy of a restart image that follows the stream: what the
/// file holds is the last commit, and its cursor says so.
#[test]
fn an_image_whose_refresh_failed_keeps_its_own_cursor() {
    let faults = Arc::new(Faults::default());
    let mut s = Shared::new(&faults);
    let tx = s.f.board.applied_source_tx().unwrap();
    let image = s.f._dir.path().join("image");
    fs::write(&image, b"").unwrap();
    s.f.board.snapshot(&image).unwrap();
    s.f.board = s.f.config.follow_file(&image).unwrap();
    s.session();
    faults.commit.store(true, Ordering::Release);
    for n in 0..3 {
        faults.commit.store(n < 2, Ordering::Release);
        let outcomes = s.title(&format!("lost {n}"));
        assert!(outcomes.iter().all(|o| o.is_err()), "{outcomes:?}");
        assert_eq!(s.f.board.applied_source_tx(), Some(tx));
    }
    // Closes the file, as the end of a refresh does.
    s.f.board = s.f.config.bootstrap().unwrap();
    s.f.board = s.f.config.follow_file(&image).unwrap();
    assert_eq!(s.f.board.applied_source_tx(), Some(tx));
    s.session();
    s.prove();
    assert_eq!(s.f.board.applied_source_tx(), Some(source_head(&s.f)));
}

/// The control: a frame the applier refuses writes nothing and breaks nothing.
#[test]
fn a_refused_frame_leaves_the_replica_in_use() {
    let mut s = Shared::new(&Arc::default());
    assert!(s.title("kept").iter().all(|o| o.is_ok()));
    let tx = source_head(&s.f);
    let id = std::slice::from_ref(&s.f.id);
    let update = UpdateReq {
        title: Some("next".into()),
        ..Default::default()
    };
    engine::update(&mut s.f.source, &context(), id, &update).unwrap();
    let frames = s.f.session.poll(s.f.source.store(), 100, None).unwrap().0;
    let frame = frames.iter().find(|f| f.data.contains("next")).unwrap();
    for bad in [
        frame.data.replace("next", "forged"),
        frame.data[..frame.data.len() / 2].to_owned(),
        "{}".to_owned(),
    ] {
        s.session();
        let outcome = s.f.board.apply_frame(frame.event, &bad, s.now);
        assert!(
            !matches!(outcome, Ok(quipu::applier::Outcome::Applied { .. })),
            "{outcome:?}"
        );
        assert_eq!(s.f.board.broken(), None);
        assert_eq!(s.seen(), ("kept".to_owned(), tx));
    }
    s.session();
    s.prove();
    let head = source_head(&s.f);
    assert!(head > tx);
    s.right("next", head);
}

/// The reader itself: a commit fails while a `ready` is rendered. The reads it
/// still has are refused with the reason, it ends, and a new one is right.
#[test]
fn a_reader_whose_write_failed_refuses_its_reads_and_ends() {
    let world = World::new();
    let c = Config::load(&world.legacy, &world.cfg).unwrap();
    let faults = Arc::new(Faults::default());
    let (cfg, served, own) = (world.cfg.clone(), c.clone(), faults.clone());
    let ended = thread::spawn(move || {
        own.here();
        serve(&cfg, &served, RECHECK_MS, None, || false)
    });
    wait("the socket", || c.socket.exists());
    world.answered(&world.legacy, "before");
    let gate = Gate::on(&c, "ready");
    let slow = super::slow::sent(&c, &request_for(&c, &READY));
    wait("the ready to start", || gate.entered() == 1);
    let queued = super::slow::sent(&c, &request_for(&c, &READY));
    // Given to the lane before the write fails: this one is after it.
    ask(&c, &LIST).unwrap();

    faults.commit.store(true, Ordering::Release);
    let id = world.legacy_id.clone();
    let title = |title: &'static str| {
        let id = id.clone();
        world.host(move |h| h.title(false, &id, title));
    };
    title("lost");
    title("lost too");
    // The reader ends only after its render threads, and nothing is fresh now.
    let started = Instant::now();
    while let Ok(mut stream) = UnixStream::connect(&c.socket) {
        let asked = send(&mut stream, &request_for(&c, &LIST), MAX_REQUEST);
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        match asked
            .and_then(|()| receive::<std::result::Result<Reply, String>>(&mut stream, MAX_REPLY))
        {
            // Before the source had sent it.
            Ok(Ok(reply)) => assert!(!reply.result.stdout.contains("lost")),
            Ok(Err(_)) | Err(_) => break,
        }
        assert!(started.elapsed() < PATIENCE);
    }
    gate.open();
    for stream in [slow, queued] {
        let e = super::slow::got(stream)
            .err()
            .expect("an answer under a lost proof");
        assert!(
            e.contains(UNPROVEN) || e.contains("[reason=replica_unavailable]"),
            "{e}"
        );
    }
    wait("the reader to end", || ended.is_finished());
    let e = ended.join().unwrap().unwrap_err();
    assert!(e.message.contains("was not committed"), "{}", e.message);

    fs::remove_file(&c.socket).unwrap();
    let reader = world.start(&world.legacy);
    let got = world.answered(&world.legacy, "lost too");
    assert_eq!(source_tx(&got), world.host(|h| h.head(false)));
    reader.stop();
}

/// Sets how large a file of this process can be; above it, a write fails.
pub(super) fn limit_files(bytes: u64) {
    // SAFETY: plain calls with a valid struct.
    unsafe {
        let mut limit = std::mem::zeroed::<libc::rlimit>();
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit), 0);
        limit.rlim_cur = bytes.min(limit.rlim_max);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
    }
}

/// Run the ignored test `name` of `module` in a process of its own.
pub(super) fn alone(module: &str, name: &str) {
    let module = module.split_once("::").unwrap().1;
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&format!("{module}::{name}"), "--exact", "--ignored"])
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&run.stdout);
    let err = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && out.contains("1 passed"),
        "{out}{err}"
    );
}

/// The same with no fault put into SQLite: the file system refuses the write.
#[test]
fn a_replica_at_its_file_limit_refuses_everything() {
    alone(module_path!(), "a_replica_at_its_file_limit_alone");
}

#[test]
#[ignore = "limits the whole process; a_replica_at_its_file_limit_refuses_everything runs it"]
fn a_replica_at_its_file_limit_alone() {
    // As the reader does.
    // SAFETY: only ignores the signal that would end this process.
    unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
    // Less than the log already has, so the first commit past it fails.
    a_failed_write(&Arc::default(), |_, on| {
        limit_files(if on { 64 << 10 } else { u64::MAX });
    });
}

fn entries(root: &Path) -> usize {
    fs::read_dir(root).unwrap().count()
}

/// What a start has: the view count, and the title and cursor it answers with.
fn started(f: &mut Fixture, root: &Path, room: u64) -> usize {
    bench(Some(root), Some(room));
    f.board = f.config.startup_board().unwrap().0;
    bench(None, None);
    assert_eq!(entries(root), 0, "something of the replica is left");
    let request = f.board.stream_request().unwrap();
    let source = f.source.store();
    let (session, open) =
        Session::open(source, &request, "room".into(), f.identity.clone()).unwrap();
    f.session = session;
    f.board.apply_frame(open.event, &open.data, 1).unwrap();
    f.prove(1, 2);
    let id = f.id.clone();
    let (title, progress, _) = f
        .board
        .read(4, MAX_FRESH_MS, |b, _| {
            Ok(b.snapshot(None)?.seeds[&id].title.clone())
        })
        .unwrap();
    assert_eq!(title, "before");
    let head = source_head(f);
    assert_eq!(progress.source_tx as i64, head);
    f.board.views().len()
}
fn source_head(f: &Fixture) -> i64 {
    f.source.store().transaction_head().unwrap()
}

/// Just enough room, and one byte less, for a start from the cut and for one
/// from an image. Too little is the old way, right, with nothing left behind.
#[test]
fn a_start_shares_its_replica_only_with_room_for_all_of_it() {
    let root = tempfile::tempdir().unwrap();
    let mut f = Fixture::new();
    let cut = fs::metadata(&f.config.bootstrap).unwrap().len();
    let need = 5 * cut + 5 * cut / 2 + (128 << 20);
    assert_eq!(started(&mut f, root.path(), need), 2);
    assert_eq!(started(&mut f, root.path(), need - 1), 0);

    let image = f._dir.path().join("image");
    fs::write(&image, b"").unwrap();
    f.board.snapshot(&image).unwrap();
    private_write(&image, &fs::read(&image).unwrap());
    let len = fs::metadata(&image).unwrap().len();
    f.config.snapshot = Some(image);
    let need = len + len / 2 + (128 << 20);
    assert_eq!(started(&mut f, root.path(), need), 2);
    assert_eq!(started(&mut f, root.path(), need - 1), 0);
}

/// The room was there and is gone while the replica is filled.
#[test]
fn a_replica_that_gets_full_while_it_is_built_leaves_nothing_and_the_old_way_serves() {
    let root = tempfile::tempdir().unwrap();
    let mut f = Fixture::new();
    assert_eq!(started(&mut f, root.path(), u64::MAX), 2);
    let one_item = f.board.log().unwrap().pages().unwrap();
    items(&mut f, 60);
    recut(&mut f);
    let faults = Arc::new(Faults::default());
    faults.here();
    // Enough to begin with and not enough for all of it.
    let pages = i64::try_from(one_item).unwrap() + 8;
    faults.pages.store(pages, Ordering::Release);
    assert_eq!(started(&mut f, root.path(), u64::MAX), 0);
    faults.pages.store(0, Ordering::Release);
    assert_eq!(started(&mut f, root.path(), u64::MAX), 2);
}

/// A cut that is refused is refused, not tried again in another place.
#[test]
fn a_refused_cut_leaves_nothing_of_a_shared_replica() {
    let root = tempfile::tempdir().unwrap();
    let f = Fixture::new();
    let cut = fs::read_to_string(&f.config.bootstrap).unwrap();
    private_write(
        &f.config.bootstrap,
        cut.replace("before", "forged").as_bytes(),
    );
    bench(Some(root.path()), Some(u64::MAX));
    let e = f.config.startup_board().err().unwrap();
    assert!(e.message.contains("bootstrap refused"), "{}", e.message);
    assert_eq!(entries(root.path()), 0);
}

fn items(f: &mut Fixture, count: usize) {
    let items: Vec<_> = (0..count)
        .map(|i| engine::BulkItem {
            req: CreateReq {
                title: format!("seed {i}"),
                description: Some("body text ".repeat(30)),
                ..Default::default()
            },
            notes: None,
            design: None,
        })
        .collect();
    engine::create_many(&mut f.source, &context(), &items, false).unwrap();
}

/// A new cut of the fixture's source, pinned.
fn recut(f: &mut Fixture) {
    let outward = quipu::share_scrub::ShareDestination::Outward;
    let dir = f._dir.path().to_path_buf();
    let packet = pinned_packet(&dir, "full-", &f.source, &f.identity, outward);
    private_write(&f.config_path, &encode(&packet).unwrap());
    f.config = Config::load(&f.config_path, &f.cfg).unwrap();
}

/// While a replica is built, its files together are never much larger than the
/// replica itself, and never larger than what the start asked room for.
#[test]
fn a_bootstrap_never_holds_the_replica_twice() {
    let root = tempfile::tempdir().unwrap();
    let mut f = Fixture::new();
    items(&mut f, 100);
    recut(&mut f);
    let (done, dir) = (Arc::new(AtomicBool::new(false)), root.path().to_path_buf());
    let stop = done.clone();
    let watch = thread::spawn(move || {
        let size = |dir: &Path| -> u64 {
            let files = fs::read_dir(dir).into_iter().flatten().flatten();
            files.filter_map(|e| Some(e.metadata().ok()?.len())).sum()
        };
        let mut most = 0;
        while !stop.load(Ordering::Acquire) {
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                most = most.max(size(&entry.path()));
            }
            thread::sleep(Duration::from_micros(200));
        }
        most
    });
    assert_eq!(started(&mut f, root.path(), u64::MAX), 2);
    done.store(true, Ordering::Release);
    let most = watch.join().unwrap();
    let pages = f.board.log().unwrap().pages().unwrap();
    let replica = pages * 4096;
    let cut = fs::metadata(&f.config.bootstrap).unwrap().len();
    eprintln!("cut {cut}, replica {replica}, most at once {most}");
    assert!(most >= replica / 2, "nothing was seen: {most} of {replica}");
    assert!(most <= replica + replica / 4, "{most} for {replica}");
}
