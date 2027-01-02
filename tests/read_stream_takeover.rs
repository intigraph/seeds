//! One `sd read-stream` per socket, and a handover between two of them: real
//! `sd` processes on a made-up board. The source is a loopback server in this
//! test over a real store, with the real signed stream sessions.
#![cfg(all(unix, feature = "native"))]
#![allow(
    clippy::unwrap_used,
    clippy::disallowed_methods,
    clippy::disallowed_types
)]

use quipu::{
    asof_share::{self, Limits},
    replicate_source::{Session, StreamRequest},
    signing::SigningIdentity,
};
use ring::signature::Ed25519KeyPair;
use seeds::{
    backend::Ctx,
    engine::{self, CreateReq, UpdateReq},
    quipu_backend::QuipuBackend,
    vocab,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Seek, Write},
    net::{TcpListener, TcpStream},
    os::unix::{
        fs::{symlink, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

const GRAPH: &str = "urn:test:takeover-board";
const PATIENCE: Duration = Duration::from_secs(90);
/// How long one test may take. CI ends the step some minutes later, and then
/// nobody says what it waited for.
const TEST_LIMIT: Duration = Duration::from_secs(300);
/// A test that runs over its limit ends the whole test process with this code.
const OVER_LIMIT: i32 = 101;

/// What every test of this process runs and waits for at the moment.
struct Now {
    /// Child processes that have not been reaped, so their ids are still
    /// theirs. With the log, when it has one.
    children: BTreeMap<u32, (String, Option<PathBuf>)>,
    /// By a running number: since when, which test, and for what.
    waits: BTreeMap<u64, (Instant, String, String)>,
    next: u64,
}

static NOW: Mutex<Now> = Mutex::new(Now {
    children: BTreeMap::new(),
    waits: BTreeMap::new(),
    next: 0,
});

fn now() -> MutexGuard<'static, Now> {
    NOW.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Listed in [`NOW`] as something a thread waits for, until dropped.
struct Waiting(u64);

impl Waiting {
    fn new(what: &str) -> Self {
        let test = thread::current().name().unwrap_or("a helper").to_owned();
        let mut now = now();
        now.next += 1;
        let n = now.next;
        now.waits.insert(n, (Instant::now(), test, what.to_owned()));
        Self(n)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        now().waits.remove(&self.0);
    }
}

/// Say what is being waited for, end every child process and then this one.
/// The stuck threads cannot be unwound, so no destructor would do it. Written
/// to the real stderr: a captured message would be lost here.
fn over_limit(test: &str, limit: Duration) -> ! {
    use std::fmt::Write as _;
    let now = now();
    let mut say = format!("\nOVER LIMIT: {test} still ran after {limit:?}\n");
    for (since, test, what) in now.waits.values() {
        let _ = writeln!(say, "  {test} waits for {what} since {:?}", since.elapsed());
    }
    for (pid, (what, log)) in &now.children {
        let _ = writeln!(say, "  ending process {pid}: {what}");
        let log = log.as_ref().and_then(|l| fs::read_to_string(l).ok());
        for line in log.iter().flat_map(|l| l.lines()) {
            let _ = writeln!(say, "    {line}");
        }
        // SAFETY: plain call; the child is not reaped, so the id is its own.
        unsafe { libc::kill(*pid as libc::pid_t, libc::SIGKILL) };
    }
    let _ = std::io::stderr().write_all(say.as_bytes());
    std::process::exit(OVER_LIMIT)
}

/// A child process that does not outlive this value or the test's limit.
struct Running(Child);

impl Running {
    fn start(command: &mut Command, what: &str, log: Option<&Path>) -> Self {
        let mut now = now();
        let child = command.spawn().unwrap();
        let entry = (what.to_owned(), log.map(Path::to_owned));
        now.children.insert(child.id(), entry);
        Self(child)
    }
    fn id(&self) -> u32 {
        self.0.id()
    }
    /// Its status, once it has ended by itself.
    fn ended(&mut self) -> Option<ExitStatus> {
        // Reaping frees the id, so the list changes in the same moment.
        let mut now = now();
        let status = self.0.try_wait().unwrap();
        if status.is_some() {
            now.children.remove(&self.0.id());
        }
        status
    }
    /// SIGKILL, as an out-of-memory kill or a crash would end it.
    fn kill(&mut self) {
        let _ = self.0.kill();
        now().children.remove(&self.0.id());
        self.0.wait().unwrap();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Run a command to its end, for at most [`PATIENCE`].
///
/// Not `Command::output`: that reads pipes until nobody has their other end.
/// macOS cannot make a pipe that is closed on exec from the start, so a reader
/// started by another thread at that moment inherits it, and the call returns
/// only when that reader ends. A file needs no end, and is never inherited.
fn output(command: &mut Command, what: &str) -> Output {
    let mut files = [(); 2].map(|()| tempfile::tempfile().unwrap());
    let [out, err] = &files;
    command
        .stdout(out.try_clone().unwrap())
        .stderr(err.try_clone().unwrap());
    let mut child = Running::start(command, what, None);
    let status = wait(what, || child.ended());
    let [stdout, stderr] = files.each_mut().map(|file| {
        let mut bytes = Vec::new();
        file.rewind().unwrap();
        file.read_to_end(&mut bytes).unwrap();
        bytes
    });
    Output {
        status,
        stdout,
        stderr,
    }
}

fn ctx() -> Ctx {
    Ctx {
        now: "2026-10-29T00:00:00Z".into(),
        actor: "fixture".into(),
        prefix: "sd".into(),
        claims: Default::default(),
    }
}

struct Open {
    id: String,
    session: Session,
    peer: TcpStream,
    /// Not pushed to before this, unless a challenge is answered.
    next: Instant,
}

/// The replication source: any number of streams over one store.
struct Host {
    store: QuipuBackend,
    identity: Arc<SigningIdentity>,
    open: Vec<Open>,
    sessions: u64,
    /// Challenges to answer, and when.
    due: Vec<(Instant, String, [u8; 16])>,
    /// How long a proof takes to come back.
    proof_delay: Duration,
    /// Every stream but the oldest gets its transactions only this often, so
    /// a waiting reader is behind the serving one most of the time.
    lag: Duration,
}

impl Host {
    fn push(&mut self, only: Option<(&str, [u8; 16])>) {
        let (store, lag, now) = (&self.store, self.lag, Instant::now());
        let mut oldest = true;
        self.open.retain_mut(|o| {
            let behind = !std::mem::take(&mut oldest);
            let nonce = match only {
                Some((id, nonce)) if id == o.id => Some(nonce),
                Some(_) => return true,
                None if behind && now < o.next => return true,
                None => None,
            };
            o.next = now + lag;
            let (frames, _) = o.session.poll(store.store(), 64, nonce).unwrap();
            frames
                .iter()
                .all(|f| write!(o.peer, "event: {}\ndata: {}\n\n", f.event, f.data).is_ok())
        });
    }
    fn pass(&mut self) {
        self.push(None);
        let now = Instant::now();
        let (due, later) = std::mem::take(&mut self.due)
            .into_iter()
            .partition(|d| d.0 <= now);
        self.due = later;
        for (_, id, nonce) in due {
            self.push(Some((&id, nonce)));
        }
    }
    fn serve(&mut self, mut peer: TcpStream) {
        peer.set_nonblocking(false).unwrap();
        // Writes too: the store is locked meanwhile. macOS refuses the option
        // when the reader has been killed since it connected.
        let limit = Some(Duration::from_secs(2));
        if peer.set_read_timeout(limit).is_err() || peer.set_write_timeout(limit).is_err() {
            return;
        }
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
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = n.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0; length];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        match path.as_str() {
            "/replicate/stream" => {
                let request = StreamRequest {
                    graphs: serde_json::from_value(body["graphs"].clone()).unwrap(),
                    context_graphs: serde_json::from_value(body["context_graphs"].clone()).unwrap(),
                    since: body["since"].as_i64().unwrap(),
                    expected_store_id: body["expected_store_id"].as_str().unwrap().into(),
                };
                self.sessions += 1;
                let id = format!("session-{}", self.sessions);
                let (session, first) = Session::open(
                    self.store.store(),
                    &request,
                    id.clone(),
                    self.identity.clone(),
                )
                .unwrap();
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                if write!(
                    peer,
                    "{head}event: {}\ndata: {}\n\n",
                    first.event, first.data
                )
                .is_ok()
                {
                    let next = Instant::now();
                    self.open.push(Open {
                        id,
                        session,
                        peer,
                        next,
                    });
                }
            }
            "/replicate/challenge" => {
                let id = body["session"].as_str().unwrap().to_owned();
                let nonce = u128::from_str_radix(body["nonce"].as_str().unwrap(), 16).unwrap();
                let at = Instant::now() + self.proof_delay;
                self.due.push((at, id, nonce.to_be_bytes()));
                let _ = write!(
                    peer,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
            // A ready read's optional side-read goes to the primary.
            _ => {
                let _ = write!(
                    peer,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        }
    }
}

fn private_write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// A made-up board, its source, and the packet every reader and client uses.
struct World {
    dir: tempfile::TempDir,
    host: Arc<Mutex<Host>>,
    id: String,
    packet: Value,
    ended: Arc<AtomicBool>,
}

impl Drop for World {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::Release);
    }
}

impl World {
    fn new(items: usize, proof_delay: Duration) -> Self {
        Self::within(TEST_LIMIT, items, proof_delay)
    }
    /// For a test that may take this long.
    fn within(limit: Duration, items: usize, proof_delay: Duration) -> Self {
        let dir = tempfile::Builder::new().prefix("rs").tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = QuipuBackend::in_memory(GRAPH).unwrap();
        store
            .store()
            .graph_create(&vocab::ephemeral_graph(GRAPH))
            .unwrap();
        let mut id = String::new();
        for n in 0..items {
            let request = CreateReq {
                title: format!("made up {n}"),
                ..Default::default()
            };
            id = engine::create(&mut store, &ctx(), &request).unwrap().0.id;
        }
        let key = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
        let identity = Arc::new(SigningIdentity::new(key, "fixture"));
        let mut graphs = vec![GRAPH.to_string(), vocab::ephemeral_graph(GRAPH)];
        graphs.sort();
        let request = asof_share::Request {
            graphs,
            context_graphs: vec![],
            tx: None,
            expected_store_id: store.store().store_id().unwrap(),
            destination: quipu::share_scrub::ShareDestination::Outward,
        };
        let limits = Limits {
            disk_floor_bytes: 1 << 26,
            ..Limits::default()
        };
        let cut = asof_share::cut(store.store(), &request, dir.path(), &limits).unwrap();
        let records: Vec<Value> = fs::read_to_string(&cut.spool)
            .unwrap()
            .lines()
            .flat_map(|l| {
                let chunk: Value = serde_json::from_str(l).unwrap();
                chunk["records"].as_array().unwrap().clone()
            })
            .collect();
        let signature = quipu::replica_manifest::sign_manifest(&cut.manifest, &identity).unwrap();
        let manifest = serde_json::to_vec(&cut.manifest).unwrap();
        let at = |name: &str| dir.path().join(name);
        private_write(&at("manifest.json"), &manifest);
        let first =
            json!({"manifest": cut.manifest, "records": records, "manifest_signature": signature});
        private_write(
            &at("bootstrap.sse"),
            format!("event: quipu.asof\ndata: {first}\n\n").as_bytes(),
        );
        private_write(&at("token"), b"fixture-only\n");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let digest: String = ring::digest::digest(&ring::digest::SHA256, &manifest)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let packet = json!({
            "primary_url": url, "graph": GRAPH, "principal": "fixture-principal",
            "replication_credential_file": at("token"),
            "store_id": cut.manifest.source.store_id, "log_epoch": cut.manifest.source.log_epoch,
            "scope_digest": cut.manifest.scope_digest, "policy_digest": cut.manifest.policy_digest,
            "stream_key": identity.public_key_hex(),
            "manifest": at("manifest.json"), "manifest_sha256": digest,
            "bootstrap": at("bootstrap.sse"), "socket": at("read.sock"), "max_freshness_ms": 5000,
        });
        private_write(&at("read.json"), packet.to_string().as_bytes());
        let config = at("home/.config/seeds");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.toml"),
            format!(
                "[quipu]\nurl = {url:?}\nread_stream_config = {:?}\n[project]\ngraph = {GRAPH:?}\nprefix = \"sd\"\n",
                at("read.json")
            ),
        )
        .unwrap();
        let host = Arc::new(Mutex::new(Host {
            store,
            identity,
            open: vec![],
            sessions: 0,
            due: vec![],
            proof_delay,
            lag: Duration::ZERO,
        }));
        let ended = Arc::new(AtomicBool::new(false));
        let (stop, started) = (ended.clone(), Instant::now());
        let test = thread::current().name().unwrap_or("a test").to_owned();
        thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                if started.elapsed() >= limit {
                    over_limit(&test, limit);
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
        let (served, stop) = (host.clone(), ended.clone());
        thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let accepted = listener.accept();
                {
                    let mut host = served.lock().unwrap();
                    if let Ok((peer, _)) = accepted {
                        host.serve(peer);
                    }
                    host.pass();
                }
                thread::sleep(Duration::from_millis(2));
            }
        });
        Self {
            dir,
            host,
            id,
            packet,
            ended,
        }
    }
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn commit(&self, title: &str) {
        let request = UpdateReq {
            title: Some(title.into()),
            ..Default::default()
        };
        let _waiting = Waiting::new("a commit at the source");
        let mut host = self.host.lock().unwrap();
        engine::update(
            &mut host.store,
            &ctx(),
            std::slice::from_ref(&self.id),
            &request,
        )
        .unwrap();
    }
    /// A packet like the usual one, for another socket or restart image.
    fn packet(&self, name: &str, change: &[(&str, &str)]) -> PathBuf {
        let mut packet = self.packet.clone();
        for (key, file) in change {
            packet[key] = json!(self.at(file));
        }
        let path = self.at(name);
        private_write(&path, packet.to_string().as_bytes());
        path
    }
    fn sd(&self) -> Command {
        let mut sd = Command::new(env!("CARGO_BIN_EXE_sd"));
        sd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("XDG_CONFIG_HOME", self.at("home/.config"))
            .env("SEEDS_ACTOR", "fixture")
            .current_dir(self.dir.path())
            .stdin(Stdio::null());
        sd
    }
    fn reader(&self, log: &str, packet: &Path, extra: &[&str]) -> Reader {
        let log = self.at(log);
        let out = fs::File::create(&log).unwrap();
        let mut sd = self.sd();
        sd.args(["read-stream", "--config"]).arg(packet).args(extra);
        sd.stdout(Stdio::null()).stderr(out);
        let child = Running::start(&mut sd, "a reader", Some(&log));
        Reader { child, log }
    }
    fn usual(&self, log: &str, extra: &[&str]) -> Reader {
        self.reader(log, &self.at("read.json"), extra)
    }
    fn read(&self) -> Read1 {
        let start = Instant::now();
        let mut sd = self.sd();
        sd.args(["--json", "show", &self.id]);
        let out = output(&mut sd, "a client's read");
        Read1::new(start, &out)
    }
    /// Wait until a read is answered.
    fn answered(&self, by: &mut Reader) -> Read1 {
        wait("an answer", || {
            by.running();
            Some(self.read()).filter(|r| r.tx.is_some())
        })
    }
}

/// One client process: when it ran, and what it got.
#[derive(Clone, Debug)]
struct Read1 {
    start: Instant,
    end: Instant,
    code: i32,
    tx: Option<u64>,
    stderr: String,
}

impl Read1 {
    fn new(start: Instant, out: &Output) -> Self {
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let code = out.status.code().unwrap_or(-1);
        let tx = stderr
            .split_once("source tx ")
            .filter(|_| code == 0)
            .map(|(_, rest)| rest.split(',').next().unwrap().parse().unwrap());
        Self {
            start,
            end: Instant::now(),
            code,
            tx,
            stderr,
        }
    }
}

struct Reader {
    child: Running,
    log: PathBuf,
}

impl Reader {
    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap()
    }
    fn running(&mut self) {
        let ended = self.child.ended();
        assert!(ended.is_none(), "reader ended {ended:?}: {}", self.log());
    }
    fn kill(&mut self) {
        self.child.kill();
    }
    fn signal(&self, name: &str) {
        let status = Command::new("kill")
            .args([name, &self.child.id().to_string()])
            .status();
        assert!(status.unwrap().success());
    }
    /// Its exit code and what it said, once it ends by itself.
    fn ended(&mut self) -> (i32, String) {
        let status = wait("the reader to end", || self.child.ended());
        (status.code().unwrap(), self.log())
    }
    /// It must end by itself as the one that is not the owner.
    fn refused(&mut self, text: &str) {
        let (code, log) = self.ended();
        assert_eq!(code, 5, "{log}");
        for text in [text, "read.sock.lock", "nothing was changed"] {
            assert!(log.contains(text), "no {text:?} in: {log}");
        }
        assert!(!log.contains("replay_load"), "it loaded a copy: {log}");
    }
    /// The whole line with this text: a line is written in several pieces, so
    /// one without its end still lacks some.
    fn said(&mut self, text: &str) -> String {
        wait(text, || {
            self.running();
            self.log()
                .split_inclusive('\n')
                .filter_map(|l| l.strip_suffix('\n'))
                .find(|l| l.contains(text) && l.contains("source_tx="))
                .map(str::to_owned)
        })
    }
}

fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    let _waiting = Waiting::new(what);
    loop {
        if let Some(t) = ready() {
            return t;
        }
        assert!(started.elapsed() < PATIENCE, "waited too long for {what}");
        thread::sleep(Duration::from_millis(3));
    }
}

