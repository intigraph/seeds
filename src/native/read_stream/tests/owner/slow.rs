//! A slow read beside the applier and the short reads: the real serving loop,
//! its socket and its signed stream. A test holds a render after it has its
//! committed state and before its first read, for as long as it likes.
use super::super::super::lanes;
use super::*;
use std::sync::atomic::AtomicUsize;

/// Holds every render of one command until it is opened.
#[derive(Clone)]
pub(super) struct Gate {
    entered: Arc<AtomicUsize>,
    open: Arc<AtomicBool>,
}
impl Gate {
    pub(super) fn on(c: &Config, command: &'static str) -> Self {
        let gate = Self {
            entered: Arc::default(),
            open: Arc::default(),
        };
        let held = gate.clone();
        hold::set(c, move |now| {
            if now == command {
                held.entered.fetch_add(1, Ordering::AcqRel);
                wait("the gate to open", || held.open.load(Ordering::Acquire));
            }
        });
        gate
    }
    pub(super) fn entered(&self) -> usize {
        self.entered.load(Ordering::Acquire)
    }
    pub(super) fn open(&self) {
        self.open.store(true, Ordering::Release);
    }
}

pub(super) fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < PATIENCE, "waited for {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

pub(super) type Answer = std::result::Result<Reply, String>;

pub(super) fn sent(c: &Config, request: &Request) -> UnixStream {
    let mut stream = UnixStream::connect(&c.socket).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    send(&mut stream, request, MAX_REQUEST).unwrap();
    stream
}
pub(super) fn got(mut stream: UnixStream) -> Answer {
    receive(&mut stream, MAX_REPLY).unwrap()
}
pub(super) fn ask(c: &Config, args: &[&str]) -> Answer {
    got(sent(c, &request_for(c, args)))
}

pub(super) const READY: [&str; 3] = ["sd", "--json", "ready"];
pub(super) const LIST: [&str; 3] = ["sd", "--json", "list"];

struct Board {
    world: World,
    c: Config,
    reader: Reader,
}
impl Board {
    fn new() -> Self {
        let world = World::new();
        let reader = world.start(&world.legacy);
        let c = Config::load(&world.legacy, &world.cfg).unwrap();
        world.answered(&world.legacy, "before");
        Self { world, c, reader }
    }
    fn title(&self, title: &str) {
        let (id, title) = (self.world.legacy_id.clone(), title.to_owned());
        self.world.host(move |h| h.title(false, &id, &title));
    }
}

/// While one `ready` is rendered, `show` and `list` are answered at once, the
/// applier goes on, and the `ready` still shows the one state it started on.
/// With one thread for all of it, the first `show` here waits for the gate.
#[test]
fn a_slow_ready_holds_up_neither_short_reads_nor_the_applier() {
    let b = Board::new();
    let gate = Gate::on(&b.c, "ready");
    let asked = Instant::now();
    let slow = sent(&b.c, &request_for(&b.c, &READY));
    wait("the ready to start", || gate.entered() == 1);

    let show = ["sd", "--json", "show", &b.world.legacy_id];
    let mut newest = 0;
    for n in 0..10 {
        // A commit during the long read, and both short reads see it.
        let title = format!("written during the read {n}");
        b.title(&title);
        for args in [&show[..], &LIST[..]] {
            wait("the applier", || {
                let read = Instant::now();
                let reply = ask(&b.c, args).expect("refused because of a slow ready");
                assert!(read.elapsed() < Duration::from_secs(1), "{args:?} waited");
                assert!(reply.bound_ms <= MAX_FRESH_MS);
                assert!(reply.source_tx >= newest);
                newest = reply.source_tx;
                reply.result.stdout.contains(&title)
            });
        }
    }
    assert!(!gate.open.load(Ordering::Acquire) && gate.entered() == 1);
    let held = spans::millis(asked.elapsed());
    gate.open();
    match got(slow) {
        // One state, the one from before every commit, under its own number.
        Ok(reply) => {
            assert!(reply.result.stdout.contains("before"));
            assert!(!reply.result.stdout.contains("written during"));
            assert!(reply.source_tx < newest, "{} {newest}", reply.source_tx);
            // Its client charges it all the time it was held.
            let age = end_to_end_ms(reply.bound_ms, reply.held_ms, held);
            assert!(age + 50 >= held, "{age} ms after {held} ms");
        }
        // A busy host held it past the limit: then only a refusal is right.
        Err(e) => assert!(held > 2_000 && e.contains("proof budget"), "{e}"),
    }
    let after = ask(&b.c, &READY).unwrap();
    assert!(after.result.stdout.contains("written during the read 9"));
    b.reader.stop();
}

