//! One resident shared-applier consumer; short-lived CLI reads use private IPC.
//! Operator admission/bootstrap is explicit. There is no polling read fallback.
use super::{
    cli::{Cli, Command},
    config::{Location, Resolved},
    stream_projection::{Moved, SourceKind, StreamBoard},
    Outcome,
};
use crate::{
    backend::{Claims, Ctx},
    error::{ErrorKind, Result, SdError},
    projection::{AppliedProgress, SourceBinding},
    quipu_backend::QuipuBackend,
};
use clap::Parser;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixDatagram, UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};

pub(super) mod debug_phases;
mod freshness_metrics;
mod lanes;
mod ownership;
mod pauses;
mod query_scope;
mod query_terms;
mod refusals;
pub(super) use refusals::result_reason;
mod snapshot;
mod spans;
mod starting;
mod transport;
mod typed_side;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryArgs {
    query: String,
}

const MAX_REQUEST: usize = 64 * 1024;
const MAX_REPLY: usize = 16 * 1024 * 1024;
const MAX_FRESH_MS: u64 = 5000;
const IO_TIMEOUT_MS: u64 = 2_000;
const IO_TIMEOUT: Duration = Duration::from_millis(IO_TIMEOUT_MS);
/// A projection query's engine deadline on the reader (query_scope).
pub(super) const QUERY_DEADLINE_MS: u64 = 1_000;
/// Headroom a read needs inside the freshness cap when it starts. The reader
/// charges render time to the bound and the client charges its whole round
/// trip again, so a deadline-length query costs it twice, plus IPC margin
/// (aegis-ygz: a 0.84 s owner-plate read was refused in ~20% of cycles).
const READ_HEADROOM_MS: u64 = 2 * QUERY_DEADLINE_MS + 500;
/// Measured delivery of a proof on the stream when the source is not
/// bursting (~800 ms measured in production, 2026-11-26).
const PROOF_DELIVERY_MS: u64 = 800;
/// Reads parked at once; past this a read is answered without waiting. At the
/// observed 4.5 reads/s a 5 s park holds ~23, so this leaves headroom.
const MAX_PARKED: usize = 64;
/// Parked reads answered in one pass before the loop goes back to applying
/// frames. Without a shared replica renders run on the apply loop, so releasing
/// all 64 at once could stall apply for up to 64 query deadlines.
const RELEASE_PER_PASS: usize = 8;
/// Render time one pass may spend on released reads; past it the rest wait
/// for the next pass, after its frames. At least one read goes per pass.
const RELEASE_BUDGET: Duration = Duration::from_millis(QUERY_DEADLINE_MS / 4);
/// How long the client waits for its reply: the park deadline, then a render
/// and the IPC write within the ordinary IO timeout.
fn reply_timeout(park_ms: u64) -> Duration {
    Duration::from_millis(park_ms.saturating_add(IO_TIMEOUT_MS))
}
const _: () = assert!(READ_HEADROOM_MS < MAX_FRESH_MS);

fn unknown(reason: &str) -> SdError {
    SdError::refused(format!(
        "push read UNKNOWN: {reason}; no primary polling fallback"
    ))
}
/// Longest refusal reason relayed across the IPC boundary.
const MAX_REASON: usize = 300;
/// One bounded line of a reader refusal. The reader and its consumer share one
/// private UID socket, and every reader refusal is a fixed protocol/budget
/// string, so the reason is safe to relay. Erasing it made a freshness-budget
/// refusal indistinguishable from a broken binding (aegis-ygz).
fn refusal_reason(message: &str) -> String {
    let line: String = message
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MAX_REASON) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}
/// The consumer's error for a reader that refused: its own reason when it
/// sent one in protocol form, otherwise the reason wrapped as UNKNOWN.
fn relayed_refusal(reason: &str) -> SdError {
    let reason = refusal_reason(reason);
    if reason.starts_with("push read UNKNOWN") {
        SdError::refused(reason)
    } else {
        unknown(&format!("reader refused: {reason}"))
    }
}
fn io<T>(result: std::io::Result<T>) -> Result<T> {
    result.map_err(|_| unknown("local transport or pinned input unavailable"))
}
fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| unknown("invalid bounded protocol input"))
}
fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| unknown("protocol encoding failed"))
}
fn uid() -> u32 {
    // SAFETY: getter only; no identity or privilege operation.
    unsafe { libc::geteuid() }
}
/// Largest bootstrap a source can produce: the server's as-of cut spool quota
/// (quipu `/share/asof`, 8 GiB). The bootstrap is streamed frame by frame, so
/// this bounds disk input, not memory; each line keeps `MAX_FRAME_BYTES`.
const MAX_BOOTSTRAP: u64 = 8 * 1024 * 1024 * 1024;

/// Open a regular file owned by this UID with no group/other bits, refusing
/// links, FIFOs and anything longer than `limit`. Returns the file and length.
fn private_open(path: &Path, limit: u64) -> Result<(fs::File, u64)> {
    let file = io(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path))?;
    let meta = io(file.metadata())?;
    if !meta.is_file() || meta.uid() != uid() || meta.mode() & 0o077 != 0 || meta.len() > limit {
        return Err(unknown(
            "input must be bounded, private and owned by this UID",
        ));
    }
    Ok((file, meta.len()))
}
fn private_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let (file, _) = private_open(path, limit)?;
    let mut bytes = Vec::new();
    io(file.take(limit + 1).read_to_end(&mut bytes))?;
    if bytes.len() as u64 > limit {
        return Err(unknown("input grew beyond its bound"));
    }
    Ok(bytes)
}
fn socket_parent(path: &Path) -> Result<()> {
    private_parent(path, "socket")
}
fn private_parent(path: &Path, what: &str) -> Result<()> {
    if !path.is_absolute() {
        return Err(unknown(&format!("absolute local {what} required")));
    }
    // Name which pinned input is unavailable: an operator could not
    // tell a missing snapshot directory from a missing socket directory. `what`
    // is a fixed label; no path or OS text crosses this boundary. The prefix
    // keeps the refusal class (transport_unavailable).
    let meta = fs::symlink_metadata(
        path.parent()
            .ok_or_else(|| unknown(&format!("{what} parent missing")))?,
    )
    .map_err(|_| {
        unknown(&format!(
            "local transport or pinned input unavailable: {what} parent"
        ))
    })?;
    if !meta.is_dir() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(unknown(&format!(
            "{what} parent must be private to this UID"
        )));
    }
    Ok(())
}

/// An operator-supplied packet, never discovered from a stream response.
/// Contains no secret. Manifest hash and signing public key are trust inputs.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub primary_url: String,
    pub graph: String,
    pub principal: String,
    pub replication_credential_file: PathBuf,
    pub store_id: String,
    pub log_epoch: String,
    pub scope_digest: String,
    pub policy_digest: String,
    pub stream_key: String,
    pub manifest: PathBuf,
    pub manifest_sha256: String,
    pub bootstrap: PathBuf,
    pub socket: PathBuf,
    pub max_freshness_ms: u64,
    /// Private file the reader keeps its committed replica image in, so a
    /// restart resumes it instead of replaying the bootstrap (snapshot.rs).
    /// Absent: every start replays the pinned bootstrap.
    #[serde(default)]
    pub snapshot: Option<PathBuf>,
    /// `store_id` and `log_epoch` are those of a routed graph-set owner, and
    /// the stream resumes with `owner_cursor`. Absent: the server's own store.
    #[serde(default)]
    pub graph_set_owner: bool,
}
impl Config {
    pub fn load(path: &Path, cfg: &Resolved) -> Result<Self> {
        let c = Self::load_offline(path, cfg)?;
        socket_parent(&c.socket)?;
        if let Some(snapshot) = &c.snapshot {
            private_parent(snapshot, "snapshot")?;
        }
        Ok(c)
    }
    /// The packet as `--write-snapshot` needs it: every pin checked, but the
    /// socket and active snapshot directories are not, because the offline
    /// write reads neither. It only compares their paths with the staged one,
    /// and a staged path can never share a directory that does not exist.
    pub fn load_offline(path: &Path, cfg: &Resolved) -> Result<Self> {
        let c: Self = decode(&private_file(path, MAX_REQUEST as u64)?)?;
        if cfg.location != Location::Url(c.primary_url.clone())
            || cfg.graph() != c.graph
            || c.principal.is_empty()
            || c.principal.len() > 128
            || [&c.store_id, &c.log_epoch, &c.scope_digest, &c.policy_digest]
                .iter()
                .any(|s| s.is_empty())
            || !(1..=MAX_FRESH_MS).contains(&c.max_freshness_ms)
            || c.stream_key.len() != 64
            || !c.stream_key.bytes().all(|b| b.is_ascii_hexdigit())
            || c.manifest_sha256.len() != 64
            || !c.manifest_sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || !c.replication_credential_file.is_absolute()
            || !c.manifest.is_absolute()
            || !c.bootstrap.is_absolute()
        {
            return Err(unknown(
                "authoritative URL/graph or operator binding mismatch",
            ));
        }
        if !c.socket.is_absolute() {
            return Err(unknown("absolute local socket required"));
        }
        if c.snapshot.as_ref().is_some_and(|s| !s.is_absolute()) {
            return Err(unknown("absolute local snapshot required"));
        }
        Ok(c)
    }
    fn binding(&self) -> SourceBinding {
        SourceBinding {
            store_id: self.store_id.clone(),
            log_epoch: self.log_epoch.clone(),
            scope_digest: self.scope_digest.clone(),
            policy_digest: self.policy_digest.clone(),
        }
    }
    fn source_kind(&self) -> SourceKind {
        if self.graph_set_owner {
            SourceKind::Owner
        } else {
            SourceKind::Store
        }
    }
    fn bootstrap(&self) -> Result<StreamBoard> {
        self.bootstrap_bounded(MAX_BOOTSTRAP)
    }
    fn bootstrap_bounded(&self, ceiling: u64) -> Result<StreamBoard> {
        self.bootstrap_at(ceiling, false)
    }
    /// Replay the pinned cut. `shared`: into a replica the render threads can
    /// read too, which [`StreamBoard::views`] then has or has not.
    fn bootstrap_at(&self, ceiling: u64, shared: bool) -> Result<StreamBoard> {
        if shared {
            if let Some(board) = self.bootstrap_shared(ceiling)? {
                return Ok(board);
            }
        }
        let (manifest, file, len) = self.pinned_cut(ceiling)?;
        let mut board = StreamBoard::empty_of(
            self.source_kind(),
            &self.graph,
            manifest,
            &self.binding(),
            &self.stream_key,
        )?;
        replay(&mut board, file, len)?;
        Ok(board)
    }
    /// `None` when there is no room for a shared replica, or when it cannot be
    /// written to its end: nothing of it is left then. A cut that is refused is
    /// an error, because it would be refused anywhere.
    fn bootstrap_shared(&self, ceiling: u64) -> Result<Option<StreamBoard>> {
        let (manifest, file, len) = self.pinned_cut(ceiling)?;
        let (binding, graph, key) = (self.binding(), &self.graph, &self.stream_key);
        let db = len.saturating_mul(REPLICA_PER_CUT);
        let failed = |e: &SdError| {
            eprintln!(
                "sd read-stream: the shared in-memory replica was not built, replaying the \
                 bootstrap into this process's own memory: {}",
                refusal_reason(&e.message)
            );
        };
        let empty =
            StreamBoard::empty_shared(db, self.source_kind(), graph, manifest, &binding, key);
        let mut board = match empty {
            Ok(Some(board)) => board,
            Ok(None) => return Ok(None),
            Err(e) => {
                failed(&e);
                return Ok(None);
            }
        };
        if let Err(e) = replay(&mut board, file, len) {
            if board.broken().is_none() {
                return Err(e);
            }
            failed(&e);
            return Ok(None);
        }
        match board.share(graph, &binding, key) {
            Ok(board) => Ok(Some(board)),
            Err(e) => {
                failed(&e);
                Ok(None)
            }
        }
    }
    /// The pinned manifest, and the cut with its length.
    fn pinned_cut(&self, ceiling: u64) -> Result<(quipu::asof_share::Manifest, fs::File, u64)> {
        let bytes = private_file(&self.manifest, 1024 * 1024)?;
        if super::attest::sha256_hex(&bytes) != self.manifest_sha256 {
            return Err(unknown("bootstrap manifest differs from its operator pin"));
        }
        let manifest = decode(&bytes)?;
        // Bounded regular input only; no network cut, symlink, FIFO or import.
        // Streamed: a full-board cut (~2.1M facts, ~0.8 GB measured) is far
        // larger than any in-memory read budget, and Frames bounds every line.
        let (file, len) = private_open(&self.bootstrap, ceiling)?;
        Ok((manifest, file, len))
    }
}

