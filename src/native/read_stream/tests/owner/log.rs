//! The write-ahead log of a shared replica while reads never leave it alone:
//! the real serving loop, its socket and its signed stream. The size is that of
//! the log's file, looked at from outside the reader.
use super::super::super::super::stream_projection::{bench, bench_log};
use super::broken::{alone, limit_files};
use super::slow::{ask, got, sent, wait, Gate, LIST, READY};
use super::*;
use quipu::{
    store::Datum,
    types::{Op, Value},
};
use std::sync::atomic::{AtomicU64, AtomicUsize};

/// The bound of the log in these tests: smaller than the real one, so that the
/// log reaches it again and again.
const ROOM: u64 = 16 << 20;

/// A file of the replica that was made under `root`: it has no name any more, but
/// this process still has it open.
fn file(root: &Path, name: &str) -> fs::File {
    let open = fs::read_dir("/proc/self/fd").unwrap().flatten().find(|fd| {
        fs::read_link(fd.path()).is_ok_and(|to| {
            let to = to.to_string_lossy();
            Path::new(&*to).starts_with(root) && to.trim_end_matches(" (deleted)").ends_with(name)
        })
    });
    fs::File::open(open.expect("a shared replica").path()).unwrap()
}

/// Looks at the size of one reader's log all the time.
struct Watch {
    most: Arc<AtomicU64>,
    done: Arc<AtomicBool>,
    looks: thread::JoinHandle<()>,
}
impl Watch {
    fn on(root: &Path) -> Self {
        let log = file(root, "replica.db-wal");
        let (most, done) = (
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let (seen, stop) = (most.clone(), done.clone());
        let looks = thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                seen.fetch_max(log.metadata().unwrap().len(), Ordering::AcqRel);
                thread::sleep(Duration::from_millis(1));
            }
        });
        Self { most, done, looks }
    }
    fn most(&self) -> u64 {
        self.most.load(Ordering::Acquire)
    }
    fn stop(self) -> u64 {
        self.done.store(true, Ordering::Release);
        self.looks.join().unwrap();
        self.most.load(Ordering::Acquire)
    }
}

/// A reader on a shared replica of its own, and every state its source had.
struct Busy {
    world: World,
    c: Config,
    reader: Reader,
    watch: Watch,
    _root: tempfile::TempDir,
    /// The source transaction of state `n` and when it was there.
    states: Arc<Mutex<Vec<(u64, Instant)>>>,
}

impl Busy {
    fn new() -> Self {
        Self::with(ROOM, Duration::from_secs(60))
    }
    fn with(room: u64, patience: Duration) -> Self {
        let root = tempfile::tempdir_in("/dev/shm").unwrap();
        let world = World::new();
        let place = root.path().to_owned();
        let reader = world.start_with(&world.legacy, move || {
            bench(Some(&place), None);
            bench_log(room, patience);
        });
        let c = Config::load(&world.legacy, &world.cfg).unwrap();
        world.answered(&world.legacy, "before");
        let busy = Self {
            watch: Watch::on(root.path()),
            world,
            c,
            reader,
            _root: root,
            states: Arc::default(),
        };
        busy.commit(1, 16);
        wait("the first state", || {
            ask(&busy.c, &LIST).is_ok_and(|r| r.result.stdout.contains("state 0."))
        });
        busy
    }
    /// The source commits the next `count` states as fast as it can, each with
    /// `body` bytes of its own. Straight to its store: the checks of a seed's
    /// update take far longer than a commit.
    fn commit(&self, count: usize, body: usize) {
        let (id, states) = (self.world.legacy_id.clone(), self.states.clone());
        self.world.host(move |h| {
            for _ in 0..count {
                let mut states = states.lock().unwrap();
                let n = states.len();
                let store = h.legacy.store_mut();
                let graph = store.lookup(GRAPH).unwrap().unwrap();
                let entity = store.lookup(&vocab::item_iri(&id)).unwrap().unwrap();
                let title = |n: usize| match n.checked_sub(1) {
                    None => "before".to_owned(),
                    Some(n) => format!("state {n}."),
                };
                let mut datums = vec![];
                let mut add = |entity, attribute: &str, value: String, op| {
                    datums.push(Datum {
                        entity,
                        attribute: store.intern(attribute).unwrap(),
                        value: Value::Str(value),
                        valid_from: context().now,
                        valid_to: None,
                        op,
                    });
                };
                for name in [vocab::term::name(), vocab::RDFS_LABEL.into()] {
                    add(entity, &name, title(n), Op::Retract);
                    add(entity, &name, title(n + 1), Op::Assert);
                }
                // Of something else than the seed, so that no read loads it.
                let other = store.intern(&format!("urn:example:{n}")).unwrap();
                let text = format!("{n:016}").repeat(body / 16);
                add(other, "urn:example:body", text, Op::Assert);
                store
                    .transact_to_graph(&datums, &context().now, Some("source"), None, graph)
                    .unwrap();
                states.push((h.head(false) as u64, Instant::now()));
            }
        });
    }
    /// An answer is one state, under its own number, and no older than it says.
    fn right(&self, reply: &Reply, asked: Instant) {
        let (_, title) = reply.result.stdout.split_once("state ").unwrap();
        let n: usize = title.split_once('.').unwrap().0.parse().unwrap();
        let states = self.states.lock().unwrap();
        assert!(
            reply.source_tx >= states[n].0,
            "state {n} under an older number"
        );
        if let Some((next, since)) = states.get(n + 1) {
            assert!(reply.source_tx < *next, "state {n} under a newer number");
            // The reader measured its bound after `asked`, in whole ms.
            let age = asked.saturating_duration_since(*since);
            assert!(reply.bound_ms <= MAX_FRESH_MS);
            assert!(spans::millis(age) <= reply.bound_ms + 2, "{age:?} old");
        }
    }
}