/// A `ready` that takes longer than the freshness limit is refused, never
/// answered late, and no other read is refused because of it.
#[test]
fn a_ready_past_the_limit_is_refused_and_alone_in_that() {
    let b = Board::new();
    let gate = Gate::on(&b.c, "ready");
    let slow = sent(&b.c, &request_for(&b.c, &READY));
    wait("the ready to start", || gate.entered() == 1);
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(MAX_FRESH_MS + 300) {
        let reply = ask(&b.c, &LIST).expect("refused because of a slow ready");
        assert!(reply.bound_ms <= MAX_FRESH_MS);
        thread::sleep(Duration::from_millis(50));
    }
    gate.open();
    let e = got(slow).err().expect("an answer past the freshness limit");
    assert!(e.contains("[reason=proof_budget]"), "{e}");
    b.reader.stop();
}

/// The control: without room for a shared replica the one thread serves as it
/// did, and there the same held `ready` does hold up a `show`.
#[test]
fn without_a_shared_replica_one_thread_serves_and_a_slow_ready_blocks() {
    let world = World::new();
    let reader = world.start_with(&world.legacy, || shared_replicas(false));
    let c = Config::load(&world.legacy, &world.cfg).unwrap();
    world.answered(&world.legacy, "before");
    let gate = Gate::on(&c, "ready");
    let slow = sent(&c, &request_for(&c, &READY));
    wait("the ready to start", || gate.entered() == 1);
    let mut short = sent(&c, &request_for(&c, &LIST));
    short
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    assert!(receive::<Answer>(&mut short, MAX_REPLY).is_err());
    gate.open();
    assert!(got(slow).unwrap().result.stdout.contains("before"));
    let id = world.legacy_id.clone();
    world.host(move |h| h.title(false, &id, "after"));
    world.answered(&world.legacy, "after");
    reader.stop();
}

/// The source moves while a read is rendered: its proof no longer counts.
#[test]
fn a_read_is_refused_when_the_source_moves_while_it_is_rendered() {
    for command in ["ready", "list"] {
        let b = Board::new();
        let gate = Gate::on(&b.c, command);
        let args = ["sd", "--json", command];
        let slow = sent(&b.c, &request_for(&b.c, &args));
        wait("the read to start", || gate.entered() == 1);
        b.world.host(|h| h.split(Ending::SignedEpochEnd));
        let show = ["sd", "--json", "show", &b.world.legacy_id];
        // The other lane learns of it at once.
        let other = if command == "ready" {
            &show[..]
        } else {
            &READY
        };
        wait("the move", || {
            ask(&b.c, other).is_err_and(|e| e.contains(CODE))
        });
        gate.open();
        let e = got(slow).err().expect("an answer from a moved source");
        assert!(e.contains(UNPROVEN) && e.contains("withdrawn"), "{e}");
        b.reader.stop();
    }
}

/// One client's typed links stay in its own answer, also when other reads wait
/// behind it and beside it.
#[test]
fn typed_links_never_reach_another_clients_answer() {
    let b = Board::new();
    let gate = Gate::on(&b.c, "ready");
    let mut typed = request_for(&b.c, &READY);
    typed.typed_directive = Some(typed_side::Typed {
        targets: vec![b.world.legacy_id.clone()],
        age_s: 12,
    });
    let plain = request_for(&b.c, &READY);
    let first = sent(&b.c, &typed);
    wait("the ready to start", || gate.entered() == 1);
    let second = sent(&b.c, &plain);
    let third = sent(&b.c, &typed);
    let fourth = sent(&b.c, &plain);
    let list = ask(&b.c, &LIST).unwrap();
    assert!(!list.result.stderr.contains("side-read"));
    gate.open();
    for (stream, own) in [
        (first, true),
        (second, false),
        (third, true),
        (fourth, false),
    ] {
        let result = got(stream).unwrap().result;
        assert_eq!(result.stderr.contains("cached side-read 12 s old"), own);
        assert_eq!(result.stderr.contains("PARTIAL"), !own);
        assert_eq!(result.stdout.contains("directive_ordering"), !own);
    }
    b.reader.stop();
}