/// How many times larger than its cut a replica is. A full-board cut of about
/// 0.8 GB made one of about 4 GB.
const REPLICA_PER_CUT: u64 = 5;

/// Apply a whole bootstrap cut of `len` bytes to an empty board.
fn replay(board: &mut StreamBoard, file: fs::File, len: u64) -> Result<()> {
    let mut frames = Frames::new(BufReader::new(file.take(len + 1)));
    while let Some((event, data)) = frames.next_frame()? {
        // A refused bootstrap frame dooms the cut; name the applier's reason
        // instead of the later generic "incomplete".
        if let quipu::applier::Outcome::Refused { reason } = board.apply_frame(&event, &data, 0)? {
            return Err(SdError::refused(format!(
                "push read UNKNOWN: bootstrap refused: {reason}; no primary polling fallback"
            )));
        }
    }
    // Exactly the bytes measured at open: a file that grew or shrank while
    // it was read is not the cut the operator pinned.
    if frames.reader.get_ref().limit() != 1 {
        return Err(unknown("bootstrap changed while it was read"));
    }
    board.stream_request()?; // incomplete/aborted bootstrap is never empty success
    Ok(())
}

/// Only these existing board operations can cross IPC. No raw shell/argv or SQL.
pub fn eligible(command: &Command) -> bool {
    matches!(
        command,
        Command::List(_) | Command::Ready(_) | Command::Blocked(_) | Command::Show(_)
    )
}
/// A bounded closed-inclusive list (`sd list --all`, `--status closed`) is
/// served by the primary, not the reader (aegis-az3d.2). The reader renders
/// it in more than the client's IO timeout on a production board (every one
/// refused 'local transport or pinned input unavailable'), and every `show`
/// and `list` behind it would wait for that render.
/// An unbounded page (`--limit 0`) stays on the reader and is refused there.
pub fn primary_scope(command: &Command) -> bool {
    match command {
        // The board replica deliberately excludes the operations log.
        Command::Show(a) => a.operations_log,
        Command::List(a) => {
            let closed = a.all
                || a.status.as_deref().is_some_and(|s| {
                    s.split(',')
                        .any(|x| x.trim().eq_ignore_ascii_case("closed"))
                });
            closed && a.limit != Some(0)
        }
        _ => false,
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    primary_url: String,
    graph: String,
    principal: String,
    command: String,
    args: Value,
    json: bool,
    format: Option<String>,
    actor: String,
    now: String,
    max_ms: u64,
    /// The caller's freshness wait when it is not the reader's default; an
    /// older reader never sees the field (aegis-az3d.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    park_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    debug_phases: bool,
    /// The client's typed Directive side-read for a default-ordered ready.
    /// Absent is typed UNKNOWN. An older reader refuses the field, and the
    /// client then resends without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    typed_directive: Option<typed_side::Typed>,
    #[serde(skip)]
    diagnostic: Option<debug_phases::Pending>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    version: u32,
    primary_url: String,
    graph: String,
    principal: String,
    store_id: String,
    log_epoch: String,
    scope_digest: String,
    policy_digest: String,
    source_tx: u64,
    local_tx: u64,
    bound_ms: u64,
    /// Time the reader held a parked request, accept to reply (parked plus
    /// render). The client charges only the rest of its round trip on top of
    /// `bound_ms`, which covers the render for parked replies. An unparked
    /// reply reports its bound at render start and omits this field, so an
    /// older client still decodes it; an older reader sends none.
    /// 0 charges the whole round trip, as before (aegis-az3d.2).
    #[serde(default, skip_serializing_if = "is_zero")]
    held_ms: u64,
    result: Outcome,
}
#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if signature
fn is_zero(n: &u64) -> bool {
    *n == 0
}
fn send<T: Serialize>(stream: &mut UnixStream, value: &T, limit: usize) -> Result<()> {
    let data = encode(value)?;
    if data.len() > limit {
        return Err(unknown("IPC output exceeds its bound"));
    }
    io(stream.write_all(&(data.len() as u32).to_be_bytes()))?;
    io(stream.write_all(&data))
}
fn receive<T: serde::de::DeserializeOwned>(stream: &mut UnixStream, limit: usize) -> Result<T> {
    let mut header = [0; 4];
    io(stream.read_exact(&mut header))?;
    let count = u32::from_be_bytes(header) as usize;
    if count == 0 || count > limit {
        return Err(unknown("IPC frame exceeds its bound"));
    }
    let mut bytes = vec![0; count];
    io(stream.read_exact(&mut bytes))?;
    decode(&bytes)
}
fn timeout(stream: &UnixStream) -> Result<()> {
    // Darwin inherits O_NONBLOCK from the polling listener; timeouts alone
    // do not clear it. Each accepted IPC connection reads bounded frames.
    io(stream.set_nonblocking(false))?;
    io(stream.set_read_timeout(Some(IO_TIMEOUT)))?;
    io(stream.set_write_timeout(Some(IO_TIMEOUT)))
}

pub fn read(cli: &Cli, cfg: &Resolved, ctx: &Ctx, path: &Path) -> Result<Outcome> {
    read_diagnostic(
        cli,
        cfg,
        ctx,
        path,
        std::env::var_os("SEEDS_DEBUG_PHASES").as_deref() == Some(std::ffi::OsStr::new("1")),
    )
}

fn read_diagnostic(
    cli: &Cli,
    cfg: &Resolved,
    ctx: &Ctx,
    path: &Path,
    enabled: bool,
) -> Result<Outcome> {
    let mut diagnostic = debug_phases::Client::new(enabled);
    let c = Config::load(path, cfg)?;
    let mut version = 1;
    let args = match &cli.command {
        Command::List(a) => serde_json::to_value(a),
        Command::Ready(a) => serde_json::to_value(a),
        Command::Show(a) => serde_json::to_value(a),
        Command::Blocked(a) => serde_json::to_value(a),
        Command::ReadStreamQuery => {
            let mut bytes = Vec::new();
            io(std::io::stdin().take(60 * 1024 + 1).read_to_end(&mut bytes))?;
            if bytes.len() > 60 * 1024 {
                return Err(unknown("query input exceeds budget"));
            }
            let args = query_terms::parse(&bytes)?;
            version = args.version();
            serde_json::to_value(args)
        }
        _ => return Err(unknown("operation is not a board read")),
    }
    .map_err(|_| unknown("read argument encoding failed"))?;
    // No socket yet, or a socket nobody listens on: BUSY while the reader
    // announces its start, otherwise the UNKNOWN it always was.
    let named = || starting::reach(&c.socket, || fs::symlink_metadata(&c.socket));
    let ours = |m: &fs::Metadata| m.file_type().is_socket() && m.uid() == uid();
    let mut meta = named()?;
    if ours(&meta) && meta.mode() & 0o077 != 0 {
        // A reader that is starting binds its socket, then makes it private.
        if let Some(busy) = starting::busy(&c.socket, SystemTime::now()) {
            return Err(busy);
        }
        meta = named()?;
    }
    if !ours(&meta) || meta.mode() & 0o077 != 0 {
        return Err(unknown("socket is not private to its admitted UID"));
    }
    // Only a valid, bound reply above the client freshness cap is retried.
    // Reuse decoded arguments (including stdin queries), never poll the
    // primary for board state. The one primary read is the bounded, cached
    // typed Directive side-read (typed_side), and only for a default ready.
    let mut typed = typed_side::wanted(cli)
        .then(|| typed_side::load(cfg, &c))
        .flatten();
    let mut warnings = Vec::new();
    let mut attempt = 0;
    loop {
        let started = Instant::now();
        let mut span = spans::Client::new(cli.command.name(), started);
        diagnostic.connecting();
        let mut stream = starting::reach(&c.socket, || UnixStream::connect(&c.socket))?;
        span.connected();
        let exchange = (|| {
            timeout(&stream)?;
            io(stream.set_read_timeout(Some(reply_timeout(cfg.read_park_ms))))?;
            send(
                &mut stream,
                &Request {
                    version,
                    primary_url: c.primary_url.clone(),
                    graph: c.graph.clone(),
                    principal: c.principal.clone(),
                    command: cli.command.name().into(),
                    args: args.clone(),
                    json: cli.json,
                    format: cli.format.clone(),
                    actor: ctx.actor.clone(),
                    now: ctx.now.clone(),
                    max_ms: c.max_freshness_ms,
                    debug_phases: enabled,
                    diagnostic: None,
                    park_ms: (cfg.read_park_ms != super::config::DEFAULT_READ_PARK_MS)
                        .then_some(cfg.read_park_ms),
                    typed_directive: typed.clone(),
                },
                MAX_REQUEST,
            )?;
            let reply: std::result::Result<Reply, String> = if enabled {
                let _: () = receive(&mut stream, MAX_REPLY)?;
                diagnostic.reached();
                let _: () = receive(&mut stream, MAX_REPLY)?;
                let transport = Instant::now();
                let packet: debug_phases::Packet = receive(&mut stream, MAX_REPLY)?;
                diagnostic.reply(packet.phases, transport.elapsed());
                packet.result
            } else {
                receive(&mut stream, MAX_REPLY)?
            };
            Ok(reply)
        })();
        // The reader may have ended with this read in its queue or its hands.
        let reply = exchange.map_err(|e| starting::cut(&c.socket, e))?;
        span.replied();
        let proof_started = enabled.then(Instant::now);
        let mut over_cap = false;
        let result = (|| {
            let mut reply = reply.map_err(|reason| relayed_refusal(&reason))?;
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            if !binds(&reply, &c, version, elapsed) {
                return Err(unknown("IPC binding or end-to-end freshness mismatch"));
            }
            if version == 2 {
                query_terms::validate(&reply.result.stdout)?;
            }
            let end_to_end = end_to_end_ms(reply.bound_ms, reply.held_ms, elapsed);
            if end_to_end > c.max_freshness_ms {
                over_cap = true;
                warnings.push(format!(
                "sd: WARNING: end-to-end freshness {end_to_end} ms exceeds {} ms (reader bound {} ms, \
             waited {} ms, source tx {}, local tx {}); {}",
                c.max_freshness_ms, reply.bound_ms, reply.held_ms, reply.source_tx, reply.local_tx,
                if attempt == 0 { "retrying once through the admitted reader" }
                else { "bounded retry exhausted; returning measured read" }
            ));
            }
            let notice = format!(
                "sd: push read source tx {}, local tx {}, freshness bound <= {} ms",
                reply.source_tx, reply.local_tx, end_to_end
            );
            if !reply.result.stderr.is_empty() {
                reply.result.stderr.push('\n');
            }
            reply.result.stderr.push_str(&notice);
            Ok(reply.result)
        })();
        if let Some(started) = proof_started {
            diagnostic.proof(started.elapsed());
        }
        if result.is_ok() {
            span.succeeded();
        }
        // An older reader refuses the unknown typed field as invalid input.
        // Resend once without it: typed is then UNKNOWN and the page partial.
        if typed.is_some()
            && result
                .as_ref()
                .is_err_and(|e| e.message.contains("invalid bounded protocol input"))
        {
            typed = None;
            continue;
        }
        let mut result = result?;
        if over_cap && attempt == 0 {
            attempt += 1;
            continue;
        }
        diagnostic.succeeded();
        for warning in &warnings {
            result.stderr.push('\n');
            result.stderr.push_str(warning);
        }
        return Ok(result);
    }
}

/// A reply belongs to this admitted binding and its held time fits the round trip.
fn binds(reply: &Reply, c: &Config, version: u32, elapsed: u64) -> bool {
    reply.version == version
        && reply.primary_url == c.primary_url
        && reply.graph == c.graph
        && reply.principal == c.principal
        && reply.store_id == c.store_id
        && reply.log_epoch == c.log_epoch
        && reply.scope_digest == c.scope_digest
        && reply.policy_digest == c.policy_digest
        // Two processes' millisecond truncations may each lose up to 1 ms.
        && reply.held_ms <= elapsed.saturating_add(2)
}

/// The answer's staleness when the client has it: the reader's bound at its
/// reported cut plus the part of the round trip the reader did not hold.
/// Unparked replies report the pre-render bound; parked replies include render.
/// Time a read spent parked is not staleness of the cut it was given.
fn end_to_end_ms(bound_ms: u64, held_ms: u64, elapsed: u64) -> u64 {
    bound_ms.saturating_add(elapsed.saturating_sub(held_ms))
}

/// A board one read is rendered on: the applier's own, on the loop's thread, or
/// a lane's view of the same replica. Both answer from one committed state and
/// under a proof that state holds.
trait Board {
    /// Render under a proof no older than `max_ms`, and say which state it was
    /// and the proof's age. `typed` belongs to this read only.
    fn render<T>(
        &mut self,
        now: u64,
        max_ms: u64,
        typed: Option<(std::collections::BTreeSet<String>, u64)>,
        render: impl FnOnce(&QuipuBackend, u64) -> Result<T>,
    ) -> Result<(T, AppliedProgress, u64)>;
    fn phases(&mut self, enabled: bool);
    /// Discard every proof.
    fn discontinuity(&mut self);
    fn bound(&self, now: u64) -> Option<u64>;
    fn lag_line(&self, now: u64) -> String;
    /// When the proof in use was sent and received; `None`: the latest one.
    fn proof(&self) -> Option<(u64, u64)> {
        None
    }
    /// The proof was withdrawn after this read took it.
    fn withdrawn(&self) -> bool {
        false
    }
}

impl Board for StreamBoard {
    fn render<T>(
        &mut self,
        now: u64,
        max_ms: u64,
        typed: Option<(std::collections::BTreeSet<String>, u64)>,
        render: impl FnOnce(&QuipuBackend, u64) -> Result<T>,
    ) -> Result<(T, AppliedProgress, u64)> {
        // `&mut self` is the proof here: the applier cannot write during it.
        self.read(now, max_ms, |backend, local_tx| {
            backend.set_typed_directive(typed);
            let result = render(backend, local_tx);
            // The backend outlives this request: never let one client's typed
            // links answer another's read.
            backend.set_typed_directive(None);
            result
        })
    }
    fn phases(&mut self, enabled: bool) {
        self.debug_phases(enabled);
    }
    fn discontinuity(&mut self) {
        self.clock_discontinuity();
    }
    fn bound(&self, now: u64) -> Option<u64> {
        self.staleness_bound(now)
    }
    fn lag_line(&self, now: u64) -> String {
        self.lag(now)
    }
}

fn render(
    board: &mut impl Board,
    c: &Config,
    cfg: &Resolved,
    request: Request,
    now: u64,
) -> Result<Reply> {
    if !(request.version == 1 || (request.version == 2 && request.command == "read-stream-query"))
        || request.primary_url != c.primary_url
        || request.graph != c.graph
        || request.principal != c.principal
        || request.max_ms == 0
        || request.max_ms > c.max_freshness_ms
        || request.actor.len() > 2048
        || request.now.len() > 64
    {
        return Err(unknown("read request differs from admitted binding"));
    }
    if request.command == "read-stream-query" {
        let args = query_terms::parse(&encode(&request.args)?)?;
        if request.version != args.version() {
            return Err(unknown("projection query version mismatch"));
        }
        let (value, p, bound) = board.render(now, request.max_ms, None, |backend, tx| {
            #[cfg(test)]
            hold::during(c, &request.command);
            args.render(backend, &c.graph, tx)
        })?;
        return Ok(Reply {
            version: request.version,
            primary_url: c.primary_url.clone(),
            graph: c.graph.clone(),
            principal: c.principal.clone(),
            store_id: p.source.store_id,
            log_epoch: p.source.log_epoch,
            scope_digest: p.source.scope_digest,
            policy_digest: p.source.policy_digest,
            source_tx: p.source_tx,
            local_tx: p.local_tx,
            bound_ms: bound,
            held_ms: 0,
            result: Outcome {
                stdout: value,
                stderr: String::new(),
                code: 0,
            },
        });
    }
    let mut cli =
        Cli::try_parse_from(["sd", "list"]).map_err(|_| unknown("read parser unavailable"))?;
    cli.command = match request.command.as_str() {
        "list" => Command::List(decode(&encode(&request.args)?)?),
        "ready" => Command::Ready(decode(&encode(&request.args)?)?),
        "show" => Command::Show(decode(&encode(&request.args)?)?),
        "blocked" => Command::Blocked(decode(&encode(&request.args)?)?),
        _ => return Err(unknown("IPC cannot execute a mutation or another command")),
    };
    cli.json = request.json;
    cli.format = request.format;
    // Parse was of a safe command; still validate format independently of a client.
    if cli
        .format
        .as_deref()
        .is_some_and(|f| !matches!(f, "text" | "json" | "csv"))
    {
        return Err(unknown("unsupported output format"));
    }
    super::csv_usage(&cli)?;
    let ctx = Ctx {
        now: request.now,
        actor: request.actor,
        prefix: cfg.prefix.clone(),
        claims: Claims::default(),
    };
    // Only a ready read consumes a client's typed side-read; anything else,
    // or an inadmissible hand-off, leaves typed links UNKNOWN.
    let typed = matches!(cli.command, Command::Ready(_))
        .then_some(request.typed_directive)
        .flatten()
        .and_then(typed_side::Typed::admitted);
    let (result, p, bound) = board.render(now, request.max_ms, typed, |backend, local_tx| {
        #[cfg(test)]
        hold::during(c, cli.command.name());
        // Nothing can commit into this state: the applier's own board is
        // borrowed, and a view holds a read transaction. So the cut named here
        // IS the head, and a current-state read answers the same as one pinned
        // at local_tx; only a current-state read takes the scoped path instead
        // of hydrating the whole board. Pin only if the head moved.
        let head = backend
            .store()
            .transaction_head()
            .ok()
            .and_then(|h| u64::try_from(h).ok());
        cli.at = (head != Some(local_tx)).then_some(super::cli::At::Legacy(local_tx));
        let dispatched = super::dispatch_board_read(&cli, cfg, &ctx, backend);
        match dispatched {
            Ok(outcome) => Ok(outcome),
            // Fresh, complete coverage can prove a caller's missing ID or bad
            // selector. Preserve the ordinary CLI contract; projection/store
            // failures still escape as UNKNOWN rather than domain answers.
            Err(error)
                if matches!(
                    error.kind,
                    crate::error::ErrorKind::NotFound | crate::error::ErrorKind::Usage
                ) =>
            {
                Ok(super::error_outcome(cli.wants_json(), &error, vec![]))
            }
            Err(error) => Err(error),
        }
    })?;
    Ok(Reply {
        version: 1,
        primary_url: c.primary_url.clone(),
        graph: c.graph.clone(),
        principal: c.principal.clone(),
        store_id: p.source.store_id,
        log_epoch: p.source.log_epoch,
        scope_digest: p.source.scope_digest,
        policy_digest: p.source.policy_digest,
        source_tx: p.source_tx,
        local_tx: p.local_tx,
        bound_ms: bound,
        held_ms: 0,
        result,
    })
}

/// Account for rendering once while retaining the legacy reply shape.
fn account_render(
    reply: &mut Reply,
    render_ms: u64,
    hold_ms: u64,
    parked: bool,
    budget: u64,
    changed: bool,
) -> Result<()> {
    let rendered_bound = reply.bound_ms.saturating_add(render_ms);
    // Unparked clients add the whole round trip, including rendering.
    // Parked clients exclude the hold, so their bound includes rendering.
    if parked {
        reply.bound_ms = rendered_bound;
        reply.held_ms = hold_ms;
    }
    if changed || rendered_bound > budget {
        return Err(unknown(&format!(
            "read exceeded proof budget (bound {rendered_bound} ms, cap {budget} ms)"
        )));
    }
    Ok(())
}

/// Bounded SSE envelope reader only; all payload/transaction/signature semantics
/// belong to the shared applier. Partial final events and unknown fields refuse.
///
/// Quipu puts a standard SSE `id:` (the Last-Event-ID cursor) on barrier frames,
/// such as `quipu.asof.commit` and `quipu.changes.commit`. It is unsigned envelope
/// metadata, so it is checked for shape (at most one, decimal, i64 range) and then
/// discarded. It never reaches the applier and grants nothing: the signed data
/// carries every transaction fact.
struct Frames<R> {
    reader: R,
}
impl<R: BufRead> Frames<R> {
    fn new(reader: R) -> Self {
        Self { reader }
    }
    fn next_frame(&mut self) -> Result<Option<(String, String)>> {
        let (mut event, mut data) = (String::new(), String::new());
        let mut id_seen = false;
        loop {
            let mut raw = Vec::new();
            let count = io(self
                .reader
                .by_ref()
                .take((quipu::feed_parts::MAX_FRAME_BYTES + 1) as u64)
                .read_until(b'\n', &mut raw))?;
            if count == 0 {
                return if event.is_empty() && data.is_empty() {
                    Ok(None)
                } else {
                    Err(unknown("truncated SSE frame"))
                };
            }
            if raw.len() > quipu::feed_parts::MAX_FRAME_BYTES {
                return Err(unknown("SSE line exceeds budget"));
            }
            let line = std::str::from_utf8(&raw)
                .map_err(|_| unknown("SSE is not UTF-8"))?
                .trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if event.is_empty() && data.is_empty() && !id_seen {
                    continue;
                }
                if event.is_empty() || data.is_empty() {
                    return Err(unknown("incomplete SSE envelope"));
                }
                data.pop();
                return Ok(Some((event, data)));
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = line
                .split_once(':')
                .ok_or_else(|| unknown("malformed SSE envelope"))?;
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" if event.is_empty() && value.len() <= 128 => event = value.into(),
                "data" => {
                    data.push_str(value);
                    data.push('\n');
                }
                "id" if !id_seen
                    && (1..=19).contains(&value.len())
                    && value.bytes().all(|b| b.is_ascii_digit())
                    && value.parse::<i64>().is_ok() =>
                {
                    id_seen = true;
                }
                _ => return Err(unknown("unexpected SSE envelope field")),
            }
            if event.len() + data.len() > quipu::feed_parts::MAX_FRAME_BYTES {
                return Err(unknown("SSE frame exceeds budget"));
            }
        }
    }
}