/// Ends the clients of a test also when it fails.
struct Ends<'a>(&'a AtomicBool);
impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Keeps every render until the next one has begun, so that at every moment one
/// of them reads; but not for long when no other begins.
fn overlap(c: &Config) {
    let begun = Arc::new(AtomicUsize::new(0));
    hold::set(c, move |_| {
        let own = begun.fetch_add(1, Ordering::AcqRel) + 1;
        let since = Instant::now();
        while begun.load(Ordering::Acquire) == own && since.elapsed() < Duration::from_millis(200) {
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(20));
    });
}

/// Reads that overlap without a gap, each longer than a commit, and 2,500
/// commits: the log stays under its bound the whole time, every read is right or
/// refused in time, and the reader goes on.
#[test]
fn the_log_keeps_its_bound_while_reads_overlap_without_a_gap() {
    let b = Busy::new();
    overlap(&b.c);
    let newest = AtomicU64::new(0);
    let done = AtomicBool::new(false);
    let took = thread::scope(|s| {
        // Six clients for each lane: one is read, and the next ones wait.
        let clients: Vec<_> = [&READY, &LIST]
            .into_iter()
            .cycle()
            .take(12)
            .map(|args| {
                let (b, done, newest) = (&b, &done, &newest);
                s.spawn(move || {
                    let (mut took, mut refused) = (vec![], 0);
                    while !done.load(Ordering::Acquire) {
                        let asked = Instant::now();
                        let answer = ask(&b.c, args);
                        let now = Instant::now();
                        assert!(
                            now - asked <= reply_timeout(5_000),
                            "{args:?} waited {:?}",
                            now - asked
                        );
                        took.push(now - asked);
                        match answer {
                            Ok(reply) => {
                                b.right(&reply, asked);
                                newest.fetch_max(reply.source_tx, Ordering::AcqRel);
                            }
                            Err(e) => {
                                assert!(e.contains(UNPROVEN) || e.contains("proof_budget"), "{e}");
                                refused += 1;
                            }
                        }
                    }
                    (args[2], took, refused)
                })
            })
            .collect();
        let ends = Ends(&done);
        for _ in 0..250 {
            b.commit(10, 4 << 10);
            // No faster than the reader applies them, so that only the log can
            // make a read late.
            wait("the applier", || {
                let head = b.states.lock().unwrap().last().unwrap().0;
                newest.load(Ordering::Acquire) + 40 >= head
            });
        }
        drop(ends);
        clients
            .into_iter()
            .map(|c| c.join().unwrap())
            .collect::<Vec<_>>()
    });
    for (command, mut took, refused) in took {
        took.sort();
        let (reads, half) = (took.len(), took.len() / 2);
        eprintln!(
            "{command}: {reads} reads, {refused} refused, median {:?}, longest {:?}",
            took[half],
            took[reads - 1]
        );
        assert!(
            refused * 20 <= reads,
            "{command}: {refused} of {reads} refused"
        );
    }
    let (title, show) = ("state 2500.", ["sd", "--json", "show", &b.world.legacy_id]);
    wait("the last state", || {
        ask(&b.c, &show).is_ok_and(|r| r.result.stdout.contains(title))
    });
    let most = b.watch.stop();
    let mut waits = hold::waits(&b.c);
    waits.sort();
    eprintln!(
        "the log had at most {} MiB; {} reads waited for it, median {:?}, longest {:?}",
        most >> 20,
        waits.len(),
        waits.get(waits.len() / 2),
        waits.last()
    );
    assert!(!waits.is_empty(), "the log was never emptied between reads");
    assert!(most <= ROOM, "the log had {most} bytes");
    b.reader.stop();
}