/// Connect and leave until the queue of the socket's listener is full. What has
/// left stays in the queue until the listener accepts it.
fn fill_queue(socket: &Path) -> usize {
    use std::os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    };
    // SAFETY: all zeros is a valid `sockaddr_un`.
    let mut to: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    to.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let name = socket.as_os_str().as_bytes();
    assert!(name.len() < to.sun_path.len());
    for (to, from) in to.sun_path.iter_mut().zip(name) {
        *to = *from as libc::c_char;
    }
    for queued in 0..100_000 {
        // SAFETY: plain calls on a descriptor owned here, and an address that
        // outlives them, passed with its size.
        let failed = unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
            assert!(fd >= 0);
            let fd = OwnedFd::from_raw_fd(fd);
            assert_eq!(
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK),
                0
            );
            let size = std::mem::size_of_val(&to) as libc::socklen_t;
            let done = libc::connect(fd.as_raw_fd(), std::ptr::from_ref(&to).cast(), size);
            (done != 0).then(std::io::Error::last_os_error)
        };
        if let Some(e) = failed {
            // Linux would block; macOS refuses as if nobody were there.
            let full = if cfg!(target_os = "macos") {
                std::io::ErrorKind::ConnectionRefused
            } else {
                std::io::ErrorKind::WouldBlock
            };
            assert_eq!(e.kind(), full, "after {queued}: {e}");
            return queued;
        }
    }
    panic!("the queue never fills");
}