/// Reads past the lane's bound are refused at once, and a read whose client
/// has stopped waiting is not rendered. The other lane answers throughout.
#[test]
fn a_full_lane_refuses_and_renders_nothing_for_clients_that_left() {
    let b = Board::new();
    let gate = Gate::on(&b.c, "ready");
    let mut request = request_for(&b.c, &READY);
    request.park_ms = Some(0);
    let slow = sent(&b.c, &request);
    wait("the ready to start", || gate.entered() == 1);
    let queued = Instant::now();
    let mut waiting: Vec<UnixStream> = (0..65).map(|_| sent(&b.c, &request)).collect();
    let e = got(waiting.pop().unwrap()).err().unwrap();
    assert!(e.contains("64 reads wait in front of this one"), "{e}");
    while queued.elapsed() <= reply_timeout(0) + Duration::from_millis(200) {
        ask(&b.c, &LIST).unwrap();
        thread::sleep(Duration::from_millis(50));
    }
    gate.open();
    let _ = got(slow);
    for stream in waiting {
        let e = got(stream).err().unwrap();
        assert!(e.contains("past its client's own limit"), "{e}");
    }
    assert_eq!(gate.entered(), 1);
    assert!(ask(&b.c, &READY).is_ok());
    b.reader.stop();
}

/// A reader that ends finishes the read it has and no other: those behind it are
/// refused at once and not rendered.
#[test]
fn an_ending_reader_renders_none_of_the_reads_that_wait() {
    let b = Board::new();
    let gate = Gate::on(&b.c, "ready");
    let slow = sent(&b.c, &request_for(&b.c, &READY));
    wait("the ready to start", || gate.entered() == 1);
    let waiting: Vec<_> = (0..5)
        .map(|_| sent(&b.c, &request_for(&b.c, &READY)))
        .collect();
    // Accepted after them, so they all wait in their lane now.
    ask(&b.c, &LIST).unwrap();
    b.reader.stop.store(true, Ordering::Release);
    thread::sleep(Duration::from_millis(300));
    assert!(!b.reader.running.is_finished(), "it left the read it has");
    gate.open();
    let _ = got(slow);
    for stream in waiting {
        let e = got(stream)
            .err()
            .expect("an answer from a reader that ended");
        assert!(e.contains("[reason=replica_unavailable]"), "{e}");
    }
    assert_eq!(gate.entered(), 1);
    b.reader.stop();
}

/// A render thread that dies ends the reader, as a panic in the loop does: a
/// supervisor then starts it again. It never leaves reads waiting for nothing.
#[test]
fn a_dead_render_thread_ends_the_reader() {
    let world = World::new();
    let c = Config::load(&world.legacy, &world.cfg).unwrap();
    hold::set(&c, |command| assert_ne!(command, "blocked", "made to fail"));
    let (cfg, served) = (world.cfg.clone(), c.clone());
    let ended = thread::spawn(move || serve(&cfg, &served, RECHECK_MS, None, || false));
    wait("the socket", || c.socket.exists());
    world.answered(&world.legacy, "before");
    let _broken = sent(&c, &request_for(&c, &["sd", "--json", "blocked"]));
    let e = ended.join().unwrap().unwrap_err();
    assert!(e.message.contains("render thread stopped"), "{}", e.message);
}

/// A fixture whose board is shared, with a live session.
fn shared() -> (Fixture, Vec<BoardView>) {
    let mut f = Fixture::new();
    f.board = f.config.startup_board().unwrap().0;
    let views = f.board.views();
    assert_eq!(views.len(), 2, "no room for a shared replica here");
    let request = f.board.stream_request().unwrap();
    let source = f.source.store();
    let (session, open) =
        Session::open(source, &request, "shared".into(), f.identity.clone()).unwrap();
    f.session = session;
    f.board.apply_frame(open.event, &open.data, 1).unwrap();
    (f, views)
}