/// Clock discontinuities (including suspend or wall-clock changes) discard
/// proofs. Instant alone can stop during suspend on some supported hosts.
struct Clock {
    origin: Instant,
    last: (Duration, SystemTime),
}
impl Clock {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            last: (Duration::ZERO, SystemTime::now()),
        }
    }
    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
    fn sample(&mut self) -> (u64, bool) {
        let elapsed = self.origin.elapsed();
        let wall = SystemTime::now();
        let monotonic = elapsed.saturating_sub(self.last.0);
        let changed = wall
            .duration_since(self.last.1)
            .map_or(true, |w| w.abs_diff(monotonic) > Duration::from_secs(1));
        self.last = (elapsed, wall);
        (
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            changed,
        )
    }
}

/// Liveness challenge cadence while connected. Freshness comes only from an
/// answered challenge (quipu applier: bound = now - t_send of the latest
/// answered one), so the interval plus a round trip must stay inside the
/// reader's freshness cap, or reads refuse between challenges (aegis-xdvg.4).
///
/// aegis-az3d.2: a read starts clean only while bound + READ_HEADROOM_MS fits
/// in MAX_FRESH_MS (bound <= 2500 ms). The bound peaks near the interval plus
/// the proof's stream delivery (measured up to ~800 ms, PARK_MAX_MS). At 4 s
/// about 40% of every cycle lacked headroom, and those reads were refused
/// whenever the on-demand proof missed the park (P1 on vati 2026-11-26: 65/600
/// refused, every one at an estimated bound > 2500 ms). 1.5 s keeps the peak
/// inside the clean window.
const CHALLENGE_INTERVAL_MS: u64 = 1_500;
/// Round-trip headroom the interval must leave inside MAX_FRESH_MS.
const CHALLENGE_RTT_HEADROOM_MS: u64 = 1_000;
const _: () = assert!(CHALLENGE_INTERVAL_MS + CHALLENGE_RTT_HEADROOM_MS <= MAX_FRESH_MS);
// The scheduled peak (interval + a park-length proof delivery) stays inside
// the window in which a read still has its full headroom.
const _: () = assert!(CHALLENGE_INTERVAL_MS + PROOF_DELIVERY_MS <= MAX_FRESH_MS - READ_HEADROOM_MS);
/// Reconnect backoff after the stream drops: exponential, capped, jittered.
const RECONNECT_INITIAL_MS: u64 = 1_000;
const RECONNECT_MAX_MS: u64 = 60_000;
/// How often a reader whose source moved asks whether it is back (jittered
/// like a reconnect, never growing and never faster).
const MOVED_RECHECK_MS: u64 = 60_000;
/// A quiet stream can also earn a reset by staying live this long.
const RECONNECT_HEALTHY_MS: u64 = 60_000;