fn field(line: &str, name: &str) -> u64 {
    let (_, rest) = line.split_once(name).unwrap();
    rest.split_whitespace().next().unwrap().parse().unwrap()
}

/// A file's inode, modification time and content; `None` when it is absent.
type Seen = Option<(u64, i64, i64, Vec<u8>)>;

/// Everything beside the socket that belongs to its owner.
fn owned(w: &World) -> Vec<Seen> {
    ["read.sock", "read.sock.lock", "read.sock.starting"]
        .iter()
        .map(|name| {
            let path = w.at(name);
            let m = fs::symlink_metadata(&path).ok()?;
            let bytes = if m.is_file() {
                fs::read(&path).unwrap()
            } else {
                vec![]
            };
            Some((m.ino(), m.mtime(), m.mtime_nsec(), bytes))
        })
        .collect()
}

#[test]
fn a_second_reader_is_refused_while_the_owner_loads_serves_or_has_its_path_moved() {
    let w = World::new(150, Duration::ZERO);
    let socket = w.at("read.sock");
    // Loading: stopped between its marker and its socket.
    let mut owner = w.usual("owner.log", &[]);
    wait("the start marker", || {
        w.at("read.sock.starting").exists().then_some(())
    });
    owner.signal("-STOP");
    let before = owned(&w);
    assert!(
        before[0].is_none() && before[1].is_some() && before[2].is_some(),
        "{before:?}"
    );
    w.usual("second.log", &[])
        .refused("another reader owns this socket");
    assert_eq!(owned(&w), before);
    let busy = w.read();
    assert_eq!(busy.code, 9, "{}", busy.stderr);
    owner.signal("-CONT");
    w.answered(&mut owner);

    // Serving.
    let before = owned(&w);
    assert!(before[0].is_some() && before[2].is_none(), "{before:?}");
    w.usual("second.log", &[])
        .refused("another reader owns this socket");
    assert_eq!(owned(&w), before);

    // The path is moved away, so it is free, but the socket is not.
    let aside = w.at("aside.sock");
    fs::rename(&socket, &aside).unwrap();
    let before = owned(&w);
    w.usual("second.log", &[])
        .refused("another reader owns this socket");
    assert_eq!(owned(&w), before);
    assert!(before[0].is_none());
    fs::rename(&aside, &socket).unwrap();
    w.answered(&mut owner);
}