/// Commits as fast as the applier makes them, while two threads read: every
/// answer is one state, and its number is that state's.
#[test]
fn every_answer_is_one_state_under_its_own_number_while_commits_run() {
    let (mut f, views) = shared();
    let done = Arc::new(AtomicBool::new(false));
    let readers: Vec<_> = views
        .into_iter()
        .map(|mut view| {
            let (done, id) = (done.clone(), f.id.clone());
            thread::spawn(move || {
                let mut seen = Vec::new();
                while !done.load(Ordering::Acquire) {
                    let ((first, second), progress) = view
                        .read(None, |b, tx| {
                            assert_eq!(b.store().transaction_head()?, tx as i64);
                            let title = |s: crate::model::Snapshot| s.seeds[&id].title.clone();
                            let first = title(b.snapshot_items(std::slice::from_ref(&id))?);
                            thread::sleep(Duration::from_millis(3));
                            // Past the memo: read from the store again.
                            let second = title(b.snapshot(Some(tx))?);
                            assert_eq!(b.store().transaction_head()?, tx as i64);
                            Ok((first, second))
                        })
                        .unwrap();
                    assert_eq!(first, second);
                    seen.push((progress.source_tx as i64, first));
                }
                seen
            })
        })
        .collect();
    let mut states = vec![(f.board.applied_source_tx().unwrap(), "before".to_owned())];
    for n in 0..60u64 {
        let title = format!("state {n}");
        let update = UpdateReq {
            title: Some(title.clone()),
            ..Default::default()
        };
        engine::update(
            &mut f.source,
            &context(),
            std::slice::from_ref(&f.id),
            &update,
        )
        .unwrap();
        for frame in f.session.poll(f.source.store(), 100, None).unwrap().0 {
            f.board.apply_frame(frame.event, &frame.data, n).unwrap();
        }
        states.push((f.board.applied_source_tx().unwrap(), title));
        thread::sleep(Duration::from_millis(2));
    }
    done.store(true, Ordering::Release);
    for reader in readers {
        let seen = reader.join().unwrap();
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "went back");
        assert!(seen.len() > 1);
        for state in seen {
            assert!(states.contains(&state), "{state:?} was never a state");
        }
    }
}

/// A view renders what the applier's own board renders, byte for byte.
#[test]
fn a_view_answers_exactly_as_the_appliers_board() {
    let (mut f, mut views) = shared();
    f.prove(1, 3);
    let commands: [&[&str]; 6] = [
        &READY,
        &LIST,
        &["sd", "--json", "blocked"],
        &["sd", "--json", "list", "--assignee", "nobody"],
        &["sd", "--json", "show", &f.id.clone()],
        &["sd", "--json", "show", "sd-absent"],
    ];
    for args in commands {
        let request = f.request(args);
        let own = render(&mut f.board, &f.config, &f.cfg, request, 4).unwrap();
        for view in &mut views {
            let cli = Cli::try_parse_from(args).unwrap();
            let (other, progress) = view
                .read(None, |b, _| {
                    super::super::super::super::dispatch_board_read(&cli, &f.cfg, &context(), b)
                        .or_else(|e| {
                            Ok(super::super::super::super::error_outcome(true, &e, vec![]))
                        })
                })
                .unwrap();
            assert_eq!(other.stdout, own.result.stdout, "{args:?}");
            assert_eq!(other.code, own.result.code, "{args:?}");
            assert_eq!(progress.source_tx, own.source_tx);
            assert_eq!(progress.local_tx, own.local_tx);
        }
    }
}

/// A suspend or clock change that only the render thread has seen yet: the
/// proof is from before it, so the read is refused.
#[test]
fn a_clock_change_before_or_during_a_render_refuses_it() {
    let (mut f, views) = shared();
    let mut clock = Clock::new();
    let (now, _) = clock.sample();
    f.prove(1, now);
    let refusals = Arc::new(Mutex::new(refusals::Refusals::default()));
    let mut lanes = lanes::Lanes::start(views, &f.config, &f.cfg, &clock, &refusals)
        .unwrap()
        .unwrap();
    let give = |lanes: &lanes::Lanes, f: &Fixture, clock: &Clock| {
        let (server, mut client) = UnixStream::pair().unwrap();
        client.set_read_timeout(Some(PATIENCE)).unwrap();
        let since = clock.elapsed_ms();
        let job = lanes::Job {
            stream: server,
            request: f.request(&LIST),
            since,
            park_ms: 0,
            parked: false,
        };
        lanes.give(job, since, &refusals);
        move || receive::<Answer>(&mut client, MAX_REPLY).unwrap()
    };
    lanes.post(&f.board, &clock, now, true, None);
    assert!(give(&lanes, &f, &clock)().is_ok());

    // The wall clock ran ten seconds further than the monotonic one.
    let steady = clock.last;
    clock.last.1 -= Duration::from_secs(10);
    lanes.post(&f.board, &clock, now, true, None);
    let e = give(&lanes, &f, &clock)().err().unwrap();
    assert!(e.contains(UNPROVEN), "{e}");

    clock.last = steady;
    lanes.post(&f.board, &clock, now, true, None);
    let gate = Gate::on(&f.config, "list");
    let mut slow = give(&lanes, &f, &clock);
    wait("the list to start", || gate.entered() == 1);
    lanes.void();
    gate.open();
    let e = slow().err().unwrap();
    assert!(e.contains(UNPROVEN) && e.contains("withdrawn"), "{e}");
}