/// When to challenge and when to reconnect; pure so the policy is tested.
#[derive(Debug)]
struct Liveness {
    /// A stream is open (connecting or live).
    open: bool,
    /// Bumped on every new stream so late challenge replies of an older one
    /// cannot disconnect it.
    generation: u64,
    /// 0 = challenge as soon as the session can take one.
    next_challenge: u64,
    next_reconnect: u64,
    backoff: u64,
    /// The source moved: reconnect at this fixed interval instead.
    recheck: Option<u64>,
    /// The last change that the source named, until it returns.
    moved: Option<Moved>,
    /// When this stream first applied a frame; None until it proves live.
    live_since: Option<u64>,
    /// A transaction committed since the last challenge reply.
    replay_progress: bool,
    /// When the last challenge of either kind went out.
    last_sent: Option<u64>,
    /// When the last on-demand challenge went out.
    last_on_demand: Option<u64>,
    /// Challenges actually sent, by kind, since the reader started.
    scheduled_sent: u64,
    on_demand_sent: u64,
}

impl Liveness {
    /// The first stream has just been opened by `run`.
    fn new() -> Self {
        Self {
            open: true,
            generation: 1,
            next_challenge: 0,
            next_reconnect: 0,
            backoff: RECONNECT_INITIAL_MS,
            recheck: None,
            moved: None,
            live_since: None,
            replay_progress: false,
            last_sent: None,
            last_on_demand: None,
            scheduled_sent: 0,
            on_demand_sent: 0,
        }
    }
    fn connected(&self) -> bool {
        self.open
    }
    fn generation(&self) -> u64 {
        self.generation
    }
    /// A challenge may be issued now. Does not consume the slot: only a
    /// challenge actually sent does (`challenge_sent`).
    fn challenge_due(&self, now: u64) -> bool {
        self.open && now >= self.next_challenge
    }
    fn challenge_sent(&mut self, now: u64) {
        self.next_challenge = now.saturating_add(CHALLENGE_INTERVAL_MS);
        self.last_sent = Some(now);
        self.scheduled_sent += 1;
    }
    /// A challenge went out within the last round-trip allowance, so a fresh
    /// proof may still arrive for a read that waits for it.
    fn in_flight(&self, now: u64) -> bool {
        self.open
            && self
                .last_sent
                .is_some_and(|t| now.saturating_sub(t) < CHALLENGE_RTT_HEADROOM_MS)
    }
    /// An extra challenge for a read that lacks freshness headroom (aegis-ygz,
    /// Sattler ruling A). The cap is enforced HERE: at most one per
    /// CHALLENGE_INTERVAL_MS, and none while any challenge is in flight, so
    /// an idle reader stays at the scheduled ~2400/h and a busy one at most
    /// doubles it.
    fn on_demand_due(&self, now: u64) -> bool {
        self.open
            && !self.in_flight(now)
            && self
                .last_on_demand
                .is_none_or(|t| now.saturating_sub(t) >= CHALLENGE_INTERVAL_MS)
    }
    /// An on-demand challenge went out. It proves freshness like a scheduled
    /// one, so the schedule restarts from it rather than adding to it.
    fn on_demand_sent(&mut self, now: u64) {
        self.next_challenge = now.saturating_add(CHALLENGE_INTERVAL_MS);
        self.last_sent = Some(now);
        self.last_on_demand = Some(now);
        self.on_demand_sent += 1;
    }
    /// Challenge on the next pass instead of at the next interval.
    fn prove_now(&mut self) {
        self.next_challenge = 0;
    }
    /// A clock discontinuity discarded every proof: re-prove at once.
    fn clock_jump(&mut self) {
        self.prove_now();
    }
    /// The stream applied a frame: it is live from the first one.
    fn frame_applied(&mut self, now: u64, outcome: &quipu::applier::Outcome) {
        if matches!(outcome, quipu::applier::Outcome::Applied { .. }) {
            self.backoff = RECONNECT_INITIAL_MS;
            self.replay_progress = true;
        }
        if self.open && self.live_since.is_none() {
            self.live_since = Some(now);
        }
    }
    /// Quipu drains its bounded challenge inbox only once polling catches
    /// up. A full inbox during replay is backpressure, never a freshness proof.
    fn challenge_failed(&mut self, generation: u64, status: Option<u16>) -> bool {
        if generation != self.generation {
            return false;
        }
        let progressing = std::mem::take(&mut self.replay_progress);
        !(status == Some(202) || status == Some(429) && progressing)
    }
    /// Wait `[backoff/2, backoff)` (jitter_permille in 0..1000), then double
    /// the backoff up to the cap. A moved source has a fixed interval.
    fn schedule_reconnect(&mut self, now: u64, jitter_permille: u64) {
        let interval = self.recheck.unwrap_or(self.backoff);
        let half = interval / 2;
        let wait = half + (interval - half) * jitter_permille.min(999) / 1000;
        self.next_reconnect = now.saturating_add(wait);
        if self.recheck.is_none() {
            self.backoff = self.backoff.saturating_mul(2).min(RECONNECT_MAX_MS);
        }
    }
    /// The source said it moved, on this stream or after it closed. True if
    /// it did not say the same before, so that each change is logged once.
    fn source_moved(&mut self, why: Moved, now: u64, jitter_permille: u64, recheck: u64) -> bool {
        self.open = false;
        self.live_since = None;
        self.recheck = Some(recheck);
        self.schedule_reconnect(now, jitter_permille);
        self.moved.replace(why) != Some(why)
    }
    /// The admitted source proved itself again.
    fn source_returned(&mut self) {
        self.recheck = None;
        self.moved = None;
        self.backoff = RECONNECT_INITIAL_MS;
    }
    /// A long-lived stream resets even without new transactions.
    fn disconnected(&mut self, now: u64, jitter_permille: u64) {
        if !self.open {
            return;
        }
        self.open = false;
        if self
            .live_since
            .take()
            .is_some_and(|t| now.saturating_sub(t) >= RECONNECT_HEALTHY_MS)
        {
            self.backoff = RECONNECT_INITIAL_MS;
        }
        self.schedule_reconnect(now, jitter_permille);
    }
    /// A reconnect attempt failed before any stream existed.
    fn reconnect_failed(&mut self, now: u64, jitter_permille: u64) {
        self.schedule_reconnect(now, jitter_permille);
    }
    fn reconnect_due(&self, now: u64) -> bool {
        !self.open && now >= self.next_reconnect
    }
    /// A new stream is open: new generation, challenge as soon as possible.
    fn reconnected(&mut self) {
        self.open = true;
        self.generation = self.generation.wrapping_add(1);
        self.next_challenge = 0;
        self.live_since = None;
        self.replay_progress = false;
    }
}