#[test]
fn two_starts_at_the_same_moment_always_give_one_owner() {
    const ROUNDS: usize = 100;
    let w = World::new(1, Duration::ZERO);
    let mut first_won = 0;
    for round in 0..ROUNDS {
        let mut both = [w.usual("a.log", &[]), w.usual("b.log", &[])];
        // One ends by itself; until then neither may be missing.
        let loser = wait("one refusal", || {
            (0..2).find(|i| both[*i].child.ended().is_some())
        });
        both[loser].refused("another reader owns this socket");
        let winner = &mut both[1 - loser];
        wait("the owner to bind", || {
            winner.running();
            UnixStream::connect(w.at("read.sock")).ok()
        });
        winner.running();
        first_won += usize::from(loser == 1);
        // Killed hard with its socket left behind: the next round starts on it.
        winner.kill();
        assert!(w.at("read.sock").exists(), "round {round}");
    }
    println!("TWO_STARTS rounds={ROUNDS} one_owner={ROUNDS} first_process_won={first_won}");
}

#[test]
fn a_killed_owner_leaves_a_free_lock_and_the_next_start_works() {
    let w = World::new(3, Duration::ZERO);
    let mut old = w.usual("old.log", &[]);
    w.answered(&mut old);
    old.kill();
    let left = owned(&w);
    let refused = w.read();
    assert_eq!(refused.code, 5, "nobody starts: {}", refused.stderr);
    let mut new = w.usual("new.log", &[]);
    w.answered(&mut new);
    let now = owned(&w);
    assert_ne!(now[0], left[0], "a new socket");
    assert_eq!(now[1], left[1], "the same lock file");
    new.kill();

    // Killed while it loads: its marker names a dead process.
    let mut new = w.usual("loading.log", &[]);
    wait("the start marker", || {
        w.at("read.sock.starting").exists().then_some(())
    });
    new.kill();
    let mut new = w.usual("again.log", &[]);
    w.answered(&mut new);
    assert!(!w.at("read.sock.starting").exists());
}

