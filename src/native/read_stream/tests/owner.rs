//! The resident reader against a source whose board moves to a graph-set
//! owner and back. The source is a loopback server over two real stores with
//! the real stream sessions; only the split routing and its refusals, which
//! the pinned quipu crate does not have, are played here from their contract.
use super::*;
use quipu::replicate_wire::{event, message, Signed};
use std::{
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};

#[path = "owner/broken.rs"]
mod broken;
#[cfg(target_os = "linux")]
#[path = "owner/log.rs"]
mod log;
#[path = "owner/slow.rs"]
mod slow;

const MOVED: &str = "a replication graph moved to another owner; this stream no longer covers it";
const BOUNDARY_TEXT: &str =
    "requested change range crosses a member migration boundary; rebootstrap the member graph";
const CODE: &str = "[reason=source_moved]";
const NEW_COPY: &str = "[reason=new_copy_needed]";
const UNPROVEN: &str = "[reason=freshness_unknown]";
/// The reader's recheck interval in these tests.
const RECHECK_MS: u64 = 200;
const PATIENCE: Duration = Duration::from_secs(30);

/// How a legacy stream learns that its graphs moved.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ending {
    /// A poll sends the signed control frame.
    SignedEpochEnd,
    /// The next challenge answers 409 and closes the stream.
    ChallengeConflict,
    /// The stream closes with nothing said; the reconnect answers 400.
    Dropped,
}

struct Open {
    session: Session,
    peer: TcpStream,
    on_owner: bool,
    seq: u64,
}

/// What the source saw and sent.
#[derive(Default)]
struct Log {
    /// Every `/replicate/stream` body, exactly as received.
    bodies: Vec<String>,
    /// Source transactions sent, and whether the owner sent them.
    sent: Vec<(bool, i64)>,
}

struct Host {
    legacy: QuipuBackend,
    owner: QuipuBackend,
    identity: Arc<SigningIdentity>,
    split: bool,
    /// The legacy store took the graphs back in the transaction before this
    /// one, and does not continue from an older cursor.
    restart_tx: i64,
    /// Every legacy stream request gets this status and body instead.
    refuse: Option<(u16, Value)>,
    /// Every request answers 503.
    down: bool,
    /// The source has this epoch instead: legacy sessions are signed with it,
    /// and an owner cursor of the old one is refused.
    epoch: Option<String>,
    open: Option<Open>,
    sessions: u64,
    log: Arc<Mutex<Log>>,
}

fn source_epoch(b: &QuipuBackend) -> String {
    b.store().log_epoch().unwrap()
}