/// Jitter in permille from the OS RNG; 500 (the midpoint) if unavailable.
fn jitter_permille() -> u64 {
    let mut b = [0u8; 2];
    getrandom::getrandom(&mut b).map_or(500, |()| u64::from(u16::from_le_bytes(b)) % 1000)
}

/// What a refused replication request proves about the source. Only the
/// statuses and texts of its own refusals count (the source names a moved
/// graph, store or epoch with 400 on open and 409 on a challenge); any other
/// answer, or none, says nothing.
fn moved_by(error: ureq::Error) -> Option<Moved> {
    Moved::named(refusal_body(error)?.1["error"].as_str()?)
}

/// The same for a refused stream request, where the source can also say that
/// the graphs moved between stores after this reader's cursor. Only its exact
/// code with 409 says that; the body is never shown.
fn stream_refused_by(error: ureq::Error) -> Option<Moved> {
    let (status, body) = refusal_body(error)?;
    if status == 409 && body["code"] == "member_migration_boundary" {
        return Some(Moved::Boundary);
    }
    Moved::named(body["error"].as_str()?)
}

/// The status and bounded JSON body of a refusal that can name a change.
fn refusal_body(error: ureq::Error) -> Option<(u16, Value)> {
    let ureq::Error::Status(status @ (400 | 409), response) = error else {
        return None;
    };
    let body = response.into_reader().take(MAX_REQUEST as u64);
    Some((status, serde_json::from_reader(body).ok()?))
}

/// A stream frame with its arrival, or what the end of the stream proved.
type Incoming = std::result::Result<(String, String, Instant), Option<Moved>>;

/// Open the replication stream from the projection's committed cursor; the
/// returned channel carries envelope frames, then how the stream ended.
fn open_stream(
    remote: &transport::Transport,
    board: &StreamBoard,
) -> Result<mpsc::Receiver<Incoming>> {
    let body = encode(&board.stream_body()?)?;
    let request = remote.request("/replicate/stream")?;
    let (frames, incoming) = mpsc::sync_channel(64);
    thread::spawn(move || {
        let mut moved = None;
        let result = (|| -> Result<()> {
            let response = request.send_bytes(&body).map_err(|e| {
                moved = stream_refused_by(e);
                unknown("replication stream refused or disconnected")
            })?;
            if response
                .header("Content-Type")
                .is_none_or(|t| !t.starts_with("text/event-stream"))
            {
                return Err(unknown("stream content type mismatch"));
            }
            let mut parser = Frames::new(BufReader::new(response.into_reader()));
            while let Some(frame) = parser.next_frame()? {
                if frames.send(Ok((frame.0, frame.1, Instant::now()))).is_err() {
                    return Ok(());
                }
            }
            Err(unknown("stream ended"))
        })();
        if result.is_err() {
            let _ = frames.send(Err(moved));
        }
    });
    Ok(incoming)
}

/// `--check-snapshot STAGED --max-lag-tx N`: the pre-install gate for a staged
/// image. A resumed image is served at once and then catches up through the
/// stream, so how far it lags the live head is how long that catch-up takes.
/// The reader cannot refuse an old image at start (its only fallback is the
/// pinned cut, older still), so the refusal belongs here, before install.
///
/// Resumes the image offline under this pin to read its source_tx (memory
/// like a resume; nothing written), reads the live head from the SERVING
/// reader's bound, fresh reply, and refuses when the lag exceeds N. A head
/// that cannot be read is UNKNOWN, never a pass. N is a flag, not a packet
/// key: older readers refuse unknown packet keys, the rollback target too.
/// Replies carry no source commit time, so the bound is in transactions.
///
/// The verdict is about the file at the staged path. A serving reader may
/// publish a newer image there while this one loads, so a replaced image
/// starts the whole check again, once; replaced twice is UNKNOWN.
pub fn check_snapshot(
    cfg: &Resolved,
    path: &Path,
    staged: &Path,
    max_lag_tx: u64,
) -> Result<Outcome> {
    let c = Config::load(path, cfg)?;
    let (image, head) = on_one_image(staged, || {
        let image = c
            .resume(staged)?
            .applied_source_tx()
            .and_then(|tx| u64::try_from(tx).ok())
            .ok_or_else(|| unknown("snapshot image has no applied source_tx"))?;
        Ok((image, serving_head(&c)?))
    })?;
    if image > head {
        return Err(unknown(
            "snapshot image is ahead of the serving reader's head",
        ));
    }
    let lag = head - image;
    if lag > max_lag_tx {
        return Err(SdError::refused(format!(
            "snapshot lags the live head by {lag} tx (image source_tx {image}, head {head}), \
             more than --max-lag-tx {max_lag_tx}: re-stage it"
        )));
    }
    Ok(super::ok(
        true,
        json!({
            "snapshot": staged,
            "image_source_tx": image,
            "head_source_tx": head,
            "lag_tx": lag,
            "max_lag_tx": max_lag_tx,
            "installed": false,
        }),
        format!("snapshot within bound: lags the live head by {lag} tx (<= {max_lag_tx})"),
        vec![],
    ))
}

/// Run `check` against the file at `staged`, and again once if that file was
/// replaced meanwhile. Whatever the first run said, answer or error, was about
/// a file that is no longer there.
fn on_one_image<T>(staged: &Path, mut check: impl FnMut() -> Result<T>) -> Result<T> {
    // A published image is a new inode; the size and time also catch a copy
    // written over the same one.
    let identity = || {
        fs::symlink_metadata(staged)
            .ok()
            .map(|m| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
    };
    for _ in 0..2 {
        let before = identity();
        let result = check();
        if identity() == before {
            return result;
        }
    }
    Err(unknown(
        "snapshot image was replaced twice during the check",
    ))
}

/// The gate's question to the serving reader. Only the reply's binding and
/// cursors matter, so the query reads no facts: an empty group is true on any
/// board, at any size. `ASK { GRAPH <board> { ?s ?p ?o } }` looks as cheap but
/// is not: quipu stops an ASK at its first row only for a bare pattern, so
/// under GRAPH it collects every fact and runs out of the query deadline on a
/// large board. Readers admit the empty group in their scope check already.
const HEAD_QUERY: &str = "ASK {}";

/// Version 1 with every optional field unset, which older readers decode: the
/// check runs before an upgrade, against the reader being replaced.
fn head_request(c: &Config) -> Request {
    Request {
        version: 1,
        primary_url: c.primary_url.clone(),
        graph: c.graph.clone(),
        principal: c.principal.clone(),
        command: "read-stream-query".into(),
        args: json!({"query": HEAD_QUERY}),
        json: true,
        format: None,
        actor: "snapshot-check".into(),
        now: String::new(),
        max_ms: c.max_freshness_ms,
        park_ms: None,
        debug_phases: false,
        typed_directive: None,
        diagnostic: None,
    }
}

fn reader_socket(c: &Config) -> Result<UnixStream> {
    let meta = fs::symlink_metadata(&c.socket)
        .map_err(|_| unknown("live head: serving reader socket unavailable"))?;
    if !meta.file_type().is_socket() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(unknown("socket is not private to its admitted UID"));
    }
    let stream = UnixStream::connect(&c.socket)
        .map_err(|_| unknown("live head: serving reader socket unavailable"))?;
    timeout(&stream)?;
    Ok(stream)
}

const STATUS: &str = "snapshot-status";

fn status_binding(c: &Config) -> Value {
    json!([c.store_id, c.log_epoch, c.scope_digest, c.policy_digest])
}

// Local diagnostics carry no facts or proof of freshness. Keep them available
// while disconnected, without issuing a challenge or parking a read.
fn status_reply(
    c: &Config,
    request: &Request,
    refresh: &snapshot::Refresh,
    head: Option<i64>,
) -> Result<snapshot::Status> {
    if request.version != 1
        || request.primary_url != c.primary_url
        || request.graph != c.graph
        || request.principal != c.principal
        || request.args != status_binding(c)
    {
        return Err(unknown("snapshot status binding mismatch"));
    }
    Ok(refresh.status(SystemTime::now(), head))
}

pub fn status(cfg: &Resolved, path: &Path) -> Result<Outcome> {
    let c = Config::load(path, cfg)?;
    let mut stream = reader_socket(&c)?;
    let request = Request {
        command: STATUS.into(),
        args: status_binding(&c),
        actor: STATUS.into(),
        ..head_request(&c)
    };
    send(&mut stream, &request, MAX_REQUEST)?;
    let reply: std::result::Result<snapshot::Status, String> = receive(&mut stream, MAX_REPLY)?;
    let status = reply.map_err(|reason| relayed_refusal(&reason))?;
    Ok(super::ok(true, json!(status), status.log(), vec![]))
}

/// The live head as the serving reader proves it: one bounded query over the
/// admitted socket, accepted only when the reply carries this exact binding
/// and its end-to-end freshness fits the admitted bound.
fn serving_head(c: &Config) -> Result<u64> {
    let started = Instant::now();
    let mut stream = reader_socket(c)?;
    // The request names no park, so the reader may hold it for the default
    // one while it waits for a fresh proof.
    io(stream.set_read_timeout(Some(reply_timeout(super::config::DEFAULT_READ_PARK_MS))))?;
    send(&mut stream, &head_request(c), MAX_REQUEST)?;
    let reply: std::result::Result<Reply, String> = receive(&mut stream, MAX_REPLY)?;
    let reply = reply.map_err(|reason| relayed_refusal(&reason))?;
    let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if !binds(&reply, c, 1, elapsed) {
        return Err(unknown(
            "live head: reply differs from the admitted binding",
        ));
    }
    if end_to_end_ms(reply.bound_ms, reply.held_ms, elapsed) > c.max_freshness_ms {
        return Err(unknown(
            "live head: reply is not fresh within the admitted bound",
        ));
    }
    Ok(reply.source_tx)
}