#[test]
fn what_is_not_a_dead_socket_or_a_private_lock_is_never_replaced() {
    let w = World::new(1, Duration::ZERO);
    let (socket, lock) = (w.at("read.sock"), w.at("read.sock.lock"));
    fs::write(&socket, b"somebody's notes").unwrap();
    for extra in [&[][..], &["--take-over-within", "60"]] {
        let (code, log) = w.usual("file.log", extra).ended();
        assert_eq!(code, 5, "{log}");
        assert!(log.contains("not a socket of this user"), "{log}");
        assert_eq!(fs::read(&socket).unwrap(), b"somebody's notes");
    }
    fs::remove_file(&socket).unwrap();
    fs::remove_file(&lock).unwrap();

    let elsewhere = w.at("elsewhere");
    fs::write(&elsewhere, b"").unwrap();
    symlink(&elsewhere, &lock).unwrap();
    w.usual("link.log", &[])
        .refused("must be a private regular file");
    fs::remove_file(&lock).unwrap();
    fs::write(&lock, b"").unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();
    w.usual("open.log", &[])
        .refused("must be a private regular file");
    assert!(!socket.exists() && !w.at("read.sock.starting").exists());
}

/// A real reader on the path that does not hold the path's lock, as every
/// release before the lock: it was started for another path and moved here.
fn without_the_lock(w: &World) -> Reader {
    let mut old = w.reader(
        "old.log",
        &w.packet("old.json", &[("socket", "old.sock")]),
        &[],
    );
    wait("the old reader's socket", || {
        w.at("old.sock").exists().then_some(())
    });
    wait("the old reader to bind", || {
        (!w.at("old.sock.starting").exists()).then_some(())
    });
    fs::rename(w.at("old.sock"), w.at("read.sock")).unwrap();
    w.answered(&mut old);
    old
}

#[test]
fn a_reader_without_the_lock_keeps_its_socket() {
    let w = World::new(20, Duration::ZERO);
    let socket = w.at("read.sock");
    let mut old = without_the_lock(&w);
    let path = || fs::symlink_metadata(&socket).unwrap().ino();
    let before = path();

    w.usual("normal.log", &[])
        .refused("still answers on the socket");
    assert_eq!(path(), before);

    // It waits, is ready, and gives up at its limit.
    let limit = Instant::now();
    let mut waiter = w.usual("limit.log", &["--take-over-within", "8"]);
    waiter.said("ready to take over");
    w.answered(&mut old);
    let (code, log) = waiter.ended();
    assert_eq!(code, 5, "{log}");
    assert!(log.contains("not taken over within 8 s"), "{log}");
    assert!(log.contains("a reader without the lock"), "{log}");
    assert!(limit.elapsed() >= Duration::from_secs(8));
    assert_eq!(path(), before);
    assert!(
        !w.at("read.sock.starting").exists(),
        "its own marker is gone"
    );
    w.answered(&mut old);

    // It takes the path only once the old reader has ended.
    let mut waiter = w.usual("new.log", &["--take-over-within", "80"]);
    waiter.said("ready to take over");
    thread::sleep(Duration::from_millis(700));
    assert_eq!(path(), before);
    assert!(!waiter.log().contains("took over"));
    old.kill();
    waiter.said("took over");
    w.answered(&mut waiter);
}