/// One `ready` is held open for as long as the log needs to get full. No other
/// read waits for it. When there is no room for another transaction, the reader
/// takes none: what it has gets too old and is refused, and nothing is lost. Once
/// the `ready` ends, everything goes on.
#[test]
fn a_read_held_open_for_long_neither_fills_the_log_nor_ends_the_reader() {
    let b = Busy::new();
    let gate = Gate::on(&b.c, "ready");
    let slow = sent(&b.c, &request_for(&b.c, &READY));
    wait("the ready to start", || gate.entered() == 1);
    let behind = sent(&b.c, &request_for(&b.c, &READY));
    let (mut commits, mut answers) = (0, 0);
    loop {
        // Three times the bound, if the reader takes all of them.
        assert!(commits < 192, "every transaction was taken");
        b.commit(4, 256 << 10);
        commits += 4;
        let asked = Instant::now();
        let answer = ask(&b.c, &LIST);
        let now = Instant::now();
        assert!(now - asked <= reply_timeout(5_000), "a list waited");
        match answer {
            Ok(reply) => {
                b.right(&reply, asked);
                answers += 1;
            }
            Err(e) => {
                assert!(e.contains(UNPROVEN), "{e}");
                break;
            }
        }
    }
    assert!(answers > 0 && gate.entered() == 1);
    assert!(hold::waits(&b.c).is_empty(), "a list waited for the ready");
    let held = b.watch.most();
    gate.open();
    assert!(got(slow).is_err(), "an answer that is too old");
    drop(behind);
    b.commit(1, 16);
    let last = format!("state {}.", b.states.lock().unwrap().len() - 1);
    for args in [&LIST, &READY] {
        wait("the last state", || {
            ask(&b.c, args).is_ok_and(|r| r.result.stdout.contains(&last))
        });
    }
    let most = b.watch.stop();
    eprintln!("{commits} commits, {answers} answers, log {held}, then {most} of {ROOM}");
    assert!(held > ROOM / 2 && most <= ROOM, "{held}, then {most} bytes");
    b.reader.stop();
}

/// The log cannot be written back, because the replica's file may not grow. No
/// read runs, so nothing keeps the log busy: the reader ends at once and says why.
/// Until then every answer is right.
#[test]
fn a_log_that_cannot_be_written_back_ends_the_reader() {
    alone(module_path!(), "a_log_that_cannot_be_written_back_alone");
}

#[test]
#[ignore = "limits the whole process; a_log_that_cannot_be_written_back_ends_the_reader runs it"]
fn a_log_that_cannot_be_written_back_alone() {
    let b = Busy::with(1 << 20, Duration::from_secs(60));
    // The replica is larger than its log may get, so only the way back is closed.
    let size = |name| file(b._root.path(), name).metadata().unwrap().len();
    b.commit(8, 256 << 10);
    wait("the log to be emptied", || {
        size("replica.db") > 1 << 20 && size("replica.db-wal") == 0
    });
    limit_files(size("replica.db"));
    b.commit(12, 64 << 10);
    let started = Instant::now();
    while !b.reader.running.is_finished() {
        assert!(started.elapsed() < Duration::from_secs(20), "it goes on");
        let asked = Instant::now();
        if let Ok(reply) = b.world.list(&b.world.legacy) {
            assert!(reply.stdout.contains("state "), "{}", reply.stdout);
        }
        assert!(asked.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(20));
    }
    let e = b.reader.running.join().unwrap().unwrap_err();
    assert!(
        e.message.contains("log cannot be written back"),
        "{}",
        e.message
    );
}

/// A read that never ends. The other lane is answered meanwhile, and then the
/// reader ends: it neither waits for that read nor answers it.
#[test]
fn a_read_that_never_ends_ends_the_reader() {
    let patience = Duration::from_secs(3);
    let b = Busy::with(ROOM, patience);
    let gate = Gate::on(&b.c, "ready");
    let stuck = sent(&b.c, &request_for(&b.c, &READY));
    wait("the ready to start", || gate.entered() == 1);
    let (started, behind) = (Instant::now(), sent(&b.c, &request_for(&b.c, &READY)));
    while started.elapsed() < patience / 2 {
        let asked = Instant::now();
        b.right(&ask(&b.c, &LIST).unwrap(), asked);
    }
    wait("the reader to end", || b.reader.running.is_finished());
    let took = started.elapsed();
    let most = patience + Duration::from_millis(MAX_FRESH_MS + 2_000);
    assert!(took >= patience / 2 && took < most, "{took:?}");
    let e = b.reader.running.join().unwrap().unwrap_err();
    assert!(
        e.message.contains("did not end within 3 s"),
        "{}",
        e.message
    );
    gate.open();
    for stream in [stuck, behind] {
        assert!(got(stream).is_err(), "an answer that is too old");
    }
}