/// The image of a shared replica is the plain file every reader version opens,
/// and what the log takes is given back.
#[test]
fn a_shared_replica_writes_a_plain_image_and_empties_its_log() {
    let (mut f, mut views) = shared();
    f.title("in the log");
    let path = staging(&f).join("image");
    fs::File::create(&path).unwrap();
    let steps = f.board.image_source().unwrap();
    steps.write_steps(&path, || Ok(())).unwrap();
    assert_eq!(fs::read(&path).unwrap()[18..20], [1, 1]);
    let left = beside(path.parent().unwrap());
    assert!(left.is_empty(), "{left:?}");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let resumed = f.config.resume(&path).unwrap();
    assert_eq!(resumed.applied_source_tx(), f.board.applied_source_tx());

    let log = f.board.log().unwrap();
    assert!(log.bytes().unwrap() > 0 && log.pages().unwrap() > 0);
    // A read in progress keeps its state, and the log with it.
    let (title, _) = views[0]
        .read(None, |b, _| {
            f.title("later");
            assert!(!f.board.log().unwrap().empty().unwrap());
            Ok(b.snapshot(None)?.seeds[&f.id].title.clone())
        })
        .unwrap();
    assert_eq!(title, "in the log");
    assert!(f.board.log().unwrap().empty().unwrap());
    assert_eq!(f.board.log().unwrap().bytes().unwrap(), 0);
    let read = |view: &mut BoardView| {
        let id = f.id.clone();
        view.read(None, |b, _| Ok(b.snapshot(None)?.seeds[&id].title.clone()))
            .unwrap()
            .0
    };
    assert_eq!(read(&mut views[0]), "later");
    assert_eq!(read(&mut views[1]), "later");
}

impl Fixture {
    /// One commit at the source, applied here.
    fn title(&mut self, title: &str) {
        let update = UpdateReq {
            title: Some(title.into()),
            ..Default::default()
        };
        engine::update(
            &mut self.source,
            &context(),
            std::slice::from_ref(&self.id),
            &update,
        )
        .unwrap();
        for frame in self.session.poll(self.source.store(), 100, None).unwrap().0 {
            self.board.apply_frame(frame.event, &frame.data, 2).unwrap();
        }
    }
}

/// The same reads of the same 1,500 items on both kinds of replica. Small and
/// made up: it says nothing about a large board or a busy host.
#[test]
#[ignore = "prints a comparison of render times; run explicitly"]
fn render_times_on_both_kinds_of_replica() {
    for shared_replica in [false, true, false, true] {
        let mut f = Fixture::new();
        shared_replicas(shared_replica);
        f.board = f.config.startup_board().unwrap().0;
        shared_replicas(true);
        let mut views = f.board.views();
        assert_eq!(!views.is_empty(), shared_replica);
        let request = f.board.stream_request().unwrap();
        let source = f.source.store();
        let (session, open) =
            Session::open(source, &request, "times".into(), f.identity.clone()).unwrap();
        f.session = session;
        f.board.apply_frame(open.event, &open.data, 1).unwrap();
        for chunk in 0..6u8 {
            let items: Vec<_> = (0..250)
                .map(|i| engine::BulkItem {
                    req: CreateReq {
                        title: format!("seed {chunk} {i}"),
                        description: Some("body text ".repeat(30)),
                        ..Default::default()
                    },
                    notes: None,
                    design: None,
                })
                .collect();
            engine::create_many(&mut f.source, &context(), &items, false).unwrap();
            f.prove(2 + chunk, 20 + u64::from(chunk));
        }
        let show = ["sd", "--json", "show", &f.id.clone()];
        let mut nonce = 10;
        for args in [&READY[..], &LIST[..], &show[..]] {
            let cli = Cli::try_parse_from(args).unwrap();
            let mut took: Vec<Duration> = (0..16)
                .map(|n| {
                    // A commit before each read: no answer comes from a memo.
                    f.title(&format!("time {n}"));
                    if !shared_replica {
                        nonce += 1;
                        f.prove(nonce, 30);
                    }
                    let cfg = &f.cfg;
                    let run = |b: &QuipuBackend| {
                        super::super::super::super::dispatch_board_read(&cli, cfg, &context(), b)
                    };
                    let started = Instant::now();
                    if let Some(view) = views.last_mut() {
                        view.read(None, |b, _| run(b)).unwrap();
                    } else {
                        f.board.read(31, 5000, |b, _| run(b)).unwrap();
                    }
                    started.elapsed()
                })
                .skip(1)
                .collect();
            took.sort();
            eprintln!(
                "shared={shared_replica} {}: median {:?} longest {:?}",
                args[2], took[7], took[14]
            );
        }
    }
}