/// Stopped and with a full queue it answers nobody, but it is not dead.
#[test]
fn a_stopped_reader_with_a_full_queue_keeps_its_socket() {
    const LIMIT: Duration = Duration::from_secs(8);
    let w = World::new(20, Duration::ZERO);
    let mut old = without_the_lock(&w);
    old.signal("-STOP");
    let queued = fill_queue(&w.at("read.sock"));
    println!("FULL_QUEUE connections={queued}");
    let path = || fs::symlink_metadata(w.at("read.sock")).unwrap().ino();
    let before = path();

    w.usual("normal.log", &[])
        .refused("still answers on the socket");
    assert_eq!(path(), before);

    // Neither blocked past its limit nor misled into taking the path.
    let started = Instant::now();
    let mut waiter = w.usual("waiter.log", &["--take-over-within", "8"]);
    waiter.said("ready to take over");
    let (code, log) = waiter.ended();
    let took = started.elapsed();
    assert_eq!(code, 5, "{log}");
    assert!(log.contains("a reader without the lock"), "{log}");
    assert!(took >= LIMIT && took < LIMIT * 2, "{took:?}: {log}");
    assert_eq!(path(), before);

    // The queue is still full: nothing above has drained or replaced it.
    assert_eq!(fill_queue(&w.at("read.sock")), 0);
    old.signal("-CONT");
    w.answered(&mut old);
    assert_eq!(path(), before);
}

/// Ready means that the old reader may end, so from then on a read is BUSY.
#[test]
fn a_waiting_reader_is_ready_only_with_a_marker_that_clients_can_read() {
    let w = World::new(20, Duration::ZERO);
    let marker = w.at("read.sock.starting");
    let mut owner = w.usual("owner.log", &[]);
    w.answered(&mut owner);

    // Not a private file: not replaced, so this reader is never ready.
    fs::write(&marker, b"{}").unwrap();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o644)).unwrap();
    let before = owned(&w);
    let (code, log) = w.usual("never.log", &["--take-over-within", "6"]).ended();
    assert_eq!(code, 5, "{log}");
    assert!(
        log.contains("a start marker of its own that clients can read"),
        "{log}"
    );
    assert!(!log.contains("ready to take over"), "{log}");
    assert_eq!(owned(&w), before);
    fs::remove_file(&marker).unwrap();

    // Half of one, left by a start that died while it wrote.
    private_write(&marker, b"{\"pid\":");
    w.host.lock().unwrap().proof_delay = Duration::from_millis(1_500);
    let mut next = w.usual("next.log", &["--take-over-within", "80"]);
    next.said("ready to take over");
    owner.kill();
    let busy = w.read();
    assert_eq!(busy.code, 9, "{}", busy.stderr);
    next.said("took over");
    w.answered(&mut next);
    assert!(!marker.exists());
}

/// The marker of a reader that still loads says BUSY only while that reader
/// lives, so a waiting one is not ready until it has put its own in place.
#[test]
fn a_waiting_reader_is_not_ready_on_the_marker_of_another_process() {
    let w = World::new(150, Duration::ZERO);
    let marker = w.at("read.sock.starting");
    let mut owner = w.usual("owner.log", &[]);
    wait("the start marker", || marker.exists().then_some(()));
    owner.signal("-STOP");
    let before = owned(&w);
    assert!(before[0].is_none() && before[2].is_some(), "{before:?}");

    // Stopped while it loads, the owner keeps its marker, up to the limit.
    let (code, log) = w.usual("never.log", &["--take-over-within", "6"]).ended();
    assert_eq!(code, 5, "{log}");
    assert!(log.contains("a start marker of its own"), "{log}");
    assert!(!log.contains("ready to take over"), "{log}");
    assert_eq!(owned(&w), before);

    // Ready once the owner has loaded and removed its marker. From then on the
    // owner may end while the waiting reader does not run.
    let mut next = w.usual("next.log", &["--take-over-within", "80"]);
    owner.signal("-CONT");
    next.said("ready to take over");
    next.signal("-STOP");
    owner.kill();
    let busy = w.read();
    assert_eq!(busy.code, 9, "{}", busy.stderr);
    next.signal("-CONT");
    next.said("took over");
    w.answered(&mut next);
    assert!(!marker.exists());
}

/// Whatever has the name of a temporary file is somebody else's.
#[test]
fn a_waiting_reader_never_removes_a_file_it_did_not_make() {
    let w = World::new(20, Duration::ZERO);
    let mut owner = w.usual("owner.log", &[]);
    w.answered(&mut owner);
    let mut next = w.usual("next.log", &["--take-over-within", "80"]);
    next.said("ready to take over");
    // The names it would use for its next markers.
    let name = |n: usize| w.at(&format!("read.sock.starting.{}.{n}.tmp", next.child.id()));
    let listener = UnixListener::bind(name(1)).unwrap();
    fs::write(name(2), b"somebody's notes").unwrap();
    let inode = |path: PathBuf| fs::symlink_metadata(path).unwrap().ino();
    let before = (inode(name(1)), inode(name(2)));
    let names = [name(1), name(2)];
    owner.kill();
    next.said("took over");
    w.answered(&mut next);
    let [one, two] = names;
    assert_eq!((inode(one.clone()), inode(two.clone())), before);
    UnixStream::connect(&one).unwrap();
    drop(listener);
    assert_eq!(fs::read(&two).unwrap(), b"somebody's notes");
    let left = fs::read_dir(w.dir.path()).unwrap();
    let left = left.filter(|e| {
        let name = e.as_ref().unwrap().file_name();
        name.to_string_lossy().ends_with(".tmp")
    });
    assert_eq!(left.count(), 2, "its own temporary files are gone");
}