impl Host {
    fn split(&mut self, ending: Ending) {
        self.split = true;
        match ending {
            Ending::ChallengeConflict => {}
            Ending::Dropped => self.open = None,
            Ending::SignedEpochEnd => {
                let mut open = self.open.take().expect("a live stream");
                let (id, scope) = (
                    open.session.id().to_owned(),
                    open.session.scope().to_owned(),
                );
                let store_id = self.legacy.store().store_id().unwrap();
                let log_epoch = source_epoch(&self.legacy);
                let signature = self.identity.sign(&message(&Signed::Control {
                    session: &id,
                    store_id: &store_id,
                    log_epoch: &log_epoch,
                    scope: &scope,
                    frame_seq: open.seq + 1,
                    kind: "epoch_end",
                    reason: MOVED,
                }));
                let data = json!({"session": id, "frame_seq": open.seq + 1,
                    "source": {"store_id": store_id, "log_epoch": log_epoch},
                    "kind": "epoch_end", "reason": MOVED, "signature": signature});
                let _ = write!(open.peer, "event: {}\ndata: {data}\n\n", event::CONTROL);
            }
        }
    }
    fn title(&mut self, owner: bool, id: &str, title: &str) {
        let store = if owner {
            &mut self.owner
        } else {
            &mut self.legacy
        };
        engine::update(
            store,
            &context(),
            &[id.to_owned()],
            &UpdateReq {
                title: Some(title.into()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    /// The server gives the graphs back: the old store gets what the owner
    /// wrote (here `title`), and streams only from after that.
    fn take_back(&mut self, id: &str, title: &str) {
        self.title(false, id, title);
        self.restart_tx = self.head(false);
        self.split = false;
        self.open = None;
    }
    fn head(&self, owner: bool) -> i64 {
        let store = if owner { &self.owner } else { &self.legacy };
        store.store().transaction_head().unwrap()
    }
    /// Poll the open session, answering `nonce` when given.
    fn push(&mut self, nonce: Option<[u8; 16]>) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let store = if open.on_owner {
            &self.owner
        } else {
            &self.legacy
        };
        let (frames, _) = open.session.poll(store.store(), 64, nonce).unwrap();
        for frame in frames {
            let data: Value = serde_json::from_str(&frame.data).unwrap();
            open.seq = data["frame_seq"].as_u64().unwrap();
            if frame.event == event::TX {
                let tx = data["source_tx"].as_i64().unwrap();
                self.log.lock().unwrap().sent.push((open.on_owner, tx));
            }
            if write!(
                open.peer,
                "event: {}\ndata: {}\n\n",
                frame.event, frame.data
            )
            .is_err()
            {
                self.open = None;
                return;
            }
        }
    }
    fn stream(&mut self, mut peer: TcpStream, body: &str) {
        self.log.lock().unwrap().bodies.push(body.to_owned());
        if self.down {
            return respond(&mut peer, 503, "stream_capacity_exhausted");
        }
        let body: Value = serde_json::from_str(body).unwrap();
        let cursor = body.get("owner_cursor");
        let refusal = match (cursor, self.split) {
            (Some(_), false) => Some("replication requires one routed owner"),
            (None, true) => Some(MOVED),
            (Some(c), true) if c["store_id"] != json!(self.owner.store().store_id().unwrap()) => {
                Some("owner history refused: unknown store_id")
            }
            (Some(c), true)
                if self.epoch.is_some() || c["log_epoch"] != json!(source_epoch(&self.owner)) =>
            {
                Some("owner history refused: unknown or stale log_epoch")
            }
            _ => None,
        };
        if let Some(refusal) = refusal {
            return respond(&mut peer, 400, refusal);
        }
        let on_owner = cursor.is_some();
        if !on_owner {
            if let Some((status, body)) = &self.refuse {
                return respond_with(&mut peer, *status, body);
            }
            if body["since"].as_i64().unwrap() < self.restart_tx {
                return respond_with(&mut peer, 409, &boundary(self.restart_tx));
            }
        }
        let request = quipu::replicate_source::StreamRequest {
            graphs: serde_json::from_value(body["graphs"].clone()).unwrap(),
            context_graphs: serde_json::from_value(body["context_graphs"].clone()).unwrap(),
            since: cursor
                .map_or(&body["since"], |c| &c["local_tx"])
                .as_i64()
                .unwrap(),
            expected_store_id: cursor
                .map_or(&body["expected_store_id"], |c| &c["store_id"])
                .as_str()
                .unwrap()
                .into(),
        };
        let store = if on_owner { &self.owner } else { &self.legacy };
        self.sessions += 1;
        let id = format!("session-{}", self.sessions);
        let since = request.since;
        let opened = Session::open(store.store(), &request, id.clone(), self.identity.clone());
        let Ok((session, first)) = opened else {
            return respond(&mut peer, 400, "replication source store identity mismatch");
        };
        let mut data = first.data;
        if let Some(epoch) = &self.epoch {
            let store_id = &request.expected_store_id;
            let signature = self.identity.sign(&message(&Signed::Session {
                session: &id,
                store_id,
                log_epoch: epoch,
                scope: session.scope(),
                since,
            }));
            data = json!({"session": id, "frame_seq": 0, "since": since,
                "scope": session.scope(), "signature": signature,
                "source": {"store_id": store_id, "log_epoch": epoch}})
            .to_string();
        }
        write!(
            peer,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: {}\ndata: {data}\n\n",
            first.event
        )
        .unwrap();
        self.open = Some(Open {
            session,
            peer,
            on_owner,
            seq: 0,
        });
    }
    fn challenge(&mut self, mut peer: TcpStream, body: &str) {
        let body: Value = serde_json::from_str(body).unwrap();
        if self.down {
            return respond(&mut peer, 503, "unavailable");
        }
        match &self.open {
            Some(open) if body["session"] == json!(open.session.id()) => {
                if self.split != open.on_owner {
                    self.open = None;
                    return respond(&mut peer, 409, MOVED);
                }
            }
            _ => return respond(&mut peer, 404, "no open stream session with that id"),
        }
        let nonce = body["nonce"].as_str().unwrap();
        let nonce = u128::from_str_radix(nonce, 16).unwrap().to_be_bytes();
        respond(&mut peer, 202, "");
        self.push(Some(nonce));
    }
    fn serve(&mut self, peer: TcpStream) {
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut reader = BufReader::new(peer.try_clone().unwrap());
        let (mut path, mut length) = (String::new(), 0);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            if path.is_empty() {
                path = line.split(' ').nth(1).unwrap().to_owned();
            }
            let lower = line.to_ascii_lowercase();
            if let Some(n) = lower.strip_prefix("content-length:") {
                length = n.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let body = String::from_utf8(body).unwrap();
        match path.as_str() {
            "/replicate/stream" => self.stream(peer, &body),
            "/replicate/challenge" => self.challenge(peer, &body),
            other => panic!("the reader called {other}"),
        }
    }
}

fn respond(peer: &mut TcpStream, status: u16, error: &str) {
    respond_with(peer, status, &json!({ "error": error }));
}

/// The source's refusal of a cursor from before the graphs came back.
fn boundary(restart_tx: i64) -> Value {
    json!({
        "code": "member_migration_boundary",
        "error": BOUNDARY_TEXT,
        "graph": GRAPH, "boundary_tx": restart_tx, "member_generation": 2,
        "reason": "routed_reverse", "all_graphs": false,
        "restart": {"graph": GRAPH, "since": restart_tx, "member_generation": 2},
    })
}

fn respond_with(peer: &mut TcpStream, status: u16, body: &Value) {
    let body = body.to_string();
    let _ = write!(
        peer,
        "HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

type Job = Box<dyn FnOnce(&mut Host) + Send>;

struct World {
    dir: tempfile::TempDir,
    cfg: Resolved,
    /// The seed in the legacy store, and the one only the owner has.
    legacy_id: String,
    owner_id: String,
    /// Packets for either source: same URL, graph and socket.
    legacy: PathBuf,
    owner: PathBuf,
    /// The first transaction the owner's copy does not hold is past this.
    owner_watermark: i64,
    log: Arc<Mutex<Log>>,
    jobs: mpsc::Sender<Job>,
}

impl World {
    fn new() -> Self {
        let Fixture {
            _dir: dir,
            mut cfg,
            source: legacy,
            identity,
            id: legacy_id,
            config_path,
            ..
        } = Fixture::new();
        let mut owner = QuipuBackend::in_memory(GRAPH).unwrap();
        owner
            .store()
            .graph_create(&vocab::ephemeral_graph(GRAPH))
            .unwrap();
        // More transactions than the legacy store, so the two never agree on
        // a number by accident.
        let mut owner_id = String::new();
        for title in ["filler one", "filler two", "on the owner"] {
            let request = CreateReq {
                title: title.into(),
                ..Default::default()
            };
            owner_id = engine::create(&mut owner, &context(), &request)
                .unwrap()
                .0
                .id;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        cfg.location = Location::Url(url.clone());
        private_write(&dir.path().join("replicate-token"), b"fixture-only\n");
        let mut old: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
        let mut new = pinned_packet(
            dir.path(),
            "owner-",
            &owner,
            &identity,
            quipu::share_scrub::ShareDestination::Outward,
        );
        new["graph_set_owner"] = json!(true);
        old["snapshot"] = json!(dir.path().join("legacy.image"));
        new["snapshot"] = json!(dir.path().join("owner.image"));
        let (old_path, new_path) = (dir.path().join("old.json"), dir.path().join("new.json"));
        for (packet, path) in [(&mut old, &old_path), (&mut new, &new_path)] {
            packet["primary_url"] = json!(url);
            private_write(path, &encode(packet).unwrap());
        }
        let owner_watermark = owner.store().transaction_head().unwrap();
        let log = Arc::new(Mutex::new(Log::default()));
        let (jobs, work) = mpsc::channel::<Job>();
        let seen = log.clone();
        thread::spawn(move || {
            let mut host = Host {
                legacy,
                owner,
                identity,
                split: false,
                restart_tx: 0,
                refuse: None,
                down: false,
                epoch: None,
                open: None,
                sessions: 0,
                log: seen,
            };
            loop {
                match work.try_recv() {
                    Ok(job) => job(&mut host),
                    Err(mpsc::TryRecvError::Disconnected) => return,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                host.push(None);
                match listener.accept() {
                    Ok((peer, _)) => {
                        peer.set_nonblocking(false).unwrap();
                        host.serve(peer);
                    }
                    Err(_) => thread::sleep(Duration::from_millis(2)),
                }
            }
        });
        Self {
            dir,
            cfg,
            legacy_id,
            owner_id,
            legacy: old_path,
            owner: new_path,
            owner_watermark,
            log,
            jobs,
        }
    }
    /// Run `job` on the source and wait for its answer.
    fn host<T: Send + 'static>(&self, job: impl FnOnce(&mut Host) -> T + Send + 'static) -> T {
        let (done, answer) = mpsc::channel();
        self.jobs
            .send(Box::new(move |h| done.send(job(h)).unwrap()))
            .unwrap();
        answer.recv_timeout(PATIENCE).unwrap()
    }
    fn start(&self, packet: &Path) -> Reader {
        self.start_with(packet, || {})
    }
    /// Start a reader whose own thread first runs `setup`.
    fn start_with(&self, packet: &Path, setup: impl FnOnce() + Send + 'static) -> Reader {
        let c = Config::load(packet, &self.cfg).unwrap();
        let (cfg, socket) = (self.cfg.clone(), c.socket.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let running = thread::spawn(move || {
            setup();
            serve(&cfg, &c, RECHECK_MS, None, || {
                stopped.load(Ordering::Acquire)
            })
            .unwrap();
        });
        Reader {
            stop,
            running,
            socket,
        }
    }
    /// One board read through the private socket, as a client makes it.
    fn list(&self, packet: &Path) -> Result<Outcome> {
        let cli = Cli::try_parse_from(["sd", "--json", "list"]).unwrap();
        read(&cli, &self.cfg, &context(), packet)
    }
    /// Read until an answer holds `text`.
    fn answered(&self, packet: &Path, text: &str) -> Outcome {
        let started = Instant::now();
        loop {
            let got = self.list(packet);
            match got {
                Ok(o) if o.stdout.contains(text) => return o,
                last => assert!(started.elapsed() < PATIENCE, "no {text:?}: {last:?}"),
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    /// Read until a refusal holds `text`. Once one read is refused, no later
    /// one may be answered.
    fn refused(&self, packet: &Path, text: &str) -> String {
        let started = Instant::now();
        let mut stopped = false;
        loop {
            match self.list(packet) {
                Ok(o) => assert!(!stopped, "answered after a refusal: {}", o.stdout),
                Err(e) if e.message.contains(text) => return e.message,
                Err(_) => stopped = true,
            }
            assert!(started.elapsed() < PATIENCE, "never refused with {text}");
            thread::sleep(Duration::from_millis(5));
        }
    }
    /// A new copy of the board from the legacy store as it is now, and the
    /// packet that pins it.
    fn new_copy(&self) -> PathBuf {
        let dir = self.dir.path().to_path_buf();
        let mut packet = self.host(move |h| {
            let outward = quipu::share_scrub::ShareDestination::Outward;
            pinned_packet(&dir, "returned-", &h.legacy, &h.identity, outward)
        });
        packet["snapshot"] = json!(self.dir.path().join("returned.image"));
        packet["primary_url"] = self.packet(&self.legacy)["primary_url"].clone();
        let path = self.dir.path().join("returned.json");
        private_write(&path, &encode(&packet).unwrap());
        path
    }
    /// Every read is refused at once with `code` across several rechecks, which
    /// go on and stay bounded.
    fn stays_refused(&self, packet: &Path, code: &str) {
        let (asked, watching) = (self.bodies().len(), Instant::now());
        while watching.elapsed() < Duration::from_millis(5 * RECHECK_MS) {
            let read = Instant::now();
            let e = self.list(packet).expect_err("served a moved board");
            assert!(e.message.contains(code), "{}", e.message);
            assert!(read.elapsed() < Duration::from_secs(1), "the read waited");
            thread::sleep(Duration::from_millis(5));
        }
        let rechecks = self.bodies().len() - asked;
        assert!((2..=12).contains(&rechecks), "{code}: {rechecks}");
    }
    /// The packet's restart image, once the serving reader has written it.
    fn image(&self, packet: &Path) -> PathBuf {
        let image: PathBuf =
            serde_json::from_value(self.packet(packet)["snapshot"].clone()).unwrap();
        let started = Instant::now();
        while !image.exists() {
            assert!(started.elapsed() < PATIENCE, "no image was written");
            thread::sleep(Duration::from_millis(5));
        }
        image
    }
    fn bodies(&self) -> Vec<String> {
        self.log.lock().unwrap().bodies.clone()
    }
    fn packet(&self, path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }
}

struct Reader {
    stop: Arc<AtomicBool>,
    running: thread::JoinHandle<()>,
    socket: PathBuf,
}
impl Reader {
    /// Stop the reader and retire its socket, as its operator does.
    fn stop(self) {
        self.stop.store(true, Ordering::Release);
        self.running.join().unwrap();
        fs::remove_file(self.socket).unwrap();
    }
}

fn source_tx(outcome: &Outcome) -> i64 {
    let (_, rest) = outcome.stderr.split_once("source tx ").unwrap();
    rest.split(',').next().unwrap().parse().unwrap()
}

#[test]
fn a_legacy_packet_sends_the_released_request_bytes() {
    let w = World::new();
    let reader = w.start(&w.legacy);
    let got = w.answered(&w.legacy, "before");
    let store = w.packet(&w.legacy)["store_id"].clone();
    assert_eq!(
        w.bodies(),
        [format!(
            r#"{{"context_graphs":[],"expected_store_id":{store},"graphs":["{GRAPH}","{}"],"since":{}}}"#,
            vocab::ephemeral_graph(GRAPH),
            source_tx(&got)
        )]
    );
    reader.stop();
}

#[test]
fn an_owner_packet_resumes_with_owner_cursor_and_no_gap_or_repeat() {
    let w = World::new();
    w.host(|h| h.split = true);
    let reader = w.start(&w.owner);
    w.answered(&w.owner, "on the owner");
    let id = w.owner_id.clone();
    let first = w.host(move |h| {
        h.title(true, &id, "first change");
        h.head(true)
    });
    let got = w.answered(&w.owner, "first change");
    assert_eq!(source_tx(&got), first);
    // A lost connection resumes from the reader's own committed transaction.
    let id = w.owner_id.clone();
    let second = w.host(move |h| {
        h.open = None;
        h.title(true, &id, "second change");
        h.head(true)
    });
    assert_eq!(source_tx(&w.answered(&w.owner, "second change")), second);
    let packet = w.packet(&w.owner);
    let body = |tx: i64| {
        format!(
            r#"{{"context_graphs":[],"graphs":["{GRAPH}","{}"],"owner_cursor":{{"local_tx":{tx},"log_epoch":{},"store_id":{}}}}}"#,
            vocab::ephemeral_graph(GRAPH),
            packet["log_epoch"],
            packet["store_id"]
        )
    };
    assert_eq!(w.bodies(), [body(w.owner_watermark), body(first)]);
    // What one unbroken session sends after the copy.
    let since = w.owner_watermark;
    let expected = w.host(move |h| {
        let request = quipu::replicate_source::StreamRequest {
            graphs: vec![GRAPH.into(), vocab::ephemeral_graph(GRAPH)],
            context_graphs: vec![],
            since,
            expected_store_id: h.owner.store().store_id().unwrap(),
        };
        let (mut session, _) = Session::open(
            h.owner.store(),
            &request,
            "whole".into(),
            h.identity.clone(),
        )
        .unwrap();
        let (frames, _) = session.poll(h.owner.store(), 64, None).unwrap();
        let txs = frames.iter().filter(|f| f.event == event::TX);
        txs.map(|f| serde_json::from_str::<Value>(&f.data).unwrap())
            .map(|data| (true, data["source_tx"].as_i64().unwrap()))
            .collect::<Vec<_>>()
    });
    assert_eq!(expected.len(), 2);
    assert_eq!(w.log.lock().unwrap().sent, expected);
    reader.stop();
}

fn the_board_moves_under_a_live_reader(ending: Ending) {
    let w = World::new();
    let reader = w.start(&w.legacy);
    w.answered(&w.legacy, "before");
    let image = w.image(&w.legacy);
    w.host(move |h| h.split(ending));
    let reason = w.refused(&w.legacy, CODE);
    assert!(reason.contains("UNKNOWN"), "{reason}");
    w.stays_refused(&w.legacy, CODE);
    // The old store's log did not end, so its image is kept.
    assert!(image.exists());
    // The server rolls the split back. The reader ran through the move: its
    // cursor is from before it, and only a new copy helps.
    let id = w.legacy_id.clone();
    w.host(move |h| h.take_back(&id, "after the rollback"));
    let reason = w.refused(&w.legacy, NEW_COPY);
    assert!(reason.contains("a new copy is needed"), "{reason}");
    assert!(!reason.contains(BOUNDARY_TEXT), "{reason}");
    w.stays_refused(&w.legacy, NEW_COPY);
    reader.stop();
    let returned = w.new_copy();
    let reader = w.start(&returned);
    w.answered(&returned, "after the rollback");
    let legacy_only = |b: &String| b.contains("\"since\"") && !b.contains("owner_cursor");
    assert!(w.bodies().iter().all(legacy_only));
    reader.stop();
}

#[test]
fn a_signed_epoch_end_for_moved_graphs_refuses_every_later_read() {
    the_board_moves_under_a_live_reader(Ending::SignedEpochEnd);
}

#[test]
fn a_challenge_conflict_for_moved_graphs_refuses_every_later_read() {
    the_board_moves_under_a_live_reader(Ending::ChallengeConflict);
}

#[test]
fn a_dropped_stream_and_refused_reconnect_refuse_every_later_read() {
    the_board_moves_under_a_live_reader(Ending::Dropped);
}

/// A live reader whose next stream request gets `status` and `body`.
fn refused_with(status: u16, body: Value) -> (World, Reader) {
    let w = World::new();
    let reader = w.start(&w.legacy);
    w.answered(&w.legacy, "before");
    w.host(move |h| {
        h.refuse = Some((status, body));
        h.open = None;
    });
    (w, reader)
}

#[test]
fn a_409_with_the_boundary_code_says_that_a_new_copy_is_needed() {
    let (w, reader) = refused_with(409, boundary(9));
    let reason = w.refused(&w.legacy, NEW_COPY);
    assert!(reason.contains("a new copy is needed"), "{reason}");
    for shown in [BOUNDARY_TEXT, "member_migration_boundary", GRAPH] {
        assert!(!reason.contains(shown), "{reason}");
    }
    w.stays_refused(&w.legacy, NEW_COPY);
    // An outage says nothing new about the source.
    w.host(|h| h.down = true);
    w.stays_refused(&w.legacy, NEW_COPY);
    reader.stop();
}

#[test]
fn a_409_with_another_code_is_unknown_freshness_as_before() {
    let mut body = boundary(9);
    body["code"] = json!("member_migration_boundary_v2");
    let (w, reader) = refused_with(409, body);
    w.refused(&w.legacy, UNPROVEN);
    let watching = Instant::now();
    while watching.elapsed() < Duration::from_secs(2) {
        let e = w.list(&w.legacy).expect_err("served without a proof");
        assert!(e.message.contains(UNPROVEN), "{}", e.message);
    }
    w.host(|h| h.refuse = None);
    w.answered(&w.legacy, "before");
    reader.stop();
}

#[test]
fn an_ambiguous_end_is_unknown_freshness_and_never_a_move() {
    let w = World::new();
    let reader = w.start(&w.legacy);
    w.answered(&w.legacy, "before");
    w.host(|h| {
        h.open = None;
        h.down = true;
    });
    w.refused(&w.legacy, UNPROVEN);
    let watching = Instant::now();
    while watching.elapsed() < Duration::from_secs(2) {
        let e = w.list(&w.legacy).expect_err("served without a proof");
        assert!(e.message.contains(UNPROVEN), "{}", e.message);
    }
    w.host(|h| h.down = false);
    w.answered(&w.legacy, "before");
    reader.stop();
}

/// Another log epoch ends this replica for good. The reader notices that the
/// source is back, but only a restart from the pinned bootstrap may serve.
#[test]
fn a_new_log_epoch_refuses_until_a_restart_after_the_source_returns() {
    let w = World::new();
    let reader = w.start(&w.legacy);
    w.answered(&w.legacy, "before");
    let image = w.image(&w.legacy);
    w.host(|h| {
        h.open = None;
        h.epoch = Some("urn:uuid:another-epoch".into());
    });
    let reason = w.refused(&w.legacy, CODE);
    assert!(reason.contains("epoch"), "{reason}");
    assert!(!image.exists(), "an ended lineage keeps no image");
    w.host(|h| h.epoch = None);
    w.refused(&w.legacy, "restart the reader");
    // Noticed: nothing is left to ask the source.
    let asked = w.bodies().len();
    thread::sleep(Duration::from_millis(3 * RECHECK_MS));
    assert_eq!(w.bodies().len(), asked);
    assert!(w.list(&w.legacy).is_err());
    reader.stop();
    let reader = w.start(&w.legacy);
    w.answered(&w.legacy, "before");
    reader.stop();
}

/// An owner reader is told about its own source the same way.
#[test]
fn an_owner_reader_refuses_a_foreign_store_epoch_or_routing() {
    let w = World::new();
    // Not split yet: no owner has these graphs.
    let reader = w.start(&w.owner);
    w.refused(&w.owner, CODE);
    w.host(|h| h.split = true);
    w.answered(&w.owner, "on the owner");
    // Another store takes the owner's place, and leaves it again.
    let original = w.host(|h| {
        h.open = None;
        std::mem::replace(&mut h.owner, QuipuBackend::in_memory(GRAPH).unwrap())
    });
    let reason = w.refused(&w.owner, CODE);
    assert!(reason.contains("store"), "{reason}");
    w.host(move |h| h.owner = original);
    w.answered(&w.owner, "on the owner");
    // The owner's log gets another epoch.
    w.host(|h| {
        h.open = None;
        h.epoch = Some("urn:uuid:another-epoch".into());
    });
    let reason = w.refused(&w.owner, CODE);
    assert!(reason.contains("epoch"), "{reason}");
    w.host(|h| h.epoch = None);
    w.answered(&w.owner, "on the owner");
    // It never asked in the legacy form.
    assert!(w.bodies().iter().all(|b| !b.contains("\"since\"")));
    reader.stop();
}

/// Same store, epoch and manifest: only the source kind differs.
#[test]
fn a_replica_of_another_store_epoch_or_kind_is_refused_before_serving() {
    let fx = Fixture::new();
    let dir = staging(&fx);
    let kinds = [("store", false), ("owner", true)];
    let packet = |name: &str, owner: bool| {
        packet_with(&fx, &format!("{name}.json"), |p| {
            if owner {
                p["graph_set_owner"] = json!(true);
            }
        })
    };
    for (name, owner) in kinds {
        let own = packet(name, owner);
        let image = dir.join(name);
        own.write_offline_snapshot(&image).unwrap();
        assert!(own.resume(&image).is_ok());
        let other = packet("other", !owner);
        let e = other.resume(&image).map(|_| ()).unwrap_err();
        assert!(e.message.contains("source kind"), "{}", e.message);
        // A start says so, and serves its own pinned bootstrap instead.
        let mut started = other;
        started.snapshot = Some(image);
        let (_, origin) = started.startup_board().unwrap();
        assert!(matches!(origin, snapshot::Origin::Bootstrap));
    }
    // An image of another store, under the packet that pins this one.
    let foreign = Fixture::new();
    let image = staging(&foreign).join("foreign");
    foreign.config.write_offline_snapshot(&image).unwrap();
    let e = fx.config.resume(&image).map(|_| ()).unwrap_err();
    assert!(e.message.contains("another store"), "{}", e.message);
    // A bootstrap whose store or epoch is not the packet's.
    for (field, reason) in [
        ("store_id", "another store"),
        ("log_epoch", "another log epoch"),
    ] {
        for owner in [false, true] {
            let c = packet_with(&fx, "foreign.json", |p| {
                p[field] = json!("urn:uuid:other");
                if owner {
                    p["graph_set_owner"] = json!(true);
                }
            });
            let e = c.startup_board().map(|_| ()).unwrap_err();
            assert!(e.message.contains(reason), "{field}: {}", e.message);
        }
    }
}

/// The new checkpoint is made while the old reader serves. One restart takes
/// the reader to the owner, and one with a new copy takes it back.
#[test]
fn a_prepared_switch_and_its_way_back_take_one_restart_each() {
    let w = World::new();
    let old = w.start(&w.legacy);
    w.answered(&w.legacy, "before");
    // Prepared offline, beside the serving reader.
    let staged = w.dir.path().join("staged.image");
    run(&w.cfg, &w.owner, true, None).unwrap();
    let out = write_snapshot(&w.cfg, &w.owner, &staged).unwrap();
    let out: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(out["source_tx"], json!(w.owner_watermark));
    // The lag gate cannot compare the two logs, and says so.
    let e = check_snapshot(&w.cfg, &w.owner, &staged, u64::MAX).unwrap_err();
    assert!(e.message.contains("admitted binding"), "{}", e.message);
    // A client that already uses the new packet gets nothing from the old reader.
    assert!(w.list(&w.owner).is_err());
    let image = w.image(&w.legacy);
    let retained = w.dir.path().join("retained.image");
    fs::copy(&image, &retained).unwrap();

    w.host(|h| h.split(Ending::Dropped));
    w.refused(&w.legacy, CODE);
    fs::rename(&staged, w.dir.path().join("owner.image")).unwrap();
    old.stop();
    let new = w.start(&w.owner);
    let got = w.answered(&w.owner, "on the owner");
    assert!(!got.stdout.contains("before"));
    let id = w.owner_id.clone();
    w.host(move |h| h.title(true, &id, "written on the owner"));
    w.answered(&w.owner, "written on the owner");

    // Back: the old store gets the owner's write.
    let id = w.legacy_id.clone();
    w.host(move |h| h.take_back(&id, "written on the owner"));
    w.refused(&w.owner, CODE);
    new.stop();
    // The retained packet and image start, but the server does not continue
    // from before the move.
    fs::rename(&retained, &image).unwrap();
    let c = Config::load(&w.legacy, &w.cfg).unwrap();
    assert!(matches!(
        c.startup_board().unwrap().1,
        snapshot::Origin::Snapshot
    ));
    let retained = w.start(&w.legacy);
    w.refused(&w.legacy, NEW_COPY);
    w.stays_refused(&w.legacy, NEW_COPY);
    retained.stop();
    // A new copy has the owner's write, and its stream continues.
    let returned = w.new_copy();
    run(&w.cfg, &returned, true, None).unwrap();
    let back = w.start(&returned);
    w.answered(&returned, "written on the owner");
    let id = w.legacy_id.clone();
    w.host(move |h| h.title(false, &id, "written after the return"));
    w.answered(&returned, "written after the return");
    back.stop();
}

/// Seed of the test key that signed `tests/fixtures/released-reader`. Public on
/// purpose: it signs nothing else. Release 0.47.3 wrote that fixture's manifest,
/// bootstrap and restart image for a fixture board.
const RELEASED_SEED: [u8; 32] = [35; 32];

/// The released fixture in private files under `fx`.
struct Released {
    manifest: PathBuf,
    bootstrap: PathBuf,
    image: PathBuf,
}

impl Released {
    fn install(fx: &Fixture) -> Self {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/released-reader");
        let install = |name: &str, bytes: &[u8]| {
            let path = fx._dir.path().join(format!("released-{name}"));
            private_write(&path, bytes);
            path
        };
        let copy = |name: &str| install(name, &fs::read(source.join(name)).unwrap());
        let mut image = Vec::new();
        flate2::read::GzDecoder::new(fs::File::open(source.join("replica.image.gz")).unwrap())
            .read_to_end(&mut image)
            .unwrap();
        Self {
            manifest: copy("manifest.json"),
            bootstrap: copy("bootstrap.sse"),
            image: install("replica.image", &image),
        }
    }
    /// Make `packet` pin this fixture, signed by the key of `stream_key`.
    fn pin(&self, packet: &mut Value, stream_key: &str) {
        let raw = fs::read(&self.manifest).unwrap();
        let manifest: Value = serde_json::from_slice(&raw).unwrap();
        for field in ["store_id", "log_epoch"] {
            packet[field] = manifest["source"][field].clone();
        }
        for field in ["scope_digest", "policy_digest"] {
            packet[field] = manifest[field].clone();
        }
        packet["manifest_sha256"] = json!(crate::native::attest::sha256_hex(&raw));
        packet["stream_key"] = json!(stream_key);
        packet["manifest"] = json!(self.manifest);
        packet["bootstrap"] = json!(self.bootstrap);
        packet["snapshot"] = json!(self.image);
    }
}

fn released_key() -> String {
    let key = Ed25519KeyPair::from_seed_unchecked(&RELEASED_SEED).unwrap();
    quipu::signing::public_key_hex(&key)
}

#[test]
fn an_image_written_by_a_released_reader_resumes_for_a_legacy_packet_only() {
    let fx = Fixture::new();
    let released = Released::install(&fx);
    let packet = |name: &str, owner: bool| {
        packet_with(&fx, name, |p| {
            released.pin(p, &released_key());
            if owner {
                p["graph_set_owner"] = json!(true);
            }
        })
    };
    let (board, origin) = packet("legacy.json", false).startup_board().unwrap();
    assert!(matches!(origin, snapshot::Origin::Snapshot));
    assert!(board.stream_request().unwrap().since > 0);
    let e = packet("owner.json", true)
        .resume(&released.image)
        .map(|_| ());
    let e = e.unwrap_err();
    assert!(e.message.contains("source kind"), "{}", e.message);
}

/// The reader has no signing key of its own: the packet must name one, and
/// only the one that signed the bootstrap is accepted.
#[test]
fn the_stream_key_comes_only_from_the_packet() {
    let fx = Fixture::new();
    let released = Released::install(&fx);
    let signed = packet_with(&fx, "signed.json", |p| released.pin(p, &released_key()));
    signed.bootstrap().unwrap();

    let other = fx.identity.public_key_hex();
    let other = packet_with(&fx, "other.json", |p| released.pin(p, &other));
    assert!(other.bootstrap().is_err());
    assert!(other.resume(&released.image).is_err());
    assert!(other.startup_board().is_err());

    let path = fx._dir.path().join("signed.json");
    let mut packet: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    packet.as_object_mut().unwrap().remove("stream_key");
    private_write(&path, &encode(&packet).unwrap());
    assert!(Config::load(&path, &fx.cfg).is_err());
    let e = serde_json::from_value::<Config>(packet).unwrap_err();
    assert!(e.to_string().contains("missing field `stream_key`"), "{e}");
}