/// `--write-snapshot STAGED`: replay the pinned cut once and write its restart
/// image to a staged path, then resume that image under the same pin and check
/// its cursor before exiting 0. No transport, socket, stream or credential
/// read, so it can run beside a serving reader on a copy of the pinned cut;
/// the operator then installs the image at the packet's `snapshot` path and
/// the next start resumes in seconds instead of replaying.
pub fn write_snapshot(cfg: &Resolved, path: &Path, staged: &Path) -> Result<Outcome> {
    let c = Config::load_offline(path, cfg)?;
    if snapshot::same_image_path(path, staged) {
        return Err(SdError::refused(
            "--write-snapshot refuses a staged path that names the packet",
        ));
    }
    offline_result(c.write_offline_snapshot(staged))
}

/// Stable result codes for a temporary file left behind, so the body-free
/// `--result-json` envelope still says whether the image was published.
pub(super) const PUBLISHED_CLEANUP_FAILED: &str = "SNAPSHOT_PUBLISHED_CLEANUP_FAILED";
pub(super) const UNPUBLISHED_CLEANUP_FAILED: &str = "SNAPSHOT_UNPUBLISHED_CLEANUP_FAILED";

/// The command's outcome: a published image (see [`offline_outcome`]), a
/// failure whose temporary file was also left behind (its own code, nothing
/// published), or any other error unchanged.
fn offline_result(written: Result<snapshot::Offline>) -> Result<Outcome> {
    match written {
        Ok(written) => Ok(offline_outcome(&written)),
        Err(e)
            if e.details
                .as_ref()
                .is_some_and(|d| d["snapshot_cleanup"] == "failed") =>
        {
            let mut value = super::output::error_json(UNPUBLISHED_CLEANUP_FAILED, &e.message);
            value["error"]["details"] = json!({"published": false});
            Ok(Outcome {
                code: e.exit_code(),
                stdout: value.to_string(),
                stderr: format!("sd: {}", e.message),
            })
        }
        Err(e) => Err(e),
    }
}

/// The command's result for a published image: exit 0, or exit 1 when the
/// image is published and verified but a temporary file was left behind.
fn offline_outcome(written: &snapshot::Offline) -> Outcome {
    let mut value = json!({
        "snapshot": written.path,
        "replay_ms": written.replay_ms,
        "write_ms": written.write_ms,
        "bytes": written.bytes,
        "source_tx": written.source_tx,
        "verified": "resumed",
        "published": true,
        "network": false,
        "socket": false,
    });
    let text = format!(
        "snapshot written and resumed: {} bytes at source_tx {} (replay {} ms, write {} ms)",
        written.bytes, written.source_tx, written.replay_ms, written.write_ms
    );
    // Published and verified, but a temporary file is left behind: say both,
    // and exit non-zero so an unattended run does not miss the leftover.
    if let Some((temp, error)) = &written.temp_left {
        value["temp_left"] = json!({"path": temp, "error": error});
        // The result envelope keeps only the code and category of a failure:
        // PARTIAL with this code says the image IS published and verified.
        value["error"] = json!({
            "code": PUBLISHED_CLEANUP_FAILED,
            "message": "snapshot published and verified; a temporary file was not removed",
            "details": {"category": "PARTIAL", "published": true},
        });
        return Outcome {
            code: 1,
            stdout: value.to_string(),
            stderr: format!(
                "sd: {text}; but the temporary file {} was not removed: {error}; remove it by hand",
                temp.display()
            ),
        };
    }
    super::ok(true, value, text, vec![])
}

/// `take_over`: wait at most this long beside the reader that owns the socket
/// and serve when it ends, instead of refusing to start.
pub fn run(
    cfg: &Resolved,
    path: &Path,
    check: bool,
    take_over: Option<Duration>,
) -> Result<Outcome> {
    let c = Config::load(path, cfg)?;
    if check {
        c.bootstrap()?;
        return Ok(super::ok(
            true,
            json!({"checked":true,"network":false,"socket":false,"readiness":"not activated"}),
            "pinned bootstrap packet valid".into(),
            vec![],
        ));
    }
    serve(cfg, &c, MOVED_RECHECK_MS, take_over, || false)?;
    Err(unknown("reader stopped"))
}