#[test]
fn a_waiting_reader_that_passes_its_limit_changes_nothing() {
    let w = World::new(20, Duration::ZERO);
    let image = [("snapshot", "board.image")];
    let packet = w.packet("read.json", &image);
    let mut owner = w.reader("owner.log", &packet, &[]);
    w.answered(&mut owner);
    wait("the first image", || {
        w.at("board.image").exists().then_some(())
    });
    // What a refresh of the owner has beside the image while it runs.
    let writing = w.at(".board.image.1.2.3.tmp");
    fs::write(&writing, b"half").unwrap();
    let before = (owned(&w), fs::read(w.at("board.image")).unwrap());
    let mut waiter = w.reader("waiter.log", &packet, &["--take-over-within", "6"]);
    let ready = waiter.said("ready to take over");
    assert!(field(&ready, "source_tx=") > 0);
    assert!(waiter.log().contains("replay_load source=snapshot"));
    w.commit("while it waits");
    let (code, log) = waiter.ended();
    assert_eq!(code, 5, "{log}");
    assert!(log.contains("still waiting for the owner's lock"), "{log}");
    assert_eq!(log.matches("ready to take over").count(), 1, "{log}");
    assert_eq!((owned(&w), fs::read(w.at("board.image")).unwrap()), before);
    assert_eq!(fs::read(&writing).unwrap(), b"half");
    w.answered(&mut owner);

    // A source that never answers: it is never current, so the owner's end
    // does not make it take the socket.
    w.host.lock().unwrap().proof_delay = PATIENCE;
    let mut waiter = w.reader("stale.log", &packet, &["--take-over-within", "4"]);
    wait("the start marker", || {
        w.at("read.sock.starting").exists().then_some(())
    });
    owner.kill();
    let busy = w.read();
    assert_eq!(busy.code, 9, "{}", busy.stderr);
    let (code, log) = waiter.ended();
    assert_eq!(code, 5, "{log}");
    assert!(log.contains("nothing was changed"), "{log}");
    assert!(!log.contains("ready to take over"), "{log}");
    assert_eq!(w.read().code, 5, "nobody is starting any more");
}

#[test]
fn the_option_has_a_limit_and_excludes_the_other_modes() {
    let w = World::new(1, Duration::ZERO);
    for extra in [
        &["--take-over-within"][..],
        &["--take-over-within", "0"],
        &["--take-over-within", "86401"],
        &["--take-over-within", "9", "--check"],
        &["--take-over-within", "9", "--status"],
        &["--take-over-within", "9", "--write-snapshot", "/s/i"],
    ] {
        let (code, log) = w.usual("usage.log", extra).ended();
        assert_eq!(code, 2, "{extra:?}: {log}");
    }
    assert!(!w.at("read.sock.lock").exists());
}

/// A process that runs `script` in the world's directory, as a reader would:
/// its stderr is the log.
fn scripted(w: &World, script: &str) -> Reader {
    let log = w.at("script.log");
    let mut sh = Command::new("/bin/sh");
    sh.args(["-c", script]).current_dir(w.dir.path());
    sh.stdin(Stdio::null()).stdout(Stdio::null());
    sh.stderr(fs::File::create(&log).unwrap());
    let child = Running::start(&mut sh, "a script", Some(&log));
    Reader { child, log }
}

#[test]
fn a_line_that_is_only_half_written_is_not_read_yet() {
    let w = World::new(1, Duration::ZERO);
    let mut reader = scripted(
        &w,
        "printf 'x: took over: source_tx=7' >&2; sleep 0.3; printf ' vacant_ms=1' >&2; \
         sleep 0.3; printf '2\\n' >&2; exec sleep 60",
    );
    let line = reader.said("took over");
    assert_eq!(line, "x: took over: source_tx=7 vacant_ms=12");
    assert_eq!(field(&line, "vacant_ms="), 12);
}

/// As when a reader that another thread started has inherited the other end.
#[test]
fn a_command_has_ended_even_while_another_process_holds_its_output() {
    let w = World::new(1, Duration::ZERO);
    let held = w.at("held");
    fs::write(&held, b"").unwrap();
    let mut sh = Command::new("/bin/sh");
    sh.current_dir(w.dir.path()).args([
        "-c",
        "(while [ -e held ]; do sleep 0.1; done) & echo out; echo err >&2; exit 3",
    ]);
    let got = output(&mut sh, "a command with a child of its own");
    assert!(held.exists(), "the other process still has the output");
    assert_eq!(got.status.code(), Some(3));
    assert_eq!(
        (&got.stdout[..], &got.stderr[..]),
        (&b"out\n"[..], &b"err\n"[..])
    );
    fs::remove_file(&held).unwrap();
}

const STUCK: &str = "SEEDS_TEST_STUCK";

/// Does nothing unless the next test runs it.
#[test]
#[ignore = "run by a_stuck_test_says_what_it_waits_for_and_ends_its_processes"]
fn stuck_on_purpose() {
    if std::env::var_os(STUCK).is_none() {
        return;
    }
    let w = World::within(Duration::from_secs(10), 1, Duration::ZERO);
    let mut reader = w.usual("reader.log", &[]);
    w.answered(&mut reader);
    println!("SOCKET {}", w.at("read.sock").display());
    let _waiting = Waiting::new("something that never comes");
    loop {
        thread::park();
    }
}

#[test]
fn a_stuck_test_says_what_it_waits_for_and_ends_its_processes() {
    let w = World::new(1, Duration::ZERO);
    let mut stuck = Command::new(std::env::current_exe().unwrap());
    stuck
        .args(["--ignored", "--exact", "stuck_on_purpose", "--nocapture"])
        .env(STUCK, "1")
        // What it cannot clean up goes with this test's directory.
        .env("TMPDIR", w.dir.path());
    let got = output(&mut stuck, "the stuck test");
    let stdout = String::from_utf8_lossy(&got.stdout);
    let stderr = String::from_utf8_lossy(&got.stderr);
    assert_eq!(got.status.code(), Some(OVER_LIMIT), "{stdout}{stderr}");
    for text in [
        "OVER LIMIT: stuck_on_purpose still ran after 10s",
        "stuck_on_purpose waits for something that never comes",
        ": a reader\n    sd read-stream: replay_load",
    ] {
        assert!(stderr.contains(text), "no {text:?} in: {stderr}");
    }
    let (_, socket) = stdout.split_once("SOCKET ").unwrap();
    let socket = Path::new(socket.lines().next().unwrap());
    assert!(socket.exists());
    wait("its reader to be gone", || {
        UnixStream::connect(socket).is_err().then_some(())
    });
}

/// Each reader takes over from the one before it, under 16 clients (`sd`
/// processes) and a commit every 0.5 s. `SEEDS_HANDOVERS` sets how many, and
/// `SEEDS_PROOF_DELAY_MS` how long the source takes to answer a challenge.
#[test]
fn a_handover_under_load_never_goes_back_and_its_gap_is_short() {
    let number =
        |name: &str, default: u64| std::env::var(name).map_or(default, |v| v.parse().unwrap());
    let handovers = number("SEEDS_HANDOVERS", 5);
    let delay = number("SEEDS_PROOF_DELAY_MS", 200);
    let limit = TEST_LIMIT.max(Duration::from_secs(20 * handovers));
    let w = World::within(limit, 200, Duration::from_millis(delay));
    w.host.lock().unwrap().lag = Duration::from_millis(1_200);
    let mut serving = w.usual("reader-0.log", &[]);
    w.answered(&mut serving);
    let load = field(&serving.said("replay_load"), "ms=");
    let stop = AtomicBool::new(false);
    let reads = Mutex::new(Vec::<Read1>::new());
    // When the old reader was killed and when the new one said it took over.
    let mut switches = Vec::new();
    thread::scope(|s| {
        // A failed assertion must end the other threads too.
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _stop = Stop(&stop);
        for _ in 0..16 {
            s.spawn(|| {
                while !stop.load(Ordering::Acquire) {
                    let read = w.read();
                    reads.lock().unwrap().push(read);
                    thread::sleep(Duration::from_millis(20));
                }
            });
        }
        s.spawn(|| {
            for n in 0.. {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                w.commit(&format!("commit {n}"));
                thread::sleep(Duration::from_millis(500));
            }
        });
        for n in 1..=handovers {
            let mut next = w.usual(&format!("reader-{n}.log"), &["--take-over-within", "80"]);
            next.said("ready to take over");
            thread::sleep(Duration::from_millis(300));
            let killed = Instant::now();
            serving.kill();
            let line = next.said("took over");
            switches.push((killed, Instant::now(), field(&line, "vacant_ms=")));
            wait("a read of the new reader", || {
                let reads = reads.lock().unwrap();
                reads
                    .iter()
                    .any(|r| r.tx.is_some() && r.start > killed)
                    .then_some(())
            });
            serving = next;
        }
    });
    let mut reads = reads.into_inner().unwrap();
    reads.sort_by_key(|r| r.end);

    // No answer from an older transaction after a newer one was complete.
    let good: Vec<_> = reads.iter().filter(|r| r.tx.is_some()).collect();
    for r in &good {
        let newest = good
            .iter()
            .take_while(|o| o.end <= r.start)
            .map(|o| o.tx)
            .max();
        assert!(newest.flatten() <= r.tx, "went back from {newest:?}: {r:?}");
    }
    let (mut busy, mut other) = (0, 0);
    for r in reads.iter().filter(|r| r.tx.is_none()) {
        assert!(r.stderr.contains("push read"), "no error text: {r:?}");
        if r.code == 9 {
            busy += 1;
        } else {
            other += 1;
            let after = |k: &Instant| r.end.checked_duration_since(*k);
            let since = switches.iter().filter_map(|(k, ..)| after(k)).min();
            println!(
                "OTHER ended {since:?} after a kill: {}",
                r.stderr.trim().replace('\n', " | ")
            );
        }
        // Between the two readers the answer is BUSY and nothing else.
        for (killed, _, vacant) in &switches {
            if r.start > *killed && r.end < *killed + Duration::from_millis(*vacant) {
                assert_eq!(r.code, 9, "{r:?}");
            }
        }
    }
    // From the kill to the first complete answer of a read made after it.
    let mut gaps: Vec<u128> = switches
        .iter()
        .map(|(killed, ..)| {
            let first = good.iter().find(|r| r.start > *killed).unwrap();
            (first.end - *killed).as_millis()
        })
        .collect();
    gaps.sort_unstable();
    let p95 = gaps[(gaps.len() * 95).div_ceil(100) - 1];
    println!(
        "HANDOVER runs={handovers} proof_delay_ms={delay} load_ms={load} gap_ms p50={} p95={p95} max={} reads={} answered={} busy={busy} other_refused={other}",
        gaps[gaps.len() / 2],
        gaps[gaps.len() - 1],
        reads.len(),
        good.len(),
    );
    assert!(good.len() > 16 && busy > 0, "the clients saw the handover");
    // Generous for a shared CI host; the figures are printed above.
    assert!(p95 < 10_000, "gaps {gaps:?}");
}