/// The resident loop. `stopped` is asked once per pass: a service never stops
/// itself, so only tests answer true.
fn serve(
    cfg: &Resolved,
    c: &Config,
    recheck: u64,
    take_over: Option<Duration>,
    stopped: impl Fn() -> bool,
) -> Result<()> {
    // Declared first, so freed last: held for the life of the reader. A normal
    // start owns the socket before it loads; one that takes over loads first.
    let mut owned = None;
    let mut starting = None;
    let mut waiting = None;
    if let Some(limit) = take_over {
        waiting = Some(ownership::TakeOver::begin(&c.socket, limit));
    } else {
        owned = Some(ownership::start(&c.socket)?);
        // Readers that arrive before the socket is bound are told BUSY, not
        // UNKNOWN; the marker goes when this start succeeds or fails.
        starting = Some(starting::announce(&c.socket)?);
    }
    let loading = Instant::now();
    let (mut board, origin) = match &waiting {
        Some(waiting) => waiting.load(c)?,
        None => c.startup_board()?,
    };
    eprintln!(
        "sd read-stream: replay_load source={} ms={} source_tx={}",
        match origin {
            snapshot::Origin::Snapshot => "snapshot",
            snapshot::Origin::Bootstrap => "bootstrap",
        },
        loading.elapsed().as_millis(),
        board
            .applied_source_tx()
            .map_or_else(|| "UNKNOWN".into(), |t| t.to_string()),
    );
    // Dedicated replication credential only; no writer key, ordinary bearer,
    // /identity request, enrollment or fallback. Principal/source admission is
    // supplied by the reviewed pinned operator packet, not inferred here.
    let remote = transport::Transport::new(cfg, c)?;
    let mut listener = match &owned {
        Some(lock) => Some(ownership::bind_or_refuse(lock, &c.socket)?),
        None => None,
    };
    drop(starting);
    // The socket stays on every kind of end. The next reader replaces it, but
    // only as the owner and only when nobody answers on it.
    let mut incoming = Some(open_stream(&remote, &board)?);
    let (challenges, challenge_requests) = mpsc::sync_channel::<(u64, ureq::Request, Vec<u8>)>(1);
    let (replies, challenge_replies) = mpsc::sync_channel::<(u64, Option<u16>, Option<Moved>)>(1);
    thread::spawn(move || {
        while let Ok((generation, request, body)) = challenge_requests.recv() {
            let (status, moved) = match request.send_bytes(&body) {
                Ok(r) => (Some(r.status()), None),
                Err(ureq::Error::Transport(_)) => (None, None),
                Err(e @ ureq::Error::Status(code, _)) => (Some(code), moved_by(e)),
            };
            if replies.send((generation, status, moved)).is_err() {
                break;
            }
        }
    });
    let mut clock = Clock::new();
    let mut live = Liveness::new();
    let mut parked: ParkQueue<(UnixStream, Request)> = ParkQueue::default();
    let mut diagnostic_parked = 0usize;
    let mut parked_total: u64 = 0;
    let mut stats_at: u64 = 0;
    let refusals = Arc::new(Mutex::new(refusals::Refusals::default()));
    let noted = || refusals.lock().unwrap_or_else(|e| e.into_inner());
    // Declared after the socket's lock, so that it ends first: no render
    // thread answers once another reader can own the socket.
    let mut lanes = lanes::Lanes::start(board.views(), c, cfg, &clock, &refusals)?;
    eprintln!(
        "sd read-stream: {}",
        if lanes.is_some() {
            "reads are rendered beside the applier, on a shared in-memory replica"
        } else {
            "no room for a shared in-memory replica: one thread applies frames and renders reads"
        }
    );
    let mut log = LogUse::default();
    let refresher = remote.clone();
    let follower = snapshot::Follower::new(
        c.clone(),
        Arc::new(move |board: &StreamBoard| open_stream(&refresher, board)),
        snapshot::FOLLOW_LIMIT,
    );
    // The restart image belongs to the owner too: a waiting reader never
    // writes, sweeps or removes anything beside it.
    let mut refresh = if waiting.is_some() {
        snapshot::Refresh::new(origin)
    } else {
        snapshot::Refresh::startup(origin, c.snapshot.as_deref(), &board)
    };
    refresh.follow_with(follower.clone());
    let mut pauses = pauses::Pauses::new(Instant::now());
    while !stopped() {
        let (now, changed) = clock.sample();
        if let Some(lanes) = &mut lanes {
            lanes.check()?;
        }
        if changed {
            board.clock_discontinuity();
            live.clock_jump();
            if let Some(lanes) = &mut lanes {
                lanes.void();
            }
        }
        if live.reconnect_due(now) && !board.needs_restart() {
            // Resume from the retained committed cursor; a refusal backs off again.
            match open_stream(&remote, &board) {
                Ok(stream) => {
                    incoming = Some(stream);
                    live.reconnected();
                }
                Err(_) => live.reconnect_failed(now, jitter_permille()),
            }
        }
        let apply_started = (diagnostic_parked > 0).then(Instant::now);
        let mut dropped = false;
        let mut applied = false;
        let mut moved = None;
        if let Some(stream) = incoming.as_ref() {
            for _ in 0..64 {
                // No transaction goes into a log that is full: it waits with the
                // stream until the log is emptied. The reads that keep the log
                // are refused when what they have is too old.
                if log.full(&board, now) {
                    break;
                }
                match stream.try_recv() {
                    Ok(Ok((event, data, received))) => {
                        let outcome = board.apply_frame(&event, &data, now);
                        if let Err(e) = outcome.as_ref().map_err(|e| &e.message) {
                            // Said here with its cause, which no client is told.
                            if board.broken().is_some() {
                                eprintln!("sd read-stream: {}", refusal_reason(e));
                            }
                        }
                        if let Ok(outcome) = outcome {
                            if let Some(path) = c.snapshot.as_ref().filter(|_| waiting.is_none()) {
                                if snapshot::ends_lineage(&outcome) && board.lineage_ended() {
                                    refresh.end_lineage(path);
                                }
                            }
                            refresh.applied();
                            if let quipu::applier::Outcome::ProofAccepted { t_send_ms } = outcome {
                                if let Some(elapsed) = received.checked_duration_since(clock.origin)
                                {
                                    noted().freshness.proof(t_send_ms, spans::millis(elapsed));
                                }
                            }
                            live.frame_applied(now, &outcome);
                            applied = true;
                            if snapshot::ends_lineage(&outcome) && board.moved().is_some() {
                                moved = board.moved();
                                break;
                            }
                            if board.needs_restart() {
                                dropped = true;
                                break;
                            }
                        } else {
                            dropped = true;
                            break;
                        }
                    }
                    Ok(Err(end)) => {
                        moved = end;
                        dropped = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        dropped = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
        }
        if let Some(started) = apply_started {
            let elapsed = started.elapsed();
            for ((_, request), _, _) in &mut parked.reads {
                if let Some(pending) = request.diagnostic.as_mut() {
                    pending.apply += elapsed;
                }
            }
        }
        // Replies are tagged with the stream generation that sent them; a late
        // failure of an older stream never disconnects the current one.
        // The source closes the stream it refuses a challenge for, so that
        // refusal counts even when the closed stream was noticed first.
        if let Ok((generation, status, refused)) = challenge_replies.try_recv() {
            dropped |= live.challenge_failed(generation, status);
            moved = moved.or(refused.filter(|_| generation == live.generation()));
        }
        if let Some(why) = moved {
            if live.source_moved(why, now, jitter_permille(), recheck) {
                eprintln!(
                    "sd read-stream: source moved ({why:?}); every read is refused: {}",
                    why.message()
                );
            }
            board.source_moved(why);
            incoming = None;
            dropped = true;
        } else if live.recheck.is_some() && board.moved().is_none() {
            eprintln!("sd read-stream: the admitted source proved itself again");
            live.source_returned();
        }
        if !dropped && live.challenge_due(now) {
            match issue_challenge(&mut board, &remote, &challenges, live.generation(), now)? {
                Some(true) => live.challenge_sent(now),
                Some(false) => {} // no session yet, or one in flight: retry next tick
                None => dropped = true,
            }
        }
        if dropped && live.connected() {
            board.disconnect();
            incoming = None; // close the dead stream now, not at the next reconnect
            live.disconnected(now, jitter_permille());
        }
        if let Some(lanes) = &mut lanes {
            let proof = noted().freshness.latest();
            lanes.post(&board, &clock, now, live.connected(), proof);
        }
        // A write to the replica failed. The lanes know it, so what they still
        // have is refused, and so is what waits here. Then the reader ends, as
        // with a render thread that died: a start builds the replica again.
        if let Some(why) = board.broken() {
            for ((stream, request), _, _) in parked.reads.drain(..) {
                lanes::refuse(stream, &request, noted().report(now, why));
            }
            return Err(unknown(why));
        }
        // Parked reads are re-checked when the replica moves (a frame applied,
        // which is how a proof arrives), when the stream drops, or when one
        // reaches its deadline; never on a timer of their own (aegis-az3d.2).
        // They go as soon as a fresh proof gives them headroom, and at the
        // deadline are answered as before: fail-closed if still not fresh.
        if !parked.is_empty() {
            let headroom = has_headroom(&board, now);
            parked.observe(applied || dropped, headroom);
            // Bounded: at most RELEASE_PER_PASS reads or RELEASE_BUDGET of
            // render time, then back to applying frames. The rest stay
            // released and go next pass (aegis-az3d.2).
            let started = Instant::now();
            let mut released = 0;
            while released < RELEASE_PER_PASS
                && (released == 0 || started.elapsed() < RELEASE_BUDGET)
            {
                let Some(((mut stream, request), since)) =
                    parked.next(now, live.connected() && board.moved().is_none())
                else {
                    break;
                };
                if request.diagnostic.is_some() {
                    diagnostic_parked -= 1;
                }
                released += 1;
                if let Some(lanes) = &lanes {
                    let job = lanes::Job {
                        park_ms: park_ms(&request, cfg),
                        stream,
                        request,
                        since,
                        parked: true,
                    };
                    lanes.give(job, now, &refusals)?;
                    continue;
                }
                let waited = now.saturating_sub(since);
                pauses.answering(|| {
                    answer(
                        &mut stream,
                        request,
                        &mut board,
                        c,
                        cfg,
                        &mut clock,
                        since,
                        waited,
                        &refusals,
                    )
                });
            }
            // A long park outlives one proof: keep asking, inside the
            // Liveness rate limit, so a proof delayed behind a write burst is
            // not the last chance the read gets.
            if !parked.is_empty() && !headroom && !dropped && live.on_demand_due(now) {
                if let Some(true) =
                    issue_challenge(&mut board, &remote, &challenges, live.generation(), now)?
                {
                    live.on_demand_sent(now);
                }
            }
        }
        pauses.pass(Instant::now(), refresh.writing());
        if let Some(path) = c.snapshot.as_ref().filter(|_| waiting.is_none()) {
            snapshot::refresh_if_due(&board, path, &mut refresh, now);
        }
        if let Some(lanes) = &lanes {
            if let Some(replica) = board.log().filter(|l| l.large()) {
                log.emptied += u64::from(lanes.shorten_log(|| replica.empty()));
            }
        }
        if now.saturating_sub(stats_at) >= STATS_EVERY_MS {
            stats_at = now;
            eprintln!("sd read-stream: {}", noted().counters());
            let status = refresh.status(SystemTime::now(), board.applied_source_tx());
            eprint!("{}{}", noted().freshness.histograms(), status.metrics());
            eprintln!(
                "sd read-stream: challenges scheduled={} on_demand={} parked_reads={} as_of_fallbacks={} (since start) {} {}",
                live.scheduled_sent,
                live.on_demand_sent,
                parked_total,
                query_scope::AS_OF_FALLBACKS.load(std::sync::atomic::Ordering::Relaxed),
                refresh.stats(&status),
                memory_line(&fs::read_to_string("/proc/self/status").unwrap_or_default())
            );
            for line in pauses.report() {
                eprintln!("{line}");
            }
            for line in lanes.iter().flat_map(lanes::Lanes::report) {
                eprintln!("{line}");
            }
            if let Some(line) = log.report(&board) {
                eprintln!("{line}");
            }
        }
        if let Some(take_over) = &mut waiting {
            if board.lineage_ended() || board.needs_restart() {
                return Err(unknown(
                    "the stream ended this replica's lineage before it took over",
                ));
            }
            let bound = board
                .staleness_bound(now)
                .filter(|b| *b <= c.max_freshness_ms && has_headroom(&board, now));
            let source_tx = board.applied_source_tx();
            match take_over.step(now, bound, source_tx, || clock.elapsed_ms())? {
                ownership::Step::Wait => {}
                ownership::Step::Prove => live.prove_now(),
                ownership::Step::Bound(lock, socket) => {
                    refresh = snapshot::Refresh::taken_over(origin, c.snapshot.as_deref(), &board);
                    refresh.follow_with(follower.clone());
                    (owned, listener, waiting) = (Some(lock), Some(socket), None);
                    continue;
                }
            }
        }
        // A waiting reader has no socket: it answers nobody.
        let Some(listener) = &listener else {
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        match listener.accept() {
            Ok((mut stream, _)) => {
                // A read's hold starts when it is accepted, not at the loop
                // top: frames applied and parked reads rendered earlier in
                // this pass happened before the client connected, and
                // counting them would overstate `held_ms` past the client's
                // own round trip (aegis-az3d.2).
                let (accepted, jumped) = clock.sample();
                if jumped {
                    board.clock_discontinuity();
                    live.clock_jump();
                    if let Some(lanes) = &mut lanes {
                        lanes.void();
                    }
                }
                let request =
                    timeout(&stream).and_then(|_| receive::<Request>(&mut stream, MAX_REQUEST));
                match request {
                    Err(e) => {
                        let _ = send(
                            &mut stream,
                            &Err::<Reply, _>(noted().report(accepted, &e.message)),
                            MAX_REPLY,
                        );
                    }
                    Ok(request) if request.command == STATUS => {
                        let result = status_reply(c, &request, &refresh, board.applied_source_tx())
                            .map_err(|e| noted().report(accepted, &e.message));
                        let _ = send(&mut stream, &result, MAX_REPLY);
                    }
                    Ok(mut request) => {
                        if request.debug_phases {
                            request.diagnostic = Some(debug_phases::Pending::new());
                            if send(&mut stream, &(), MAX_REPLY).is_err() {
                                continue;
                            }
                        }
                        // A read without headroom waits for a fresh proof: one
                        // already in flight, or one on-demand challenge
                        // (rate-limited inside Liveness).
                        let mut wait = false;
                        if !has_headroom(&board, accepted)
                            && board.moved().is_none()
                            && !parked.full()
                            && park_ms(&request, cfg) > 0
                        {
                            if live.in_flight(accepted) {
                                wait = true;
                            } else if live.on_demand_due(accepted) {
                                match issue_challenge(
                                    &mut board,
                                    &remote,
                                    &challenges,
                                    live.generation(),
                                    accepted,
                                )? {
                                    Some(true) => {
                                        live.on_demand_sent(accepted);
                                        wait = true;
                                    }
                                    Some(false) => {}
                                    None => {}
                                }
                            }
                        }
                        if wait {
                            if request.diagnostic.is_some() {
                                diagnostic_parked += 1;
                            }
                            parked_total += 1;
                            let park = park_ms(&request, cfg);
                            parked.park((stream, request), accepted, accepted.saturating_add(park));
                        } else if let Some(lanes) = &lanes {
                            let job = lanes::Job {
                                park_ms: park_ms(&request, cfg),
                                stream,
                                request,
                                since: accepted,
                                parked: false,
                            };
                            lanes.give(job, accepted, &refusals)?;
                        } else {
                            pauses.answering(|| {
                                answer(
                                    &mut stream,
                                    request,
                                    &mut board,
                                    c,
                                    cfg,
                                    &mut clock,
                                    accepted,
                                    0,
                                    &refusals,
                                )
                            });
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(_) => return Err(unknown("local listener failed")),
        }
    }
    drop(lanes);
    drop(owned);
    Ok(())
}

/// What the shared replica's write-ahead log took since the last report.
#[derive(Default)]
struct LogUse {
    most: u64,
    emptied: u64,
    /// Since when the applier waits for the log to be emptied.
    full: Option<u64>,
    max_full_ms: u64,
}

impl LogUse {
    /// Whether the next transaction has to wait. Asked before every frame.
    fn full(&mut self, board: &StreamBoard, now: u64) -> bool {
        let Some(log) = board.log() else {
            return false;
        };
        self.most = self.most.max(log.bytes());
        if log.full() {
            if self.full.is_none() {
                self.full = Some(now);
                eprintln!(
                    "sd read-stream: a read keeps the replica's log full; the applier waits for it"
                );
            }
        } else if let Some(since) = self.full.take() {
            let ms = now.saturating_sub(since);
            self.max_full_ms = self.max_full_ms.max(ms);
            eprintln!("sd read-stream: the replica's log is empty again after {ms} ms");
        }
        self.full.is_some()
    }

    fn report(&mut self, board: &StreamBoard) -> Option<String> {
        let log = board.log()?;
        let used = std::mem::replace(
            self,
            Self {
                full: self.full,
                ..Self::default()
            },
        );
        Some(format!(
            "sd read-stream: shared_replica pages={} log_bytes={} max_log_bytes={} \
             log_emptied={} max_applier_wait_ms={}",
            log.pages().map_or_else(|| "?".into(), |p| p.to_string()),
            log.bytes(),
            used.most.max(log.bytes()),
            used.emptied,
            used.max_full_ms
        ))
    }
}

/// How often the reader logs its challenge counters (challenges/h metric)
/// and its own memory.
const STATS_EVERY_MS: u64 = 600_000;

/// `rss_kb=.. data_kb=.. swap_kb=..` from a `/proc/self/status` body, so a
/// growth claim is read from the reader's own log (aegis-9b4). Most of the
/// resident set is the in-memory replica the bootstrap builds (a
/// `--check` bootstrap alone peaks at ~3.4 GB), so growth is measured from
/// the first line after start, never from zero. A missing field is `?`.
fn memory_line(status: &str) -> String {
    let field = |name: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|v| v.split_whitespace().next())
            .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
            .unwrap_or("?")
            .to_owned()
    };
    format!(
        "rss_kb={} data_kb={} swap_kb={}",
        field("VmRSS"),
        field("VmData"),
        field("VmSwap")
    )
}

/// Reads waiting for freshness, and when each may go. Kept apart from the
/// sockets so the loop's park and release decisions are testable.
///
/// A frame applied (or the stream dropping) while the board has headroom
/// releases every parked read, but the loop takes them a few per pass
/// ([`RELEASE_PER_PASS`], [`RELEASE_BUDGET`]) and applies frames between
/// batches, so a release never stalls apply behind all of them. A released
/// read stays released while headroom holds; if headroom is lost first, it
/// waits for the next frame or its deadline. A read past its deadline, or any
/// read while the stream is down, goes regardless. Oldest first.
struct ParkQueue<T> {
    // (item, accepted at, deadline)
    reads: std::collections::VecDeque<(T, u64, u64)>,
    released: bool,
}
impl<T> Default for ParkQueue<T> {
    fn default() -> Self {
        Self {
            reads: std::collections::VecDeque::new(),
            released: false,
        }
    }
}
impl<T> ParkQueue<T> {
    fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }
    fn full(&self) -> bool {
        self.reads.len() >= MAX_PARKED
    }
    fn park(&mut self, item: T, since: u64, deadline: u64) {
        self.reads.push_back((item, since, deadline));
    }
    /// Once per pass, after frames: did the replica move, and is it fresh.
    fn observe(&mut self, moved: bool, headroom: bool) {
        if !headroom {
            self.released = false;
        } else if moved {
            self.released = true;
        }
    }
    /// The next read to answer now, with when it was accepted.
    fn next(&mut self, now: u64, connected: bool) -> Option<(T, u64)> {
        let i = if self.released || !connected {
            0
        } else {
            self.reads.iter().position(|r| now >= r.2)?
        };
        let (item, since, _) = self.reads.remove(i)?;
        if self.reads.is_empty() {
            self.released = false;
        }
        Some((item, since))
    }
}

/// The board can answer a read now without it running out of freshness.
fn has_headroom(board: &StreamBoard, now: u64) -> bool {
    board
        .staleness_bound(now)
        .is_some_and(|b| b.saturating_add(READ_HEADROOM_MS) <= MAX_FRESH_MS)
}

/// Issue one liveness challenge. `Some(true)` it went out; `Some(false)` no
/// session yet or one already in flight (retry later); `None` the challenge
/// thread is gone (the stream must drop).
fn issue_challenge(
    board: &mut StreamBoard,
    remote: &transport::Transport,
    challenges: &mpsc::SyncSender<(u64, ureq::Request, Vec<u8>)>,
    generation: u64,
    now: u64,
) -> Result<Option<bool>> {
    let mut nonce = [0; 16];
    getrandom::getrandom(&mut nonce).map_err(|_| unknown("challenge entropy unavailable"))?;
    let Ok(session) = board.challenge(nonce, now) else {
        return Ok(Some(false));
    };
    let nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    let body = encode(&json!({"session":session,"nonce":nonce}))?;
    let request = remote.request("/replicate/challenge")?;
    Ok(match challenges.try_send((generation, request, body)) {
        Ok(()) => Some(true),
        Err(mpsc::TrySendError::Full(_)) => Some(false),
        Err(mpsc::TrySendError::Disconnected(_)) => None,
    })
}

/// A request's freshness wait: the caller's, never past the reader's own. A
/// caller that sends none waits the default (the client omits the field only
/// then), so a reader configured longer never parks past the client's own
/// reply timeout (aegis-az3d.2).
fn park_ms(request: &Request, cfg: &Resolved) -> u64 {
    request
        .park_ms
        .unwrap_or(super::config::DEFAULT_READ_PARK_MS)
        .min(cfg.read_park_ms)
}

/// Render one read and reply. The bound is the cut's staleness when the
/// render starts, plus the render: an old capture is never certified. Time
/// parked before it is reported as `held_ms`, not charged to a cut taken
/// after it. A read refused after waiting names the wait and the replica's
/// state, so a refusal under a write burst reads as one.
#[allow(clippy::too_many_arguments)]
fn answer(
    stream: &mut UnixStream,
    mut request: Request,
    board: &mut impl Board,
    c: &Config,
    cfg: &Resolved,
    clock: &mut Clock,
    since: u64,
    waited: u64,
    refusals: &Mutex<refusals::Refusals>,
) {
    // Held for an instant at a time, never during a render or a send: every
    // thread that answers shares it.
    let refusals = || refusals.lock().unwrap_or_else(|e| e.into_inner());
    let (now, changed) = clock.sample();
    if changed {
        board.discontinuity();
    }
    let pending = request.diagnostic.take();
    let debug_capture = pending.as_ref().map(|_| debug_phases::Capture::new());
    let queue = pending
        .as_ref()
        .map(|p| p.started.elapsed().saturating_sub(p.apply));
    let render_started = pending.as_ref().map(|_| Instant::now());
    let category = spans::category(&request.command);
    let budget = request.max_ms;
    let list_capture = (request.command == "list").then(super::list_spans::ReaderCapture::new);
    if pending.is_some() {
        board.phases(true);
    }
    let result = render(board, c, cfg, request, now);
    if pending.is_some() {
        board.phases(false);
    }
    let render_elapsed = render_started.map(|start| start.elapsed());
    let proof_started = pending.as_ref().map(|_| Instant::now());
    let rendered = result.is_ok();
    let (after, changed) = clock.sample();
    if changed {
        board.discontinuity();
    }
    let bound = board
        .bound(now)
        .map(|b| b.saturating_add(after.saturating_sub(now)));
    let proof = board.proof().or_else(|| refusals().freshness.latest());
    let phases = bound.and_then(|b| freshness_metrics::phases(proof, after, b));
    let result = result
        .and_then(|r| {
            // The source moved, its log ended or the clock jumped while this
            // read was rendered: the proof it started under counts no more.
            if board.withdrawn() {
                return Err(unknown(
                    "replica bounded freshness is UNKNOWN: its proof was withdrawn during the read",
                ));
            }
            Ok(r)
        })
        .and_then(|mut r| {
            account_render(
                &mut r,
                after.saturating_sub(now),
                after.saturating_sub(since),
                waited > 0,
                budget,
                changed,
            )?;
            Ok(r)
        })
        .map_err(|e| {
            let detail = format!(
                "{} dominant_phase={}",
                e.message,
                phases.map_or("unknown", freshness_metrics::Phases::dominant)
            );
            if waited == 0 {
                refusal_reason(&detail)
            } else {
                refusal_reason(&format!(
                    "{} after waiting {waited} ms ({})",
                    detail,
                    board.lag_line(after)
                ))
            }
        });
    if let Some(capture) = list_capture {
        let freshness = if !rendered {
            super::list_spans::Freshness::NotEvaluated
        } else if result.is_ok() {
            super::list_spans::Freshness::Accepted
        } else {
            super::list_spans::Freshness::Refused
        };
        capture.finish(
            freshness,
            now.saturating_sub(since),
            after.saturating_sub(now),
        );
    }
    if let Some(phases) = phases {
        refusals().freshness.observe(phases, result.is_err());
    }
    let result = result.map_err(|reason| refusals().report(after, &reason));
    let failed = result.is_err();
    let sending = Instant::now();
    let sent = if let Some(pending) = pending {
        let phases = debug_capture.unwrap().finish(
            queue.unwrap(),
            pending.apply,
            render_elapsed.unwrap(),
            proof_started.unwrap().elapsed(),
        );
        // Marker separates reader work from encoding and reply transport.
        send(stream, &(), MAX_REPLY)
            .and_then(|()| send(stream, &debug_phases::Packet { result, phases }, MAX_REPLY))
    } else {
        send(stream, &result, MAX_REPLY)
    };
    let sending = spans::millis(sending.elapsed());
    refusals().spans.report(
        after,
        category,
        now.saturating_sub(since),
        after.saturating_sub(now),
        sending,
        failed || sent.is_err(),
    );
}

/// Tests stop a render here, on its committed state and before its first read.
#[cfg(test)]
mod hold {
    use super::{Arc, Config, Mutex, PathBuf};
    type Hold = Arc<dyn Fn(&str) + Send + Sync>;
    static HOLDS: Mutex<Vec<(PathBuf, Hold)>> = Mutex::new(Vec::new());

    /// Call `hold` with the command of every render for this socket.
    pub(super) fn set(c: &Config, hold: impl Fn(&str) + Send + Sync + 'static) {
        let mut holds = HOLDS.lock().unwrap();
        holds.push((c.socket.clone(), Arc::new(hold)));
    }
    /// How long reads of this socket waited for the log to be emptied.
    static WAITS: Mutex<Vec<(PathBuf, super::Duration)>> = Mutex::new(Vec::new());
    pub(super) fn waited(c: &Config, wait: Option<super::Duration>) {
        if let Some(wait) = wait {
            WAITS.lock().unwrap().push((c.socket.clone(), wait));
        }
    }
    #[cfg(target_os = "linux")]
    pub(super) fn waits(c: &Config) -> Vec<super::Duration> {
        let waits = WAITS.lock().unwrap();
        let own = waits.iter().filter(|w| w.0 == c.socket);
        own.map(|w| w.1).collect()
    }
    pub(super) fn during(c: &Config, command: &str) {
        let holds = HOLDS.lock().unwrap();
        let hold = holds.iter().find(|h| h.0 == c.socket).map(|h| h.1.clone());
        drop(holds);
        if let Some(hold) = hold {
            hold(command);
        }
    }
}

#[cfg(test)]
mod tests;
