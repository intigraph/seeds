//! [`Backend`] on a quipu server, over HTTP (mode 2: a shared, remote store).
//!
//! Reads are SPARQL on `POST /query` (W3C results JSON, paged so the server's
//! row ceiling can never silently truncate a snapshot). Writes are ONE
//! SPARQL 1.1 Update on `POST /update` per batch, shaped as a compare-and-set:
//!
//! ```text
//! DELETE { GRAPH <g> { <seed> ?p ?o ... } }     every fact of every seed written
//! INSERT { GRAPH <g> { ...the new facts... } }
//! WHERE  { GRAPH <g> { <seed> schema:version N ... }     the versions the writer read
//!          FILTER NOT EXISTS { GRAPH <g> { <new> ?x ?y } }   what must not exist yet
//!          { <seed> ?p ?o } UNION ... UNION { } }
//! ```
//!
//! quipu runs an update under its store lock, so the `WHERE` clause is an
//! atomic precondition: if any seed moved, nothing matches and nothing is
//! written. quipu's `/update` returns no affected count, so seeds reads the
//! written seeds back and compares them with what it sent; a mismatch is a
//! conflict (exit 4), never a success.
//!
//! Two things measured while building this, both of which matter to anyone
//! running it:
//!
//! - quipu's `/update` evaluates `WHERE` only over REGISTERED named graphs. A
//!   precondition on an unregistered graph matches nothing, so a
//!   `FILTER NOT EXISTS` guard passes vacuously and a second create writes a
//!   duplicate. seeds therefore registers the project graph
//!   (`POST /graph/create`) before its first write.
//! - `/update` copies the whole store into an in-memory graph on every call,
//!   so its cost grows with the server's store. A seeds project on a dedicated
//!   quipu server is fine; pointing seeds at a large shared knowledge graph
//!   makes every write as expensive as that graph is big.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value as Json};

use crate::backend::{Backend, Ctx, Presence, WriteBatch};
use crate::error::{ErrorKind, Result, SdError};
use crate::model::{Fact, Obj, Seed, Snapshot};
use crate::validate::{self, escape_literal};
use crate::vocab::{self, term};

pub mod acquisition;
pub mod archive;
#[cfg(test)]
mod archive_tests;
mod ask_scope;
#[cfg(all(test, unix))]
mod ask_scope_tests;
mod brief;
#[cfg(test)]
mod comment_tests;
#[cfg(test)]
mod gateway_tests;
#[cfg(unix)]
mod graph_sets;
mod handshake;
pub mod history;
mod inbox;
mod message_listing;
#[cfg(test)]
mod message_store_tests;
#[cfg(test)]
mod message_tests;
#[cfg(test)]
mod moved_resolver_tests;
mod owner_query;
#[cfg(test)]
mod priority_tests;
mod projection;
#[cfg(unix)]
mod read_budget;
mod simple_show;
mod summary;
mod tls;

/// Apply the same opt-in host admission to every Quipu HTTP agent.
/// Credentials and endpoint restrictions remain the caller's responsibility.
pub(super) fn budgeted_agent_builder(builder: ureq::AgentBuilder) -> Result<ureq::AgentBuilder> {
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(not(unix))]
    if !matches!(
        std::env::var("ST_QUIPU_READS_PER_MINUTE"),
        Err(std::env::VarError::NotPresent)
    ) && !matches!(std::env::var("ST_QUIPU_READS_PER_MINUTE"), Ok(value) if value.trim() == "0")
    {
        return Err(SdError::refused(
            "local Quipu read budget requires Unix ledger locking",
        ));
    }
    #[cfg(unix)]
    {
        let enabled = read_budget::limit()
            .map_err(|e| SdError::refused(e.to_string()))?
            .is_some();
        builder = builder.middleware(read_budget::middleware);
        if enabled {
            // ureq follows redirects inside the middleware chain. Refuse that
            // uncharged second dispatch instead of claiming a per-request cap.
            // Recycled sockets can trigger an internal retry below middleware
            // (ureq unit::connect_inner). Disable pooling while the cap is on.
            builder = builder.redirects(0).max_idle_connections(0);
        }
    }
    Ok(builder)
}

/// An agent for one request with one attempt: no redirect is followed and no
/// pooled connection exists to retry on. The bearer and CA transport rules are
/// those of every other read.
pub(super) fn one_shot_agent(
    base: &str,
    has_bearer: bool,
    plain_http_ok: &[String],
    ca_file: Option<&std::path::Path>,
    ca_sha256: Option<&str>,
) -> Result<ureq::Agent> {
    require_token_transport(base, has_bearer, plain_http_ok)?;
    if ca_file.is_some() && !base.starts_with("https://") {
        return Err(SdError::refused(
            "a configured CA requires an HTTPS Quipu endpoint",
        ));
    }
    Ok(tls::builder(ca_file, ca_sha256)?
        .redirects(0)
        .max_idle_connections(0)
        .build())
}

/// Registry coverage failures are UNKNOWN, never an empty or recent-only inbox.
fn live_message_windows(project: &str, value: &Json) -> Result<Vec<String>> {
    let bad = || SdError::failed("live message window registry incomplete or malformed");
    if value
        .get("truncated")
        .is_some_and(|v| v != &Json::Bool(false))
        || value
            .get("has_more")
            .is_some_and(|v| v != &Json::Bool(false))
    {
        return Err(bad());
    }
    let rows = value
        .get("graphs")
        .and_then(Json::as_array)
        .ok_or_else(bad)?;
    if value
        .get("count")
        .is_some_and(|v| v.as_u64() != Some(rows.len() as u64))
    {
        return Err(bad());
    }
    let mut windows = BTreeSet::new();
    for row in rows {
        let iri = row.get("iri").and_then(Json::as_str).ok_or_else(bad)?;
        if !crate::message::is_window_of(project, iri) {
            continue;
        }
        match row.get("source") {
            Some(Json::Null) => (),
            Some(Json::String(_)) => continue, // Attached graphs are not writable local windows.
            _ => return Err(bad()),
        }
        match row.get("lifecycle") {
            Some(Json::Null) => (),
            Some(Json::String(state)) if state == "frozen" => continue,
            _ => return Err(bad()),
        }
        if !windows.insert(iri.to_owned()) {
            return Err(bad());
        }
    }
    Ok(windows.into_iter().collect())
}

/// Subjects per targeted read, one `UNION` branch each. A seed carries a few
/// dozen facts, so a chunk stays well under quipu's 10,000-row result cap (a
/// truncated answer is split anyway), and the branch count stays far below
/// the nesting that aborts quipu-server (2,000 branches, aegis-rq1afp).
const SUBJECTS_PER_READ: usize = 100;
/// Each advisory directive read, and all parent-link reads of one page
/// together, may take this long.
const DIRECTIVE_TIMEOUT: Duration = Duration::from_secs(2);

// Full seed bodies may be large. Keep each facts response smaller than the
// id-only discovery queries, which can still use 100 bound branches.
const FACT_SUBJECTS_PER_READ: usize = 10;

/// Subjects per facts read when a whole set is read in bulk
/// ([`RemoteBackend::read_all`], e.g. the active snapshot every create's
/// duplicate gate reads). Each read is one client round trip; the server
/// cost barely grows with the set (aegis-n0wc, 2026-11-27, kota: 10
/// subjects 0.02-0.03 s, 100 subjects 0.055 s / 2339 rows, 176 subjects
/// 0.068 s / 4113 rows), while at 10 per read a ~470-seed active set took 47
/// sequential reads, 3.9 s of an 11.9 s `sd create --dry-run`. A read quipu
/// truncates or times out is still halved ([`RemoteBackend::read_subjects`]).
const BULK_FACT_SUBJECTS_PER_READ: usize = 100;

/// Subjects per range of a subject listing: under quipu's 10,000-row cap, so a
/// full page is never also a truncated one.
const SUBJECT_PAGE: usize = 5000;

/// quipu's `/query` row cap. Its `truncated` flag is NOT in the W3C results
/// JSON seeds asks for (the standard shape has no field for it), so a capped
/// answer arrives looking complete. A read that may exceed the cap therefore
/// carries `LIMIT ROW_CAP` and takes a full answer as a truncated one.
const ROW_CAP: usize = 10_000;

/// Select recent subjects first so the evaluator can look up status, type
/// and identifier only for those subjects. Keep DISTINCT and LIMIT outside
/// the join: aliases can share an id and a recent subject may have reopened.
pub(super) fn closed_window_query(graph: &str, since: &str, limit: usize) -> String {
    format!(
        "SELECT DISTINCT ?id WHERE {{ GRAPH <{graph}> {{ \
         {{ ?s <{}> ?closed . FILTER(STR(?closed) >= \"{}\") }} \
         ?s <{}> \"closed\" ; <{}> ?id ; a <{}> . }} }} LIMIT {limit}",
        term::closed_at(),
        escape_literal(since),
        term::status(),
        term::identifier(),
        term::work_item()
    )
}

/// The classes of the subjects seeds writes into a project graph: seeds
/// (`schema:Action`) and their comments (`schema:Comment`). Every other IRI a
/// seed's facts mention (principals, shuttle runs, other seeds) is an
/// object, never a subject; a subject of any other class came from another
/// writer, and [`RemoteBackend::graph_facts`] still finds it by its count.
fn listed_classes() -> Vec<String> {
    vec![term::work_item(), term::comment()]
}

/// A read of every fact of `subjects` in `graph`: one bound pattern per
/// subject, joined by `UNION`.
fn subjects_query(graph: &str, subjects: &[&String]) -> String {
    let branches: Vec<String> = subjects
        .iter()
        .map(|s| format!("{{ BIND(<{s}> AS ?s) GRAPH <{graph}> {{ <{s}> ?p ?o }} }}"))
        .collect();
    format!(
        "SELECT ?s ?p ?o WHERE {{ {} }} LIMIT {ROW_CAP}",
        branches.join(" UNION ")
    )
}

/// A `/query` body answered as of transaction `tx`. A body that already names
/// a different transaction refuses: one pinned command never mixes states.
fn pin_query_body(body: &str, tx: u64) -> Result<String> {
    let mut value: Json = serde_json::from_str(body)
        .map_err(|_| SdError::failed("a pinned read has an unreadable query body"))?;
    let Some(object) = value.as_object_mut() else {
        return Err(SdError::failed(
            "a pinned read has an unreadable query body",
        ));
    };
    match object.get("tx") {
        None => {
            object.insert("tx".into(), json!(tx));
        }
        Some(found) if found.as_u64() == Some(tx) => {}
        Some(_) => {
            return Err(SdError::refused(
                "a pinned read asked for another transaction; nothing was sent",
            ))
        }
    }
    Ok(value.to_string())
}

/// Whether this process has already said that a snapshot needed the
/// full-scan fallback (said once, not per snapshot).
static FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);
/// Whether the unpinned-snapshot fallback (no usable `/watermark`) was logged.
static WATERMARK_FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);

/// Facts grouped by subject IRI.
type Facts = BTreeMap<String, Vec<Fact>>;

/// One combined seed or item-family read in the project and ephemeral graphs.
/// `subjects` is every subject found. `items` contains only seeds whose entire
/// comment family was selected, so only those establish comment absence.
#[derive(Debug, Default)]
struct ItemRead {
    items: BTreeSet<String>,
    subjects: BTreeSet<String>,
    main: Facts,
    eph: Facts,
}

impl ItemRead {
    /// Whether this read answers for `subject`: it was read, or it is a
    /// comment of a seed whose comments were all read.
    fn covers(&self, subject: &str) -> bool {
        self.subjects.contains(subject)
            || subject
                .rsplit_once("/comment/")
                .is_some_and(|(item, index)| {
                    index.parse::<u64>().is_ok() && self.items.contains(item)
                })
    }

    /// The facts of exactly `subjects`, if this read answers for every one of
    /// them; the shape [`RemoteBackend::subjects_facts`] returns.
    fn facts_of(&self, subjects: &BTreeSet<String>) -> Option<(Facts, Facts)> {
        if !subjects.iter().all(|s| self.covers(s)) {
            return None;
        }
        let pick = |facts: &Facts| -> Facts {
            subjects
                .iter()
                .filter_map(|s| facts.get(s).map(|f| (s.clone(), f.clone())))
                .collect()
        };
        Some((pick(&self.main), pick(&self.eph)))
    }
}

/// A read of `items` and every comment pointing at them, in both `graphs`:
/// per graph and item, one bound pattern for the item and one
/// `?s <comment_on> <item>` join for its comments, joined by `UNION`. `?g`
/// says which graph a row came from ("0" the project graph, "1" its
/// ephemeral graph). Measured on aegis-g51c (139 subjects, 845 facts): one
/// 0.07-0.16 s read, the same facts as the 17 reads it replaces.
fn item_family_query(graphs: &[String; 2], items: &[&String], comments: bool) -> String {
    let parent = term::comment_on();
    let mut branches = Vec::new();
    for (gi, g) in graphs.iter().enumerate() {
        for item in items {
            branches.push(format!(
                "{{ BIND(\"{gi}\" AS ?g) BIND(<{item}> AS ?s) GRAPH <{g}> {{ <{item}> ?p ?o }} }}"
            ));
            if comments {
                branches.push(format!(
                    "{{ BIND(\"{gi}\" AS ?g) GRAPH <{g}> {{ ?s <{parent}> <{item}> . ?s ?p ?o }} }}"
                ));
            }
        }
    }
    format!(
        "SELECT ?g ?s ?p ?o WHERE {{ {} }} LIMIT {ROW_CAP}",
        branches.join(" UNION ")
    )
}

/// The fixed work/log identity family; records stay out of work snapshots.
fn identity_graphs(graph: &str) -> BTreeSet<String> {
    let base = graph
        .strip_suffix("#operations-log")
        .or_else(|| {
            graph
                .contains('#')
                .then(|| graph.strip_suffix("-operations-log"))
                .flatten()
        })
        .unwrap_or(graph);
    let log = vocab::operations_graph(base);
    BTreeSet::from([
        base.to_string(),
        vocab::ephemeral_graph(base),
        vocab::archive_graph(base),
        log.clone(),
        vocab::ephemeral_graph(&log),
        vocab::archive_graph(&log),
    ])
}

/// Bound archive families, including each selected item's comments.
fn archive_family_query(archive: &str, items: &[&String]) -> String {
    let parent = term::comment_on();
    let branches: Vec<String> = items
        .iter()
        .flat_map(|item| {
            [
                format!("{{ BIND(<{item}> AS ?s) GRAPH <{archive}> {{ <{item}> ?p ?o }} }}"),
                format!("{{ GRAPH <{archive}> {{ ?s <{parent}> <{item}> . ?s ?p ?o }} }}"),
            ]
        })
        .collect();
    format!(
        "SELECT ?s ?p ?o WHERE {{ {} }} LIMIT {ROW_CAP}",
        branches.join(" UNION ")
    )
}

/// Every subject a write's checks read: the seeds it writes or removes, the
/// seeds their new edges point at (the dangling-edge check), the seeds its
/// comments and comment removals hang off (which graph each lives in), and
/// the comments themselves (for the read-back).
fn batch_subjects(batch: &WriteBatch) -> BTreeSet<String> {
    let mut ids: BTreeSet<&str> = BTreeSet::new();
    for w in &batch.seeds {
        ids.insert(&w.seed.id);
        ids.extend(w.seed.blocked_on.iter().map(String::as_str));
    }
    ids.extend(batch.delete_seeds.iter().map(|(id, _)| id.as_str()));
    ids.extend(batch.comments.iter().map(|c| c.seed.as_str()));
    ids.extend(batch.delete_comments.iter().map(|(s, _)| s.as_str()));
    let mut out: BTreeSet<String> = ids.into_iter().map(vocab::item_iri).collect();
    out.extend(
        batch
            .comments
            .iter()
            .map(|c| vocab::comment_iri(&c.seed, c.index)),
    );
    out.extend(
        batch
            .delete_comments
            .iter()
            .map(|(s, i)| vocab::comment_iri(s, *i)),
    );
    out
}

/// A project stored as a named graph on a quipu server.
pub struct RemoteBackend {
    #[cfg(unix)]
    graph_sets: Option<graph_sets::Mode>,
    #[cfg(unix)]
    owner_pin: Option<super::cli::OwnerPin>,
    base: String,
    graph: String,
    token: Option<String>,
    read_token: Option<String>,
    owner_snapshots: bool,
    /// Signs writes on the paths quipu accepts signed (aegis-bys8d1); those
    /// then carry no bearer.
    signer: Option<std::sync::Arc<super::attest::Signer>>,
    /// The store id every signed request names (`quipu-write-v2`), read from
    /// the server's `/stats` (or bounded process-local metadata), pinned for
    /// this connection.
    /// `None` with a signer only under the explicit `v1-legacy` setting.
    audience: Option<String>,
    /// Custom trust roots always require a live store-identity read.
    cache_audience: bool,
    agent: ureq::Agent,
    /// Random, one per connection, and part of every write marker's name. Two
    /// processes that write the same thing in the same second must not share
    /// a marker: the one the guard refused would read the other's marker as
    /// proof that its own write landed.
    writer: String,
    graph_registered: bool,
    /// The project file's `[lanes]` caps (aegis-8dda.3).
    lane_caps: crate::model::LaneCapSettings,
    /// Only the explicitly admitted native settler keeps audit in the project.
    project_provenance: bool,
    ephemeral_registered: bool,
    /// The ephemeral graph was seen holding facts (an existence ASK said so,
    /// or this backend wrote to it). Only ever set: a later read of that graph
    /// then skips the existence ASK and reads it, which is what every read did
    /// before the ASK existed, so a stale `true` costs an empty read and never
    /// a missed or phantom seed. "Empty" is never remembered (aegis-r7k).
    ephemeral_seen: std::cell::Cell<bool>,
    /// What the last [`Backend::snapshot_items`] read in one combined query,
    /// kept for the commit that follows it in the same command (see
    /// [`ItemRead`]). A commit takes it; it is never read twice.
    last_items: std::cell::RefCell<Option<ItemRead>>,
    // A command can read again after commit, e.g. close --suggest-next.
    command_writes: Option<BTreeSet<String>>,
    sent_receipt: Option<(String, crate::message::Message)>,
    /// Refuse, unsent, a write request larger than this many bytes.
    /// Scoped to one search call; never a cached readiness observation.
    require_substring: std::cell::Cell<bool>,
    search_deadline: std::cell::Cell<Option<std::time::Instant>>,
    max_write_bytes: usize,
    /// Refuse, unsent, a write nesting more guard clauses than this.
    max_write_clauses: usize,
    /// Subjects per page of a subject listing ([`SUBJECT_PAGE`]; smaller in
    /// tests, so a small graph still spans pages).
    subject_page: usize,
    /// The server is a read replica, and how stale its health answer said it
    /// was (aegis-0aua).
    replica: std::cell::OnceCell<super::replica::Staleness>,
    /// Every read query is answered as of this transaction
    /// ([`RemoteBackend::pin_reads`]); `None` reads current state.
    read_pin: std::cell::Cell<Option<u64>>,
}

/// Every request seeds sends to quipu names its client and carries the
/// process's structured write provenance (`X-Quipu-Agent`, `-Harness`,
/// `-Model`, `-Session`, `-Host`; see [`super::provenance`]).
/// The `/hybrid_search` body for [`RemoteBackend::directive_hints`].
fn directive_hints_input(text: &str, limit: usize) -> String {
    let sparql = format!(
        "SELECT ?s WHERE {{ ?s a ?t . FILTER(?t = <{}> && STRSTARTS(STR(?s), \"{}\")) }}",
        vocab::aegis("Directive"),
        vocab::aegis(crate::intake::OPERATOR_DIRECTIVE_PREFIX),
    );
    serde_json::json!({"query": text, "sparql": sparql, "limit": limit}).to_string()
}

/// (entity IRI, score) pairs from a `/hybrid_search` answer.
fn parse_directive_hints(body: &str) -> Result<Vec<(String, f64)>> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| SdError::failed(format!("directive hints: {e}")))?;
    let results = value
        .get("results")
        .and_then(|r| r.as_array())
        .ok_or_else(|| SdError::failed("directive hints: no results array"))?;
    Ok(results
        .iter()
        .filter_map(|r| {
            Some((
                r.get("entity")?.as_str()?.to_string(),
                r.get("score")?.as_f64()?,
            ))
        })
        .collect())
}

fn quipu_request(req: ureq::Request) -> ureq::Request {
    super::provenance::apply(req)
}

fn quipu_read_request(req: ureq::Request, operation: &str) -> ureq::Request {
    super::provenance::apply_read(req, operation)
}

pub(super) fn transport(url: &str, e: &ureq::Transport) -> SdError {
    let mut cause = std::error::Error::source(e);
    let mut timeout = false;
    while let Some(error) = cause {
        if let Some(io) = error.downcast_ref::<std::io::Error>() {
            if io.kind() == std::io::ErrorKind::PermissionDenied
                && io.to_string().starts_with("local Quipu read budget:")
            {
                return SdError::refused(io.to_string());
            }
            timeout |= matches!(
                io.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            );
        }
        cause = error.source();
    }
    SdError::new(
        ErrorKind::Unreachable,
        format!(
            "cannot reach quipu at {url}: {e}. seeds does not fall back to a local store, \
             because that would fork the ledger."
        ),
    )
    .with_details(json!({"category":if timeout {"TIMEOUT"} else {"TRANSPORT"}}))
}

/// Prefix of the error for a read quipu gave up on (HTTP 408 to `/query`).
/// A read changes nothing, so the failure is definite and the caller may ask
/// again for less.
const QUERY_TIMEOUT: &str = "quipu query timed out";

fn is_query_timeout(e: &SdError) -> bool {
    e.message.starts_with(QUERY_TIMEOUT)
}

/// Whether `/query` definitely refused a read (HTTP 4xx other than 408 and
/// 429): the server evaluated nothing it could answer, so a different read may
/// succeed. A 429 is load shedding, not a refusal: it is [`busy_error`].
fn is_query_refusal(e: &SdError) -> bool {
    e.message.starts_with("quipu /query failed (HTTP 4")
        && e.details.as_ref().map(|d| d["http_status"].as_u64()) != Some(Some(429))
}

/// Prefix of the error for a read quipu shed before starting it (HTTP 429,
/// or a background 408/503 carrying `Retry-After`) and still shed after its
/// one retry. It is its OWN class, never [`QUERY_TIMEOUT`]: the
/// server evaluated nothing, so asking again for less (narrowing, halving,
/// the long way round, a second gate pass) only adds load to a server that
/// already said it is full. Callers surface it; none asks again.
const QUERY_BUSY: &str = "quipu read not started (busy)";

/// `details.code` of a read quipu shed before starting it, beside the local
/// reader's `reader_starting`: both are [`ErrorKind::Busy`] (exit 9).
pub(crate) const READ_NOT_STARTED: &str = "read_not_started";

/// Whether a read failed because quipu was busy and never started it. Keyed
/// on the machine-readable kind and `details.code`, never on the message, so
/// a caller that rewords or wraps the message keeps the class.
pub(crate) fn is_query_busy(e: &SdError) -> bool {
    e.kind == ErrorKind::Busy
        && e.details
            .as_ref()
            .and_then(|d| d.get("code"))
            .and_then(Json::as_str)
            == Some(READ_NOT_STARTED)
}

/// The most a single HTTP 429 `Retry-After` makes a read wait.
const BUSY_WAIT_CAP: Duration = Duration::from_secs(5);
/// How many times a read answered HTTP 429 is asked again: one logical read
/// is at most two requests, the same as a 408 costs a gated caller
/// (0.39 sent six through the vocabulary gate).
const BUSY_RETRIES: usize = 1;

/// `wait` plus up to half of it again, chosen by `permille` (0..1000), so
/// readers shed together do not come back together. Never earlier than the
/// server asked.
fn with_jitter(wait: Duration, permille: u64) -> Duration {
    wait + wait * u32::try_from(permille.min(999)).unwrap_or(0) / 2000
}

/// [`with_jitter`] with fresh entropy (the midpoint if none is available).
fn jittered(wait: Duration) -> Duration {
    let mut b = [0u8; 2];
    let permille =
        getrandom::getrandom(&mut b).map_or(500, |()| u64::from(u16::from_le_bytes(b)) % 1000);
    with_jitter(wait, permille)
}

/// How long a 429's `Retry-After` (delta seconds or an HTTP-date) asks a
/// reader to wait, capped at [`BUSY_WAIT_CAP`]. Absent or unreadable is 1s.
fn retry_after(value: Option<&str>, now: std::time::SystemTime) -> Duration {
    let Some(value) = value.map(str::trim) else {
        return Duration::from_secs(1);
    };
    let wait = if let Ok(seconds) = value.parse::<u64>() {
        Duration::from_secs(seconds)
    } else if let Some(at) = http_date(value) {
        at.duration_since(now).unwrap_or(Duration::ZERO)
    } else {
        Duration::from_secs(1)
    };
    wait.min(BUSY_WAIT_CAP)
}

/// An IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`, RFC 9110 5.6.7), the
/// form a `Retry-After` HTTP-date is sent in.
fn http_date(value: &str) -> Option<std::time::SystemTime> {
    let parts: Vec<&str> = value.split_whitespace().collect();
    let [_, day, month, year, clock, "GMT"] = parts.as_slice() else {
        return None;
    };
    let day: i64 = day.parse().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| m == month)? as i64
        + 1;
    let year: i64 = year.parse().ok()?;
    let hms: Vec<i64> = clock
        .split(':')
        .map(|n| n.parse().ok())
        .collect::<Option<_>>()?;
    let [h, m, sec] = hms.as_slice() else {
        return None;
    };
    if !(1..=31).contains(&day) || *h > 23 || *m > 59 || *sec > 60 {
        return None;
    }
    // Days from 1970-01-01 to the civil date (proleptic Gregorian).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = u64::try_from(days * 86400 + h * 3600 + m * 60 + sec).ok()?;
    Some(std::time::UNIX_EPOCH + Duration::from_secs(secs))
}

/// The error for a read quipu still shed with HTTP 429 after
/// [`BUSY_RETRIES`] waits: in the [`QUERY_BUSY`] class, so no caller narrows
/// or asks again.
fn busy_error(what: &str, response: ureq::Response) -> SdError {
    let code = response.status();
    let retries = if super::config::background_reads() {
        1
    } else {
        BUSY_RETRIES
    };
    let wait = retry_after(response.header("Retry-After"), std::time::SystemTime::now());
    let body: String = response
        .into_string()
        .unwrap_or_default()
        .chars()
        .take(500)
        .collect();
    let message = if super::config::background_reads() {
        format!("{QUERY_BUSY}: quipu {what} is busy (HTTP {code}); retry after {}s (after {retries} retries): {body}", wait.as_secs())
    } else {
        format!(
            "{QUERY_BUSY}: quipu {what} is busy (HTTP 429) after {BUSY_RETRIES} retry; retry after {}s: {body}",
            wait.as_secs()
        )
    };
    SdError::new(ErrorKind::Busy, message).with_details(json!({
        "code": READ_NOT_STARTED,
        "retryable": true,
        "http_status": code,
        "retry_after_s": wait.as_secs(),
        "retry_after_ms": u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
    }))
}

/// [`status_error`] for a read: a 429 that outlasted its retries is
/// [`busy_error`], never a refusal.
fn read_status_error(what: &str, code: u16, response: ureq::Response) -> SdError {
    if code == 429
        || (super::config::background_reads()
            && matches!(code, 408 | 503)
            && response.header("Retry-After").is_some())
    {
        return busy_error(what, response);
    }
    status_error(what, code, &response.into_string().unwrap_or_default())
}

fn status_error(what: &str, code: u16, body: &str) -> SdError {
    if code == 400 && body.contains("composed reads require plain current queries") {
        return SdError::refused("a bare --at number belongs to the legacy store; use --at owner-head or pass its at JSON");
    }
    if let Some((verdict, reason)) = attestation_verdict(code, body) {
        let hint = match verdict.as_str() {
            "skew" => {
                " This machine's clock is more than 5 minutes off the server's; fix the clock."
            }
            "unbound" => {
                " The server has no binding for this key and session: run `sd key show` and have \
                 your introducer run the `quipu attest register` line it prints."
            }
            "revoked" | "expired" => {
                " This key's binding is no longer valid: `sd key init` a new key and register it."
            }
            "replay" => " The server had already seen this request's nonce.",
            "scope" => {
                " The key is registered for trusting shares only, not for writing: have your \
                 introducer run `quipu attest allow-write <session>` on the quipu host."
            }
            "badsig" => {
                " The signature did not verify: the key file does not match the registered key."
            }
            _ => "",
        };
        // The server says WHICH check refused; the verdict alone does not
        // (aegis-wn3: "invalid" hid the #687 declared-identity check).
        let reason = reason.map(|r| format!(": {r}")).unwrap_or_default();
        if what == "/update" && verdict == "replay" {
            return SdError::new(
                ErrorKind::Indeterminate,
                "quipu /update refused a replay (HTTP 401). The first copy may have landed.",
            )
            .with_details(json!({"http_status": code}));
        }
        return SdError::failed(format!(
            "quipu {what}: signed write refused ({verdict}){reason}.{hint}"
        ))
        .with_details(json!({"http_status": code}));
    }
    let hint = if code == 401 || code == 403 {
        " The server wants a bearer token for writes: set SEEDS_QUIPU_TOKEN, or \
         [quipu] token_file in the config."
    } else {
        ""
    };
    let mut details = json!({"http_status": code});
    if what == "/resolve" && code == 400 {
        // Read before the message below cuts the body short.
        let typed = serde_json::from_str::<Json>(body).unwrap_or_default();
        if typed["code"] == GRAPH_MOVED_CODE {
            details["code"] = json!(GRAPH_MOVED_CODE);
        }
    }
    let body: String = body.chars().take(500).collect();
    SdError::failed(format!("quipu {what} failed (HTTP {code}): {body}{hint}"))
        .with_details(details)
}

/// The server answered, and refused this client's credential or its scope.
/// Not a transport failure, a server error or an unreadable answer.
fn refused_permission(e: &SdError) -> bool {
    e.details
        .as_ref()
        .and_then(|d| d["http_status"].as_u64())
        .is_some_and(|code| matches!(code, 401 | 403))
}

/// The `code` of quipu's typed refusal when a graph now lives in its own store.
const GRAPH_MOVED_CODE: &str = "graph_moved";

/// Whether `/resolve` refused because a graph moved ([`status_error`]).
fn refused_moved_graph(e: &SdError) -> bool {
    e.details
        .as_ref()
        .is_some_and(|d| d["code"] == GRAPH_MOVED_CODE)
}

/// The longest server reason sd repeats, in characters.
const REFUSAL_REASON_CHARS: usize = 200;

/// The verdict of a refused signed write, and the server's reason when it
/// gives one: quipu answers 401 with
/// `{"reason":"attestation_refused","verdict":...,"message":...}`.
///
/// The reason is server text going to a terminal, so it is cut to one line of
/// printable characters, at most [`REFUSAL_REASON_CHARS`].
fn attestation_verdict(code: u16, body: &str) -> Option<(String, Option<String>)> {
    if code != 401 {
        return None;
    }
    let v: Json = serde_json::from_str(body).ok()?;
    if v["reason"] != "attestation_refused" {
        return None;
    }
    let verdict = v["verdict"].as_str().unwrap_or("?").to_string();
    let reason = v["message"]
        .as_str()
        .map(|m| {
            m.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(REFUSAL_REASON_CHARS)
                .collect::<String>()
        })
        .filter(|m| !m.is_empty());
    Some((verdict, reason))
}

/// Retry only explicit transient responses to idempotent reads: a gateway
/// 502/503, and a 429 (load shedding) after its `Retry-After`, capped at
/// [`BUSY_WAIT_CAP`] and at most [`BUSY_RETRIES`] times. Never replay a write
/// or a transport/408 failure with an unknown cause.
fn retry_read(
    mut request: impl FnMut() -> std::result::Result<ureq::Response, Box<ureq::Error>>,
) -> std::result::Result<ureq::Response, Box<ureq::Error>> {
    if super::config::background_reads() {
        return retry_background_read(request, std::thread::sleep);
    }
    let delays = [1, 2, 4, 8];
    let mut attempt = 0;
    let mut busy = 0;
    loop {
        let result = request();
        match result.as_ref().map_err(|error| error.as_ref()) {
            Err(ureq::Error::Status(502 | 503, _)) if attempt < delays.len() => {
                std::thread::sleep(Duration::from_secs(delays[attempt]));
                attempt += 1;
            }
            Err(ureq::Error::Status(429, r)) if busy < BUSY_RETRIES => {
                std::thread::sleep(jittered(retry_after(
                    r.header("Retry-After"),
                    std::time::SystemTime::now(),
                )));
                busy += 1;
            }
            _ => return result,
        }
    }
}

/// Preserve single-attempt interactive reads on these endpoints.
// Callers match ureq status/transport variants directly.
#[allow(clippy::result_large_err)]
fn background_read_request(
    request: ureq::Request,
    body: Option<&[u8]>,
) -> std::result::Result<ureq::Response, ureq::Error> {
    let dispatch = || match body {
        Some(bytes) => request.clone().send_bytes(bytes).map_err(Box::new),
        None => request.clone().call().map_err(Box::new),
    };
    if super::config::background_reads() {
        retry_background_read(dispatch, std::thread::sleep).map_err(|e| *e)
    } else {
        dispatch().map_err(|e| *e)
    }
}

/// History/acquisition retain their total deadline across a background retry.
// Keep the same concrete HTTP error contract as background_read_request.
#[allow(clippy::result_large_err)]
fn background_read_until(
    request: ureq::Request,
    body: Option<&[u8]>,
    deadline: std::time::Instant,
) -> std::result::Result<ureq::Response, ureq::Error> {
    let dispatch = || {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(Box::new(ureq::Error::from(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "read deadline exhausted",
            ))));
        }
        match body {
            Some(bytes) => request
                .clone()
                .timeout(remaining)
                .send_bytes(bytes)
                .map_err(Box::new),
            None => request.clone().timeout(remaining).call().map_err(Box::new),
        }
    };
    if super::config::background_reads() {
        retry_background_read(dispatch, |wait| {
            std::thread::sleep(
                wait.min(deadline.saturating_duration_since(std::time::Instant::now())),
            )
        })
        .map_err(|e| *e)
    } else {
        background_read_request(request, body)
    }
}

/// Background reads have one shared retry budget, including mixed statuses.
fn retry_background_read(
    mut request: impl FnMut() -> std::result::Result<ureq::Response, Box<ureq::Error>>,
    mut sleep: impl FnMut(Duration),
) -> std::result::Result<ureq::Response, Box<ureq::Error>> {
    let result = request();
    if let Err(ureq::Error::Status(code, response)) = result.as_ref().map_err(|e| e.as_ref()) {
        if *code == 429 || (matches!(code, 408 | 503) && response.header("Retry-After").is_some()) {
            sleep(jittered(retry_after(
                response.header("Retry-After"),
                std::time::SystemTime::now(),
            )));
            return request();
        }
    }
    result
}

impl RemoteBackend {
    /// Hand the backend the project file's `[lanes]` caps (aegis-8dda.3).
    pub fn set_lane_cap_config(&mut self, caps: crate::model::LaneCapSettings) {
        self.lane_caps = caps;
    }

    pub(super) fn with_owner_snapshots(mut self, enabled: bool) -> Result<Self> {
        if enabled && !cfg!(unix) {
            return Err(SdError::refused("owner snapshots require a Unix client"));
        }
        self.owner_snapshots = enabled;
        Ok(self)
    }

    /// Read credentials are independent of write authentication and obey the same transport policy.
    pub fn with_read_token(
        mut self,
        token: Option<String>,
        plain_http_ok: &[String],
    ) -> Result<Self> {
        require_token_transport(&self.base, token.is_some(), plain_http_ok)?;
        self.read_token = token;
        Ok(self)
    }

    /// Connect to the quipu server at `base` (checked with `GET /health`).
    /// `plain_http_ok` is the user's `allow_plain_http_hosts`: hosts a token
    /// may reach over plain http.
    pub fn connect(
        base: &str,
        graph: &str,
        token: Option<String>,
        signer: Option<super::attest::Signer>,
        plain_http_ok: &[String],
    ) -> Result<Self> {
        Self::connect_with_ca(base, graph, token, signer, plain_http_ok, None, None)
    }

    /// All requests, including identity and signed writes, share these roots.
    /// Typed operator Directive targets, read with this client's own read
    /// principal. Bounded; an overflow or failure is an error, never empty.
    pub(crate) fn directive_typed_targets(&self) -> Result<std::collections::BTreeSet<String>> {
        use crate::directive_rank::{typed_query, Evidence, MAX_TYPED};
        #[cfg(unix)]
        if self.graph_sets.is_some() {
            return Err(SdError::refused(
                "directive typed read outside a composed board",
            ));
        }
        let mut evidence = Evidence::default();
        for target in
            self.directive_column(&typed_query(), "target", MAX_TYPED, DIRECTIVE_TIMEOUT)?
        {
            evidence.add_typed(&target);
        }
        Ok(evidence.targets)
    }

    /// The parent links of `children` in as few requests as the query size
    /// allows, all of them before `deadline`.
    fn directive_links(
        &self,
        children: &[String],
        deadline: Instant,
    ) -> Result<crate::directive_rank::Links> {
        use crate::directive_rank::{links_of, links_query, MAX_ROWS};
        let mut rows = Vec::new();
        for chunk in children.chunks(SUBJECTS_PER_READ) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(SdError::failed("directive rank link reads took too long"));
            }
            let query = links_query(&self.graph, chunk);
            rows.extend(self.directive_column(&query, "e", MAX_ROWS, left)?);
        }
        links_of(&rows)
    }

    /// One advisory SELECT of a single string column: no retries or fallback
    /// query, and time, byte and row bounds that refuse rather than truncate.
    fn directive_column(
        &self,
        query: &str,
        column: &str,
        max_rows: usize,
        timeout: Duration,
    ) -> Result<Vec<String>> {
        use crate::directive_rank::MAX_BYTES;
        use std::io::Read;
        let body = json!({"query": query}).to_string();
        let request = if let Some(token) = self.read_token.as_deref() {
            quipu_read_request(
                self.agent.post(&format!("{}/query", self.base)),
                "directive-rank",
            )
            .set("Authorization", &format!("Bearer {token}"))
        } else if self.signer.is_some() {
            super::provenance::apply_signed_read(
                self.signed_request("POST", "/query", "application/json", body.as_bytes())?,
                "directive-rank",
            )
        } else {
            quipu_read_request(
                self.agent.post(&format!("{}/query", self.base)),
                "directive-rank",
            )
        };
        let response = request
            .timeout(timeout)
            .set("Content-Type", "application/json")
            .set("Accept", "application/sparql-results+json")
            .send_string(&body)
            .map_err(|_| SdError::failed("directive rank read UNKNOWN"))?;
        let mut text = String::new();
        response
            .into_reader()
            .take(MAX_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|_| SdError::failed("directive rank response UNKNOWN"))?;
        if text.len() as u64 > MAX_BYTES {
            return Err(SdError::failed("directive rank byte bound"));
        }
        let (rows, truncated) = decode_select_general(&text)?;
        if truncated || rows.len() > max_rows {
            return Err(SdError::failed("directive rank row bound"));
        }
        rows.iter()
            .map(|row| match row.get(column) {
                Some(Obj::Str(v)) => Ok(v.clone()),
                _ => Err(SdError::failed("directive rank malformed row")),
            })
            .collect()
    }

    pub fn connect_with_ca(
        base: &str,
        graph: &str,
        token: Option<String>,
        signer: Option<super::attest::Signer>,
        plain_http_ok: &[String],
        ca_file: Option<&std::path::Path>,
        ca_sha256: Option<&str>,
    ) -> Result<Self> {
        Self::prepare(
            base,
            graph,
            token,
            signer,
            plain_http_ok,
            ca_file,
            ca_sha256,
        )?
        .check_health()
    }

    pub(super) fn prepare(
        base: &str,
        graph: &str,
        token: Option<String>,
        signer: Option<super::attest::Signer>,
        plain_http_ok: &[String],
        ca_file: Option<&std::path::Path>,
        ca_sha256: Option<&str>,
    ) -> Result<Self> {
        require_token_transport(base, token.is_some(), plain_http_ok)?;
        if ca_file.is_some() && !base.starts_with("https://") {
            return Err(SdError::refused(
                "a configured CA requires an HTTPS Quipu endpoint",
            ));
        }
        let agent = tls::agent(ca_file, ca_sha256)?;
        let mut b = Self {
            base: base.trim_end_matches('/').to_string(),
            graph: graph.to_string(),
            token,
            read_token: None,
            owner_snapshots: false,
            signer: signer.map(std::sync::Arc::new),
            audience: None,
            #[cfg(unix)]
            graph_sets: None,
            #[cfg(unix)]
            owner_pin: None,
            cache_audience: ca_file.is_none() && ca_sha256.is_none(),
            agent,
            writer: writer_id()?,
            graph_registered: false,
            lane_caps: Default::default(),
            project_provenance: false,
            ephemeral_registered: false,
            ephemeral_seen: std::cell::Cell::new(false),
            last_items: std::cell::RefCell::new(None),
            command_writes: None,
            sent_receipt: None,
            require_substring: std::cell::Cell::new(false),
            search_deadline: std::cell::Cell::new(None),
            max_write_bytes: super::config::DEFAULT_MAX_WRITE_BYTES,
            max_write_clauses: super::config::DEFAULT_MAX_WRITE_CLAUSES,
            subject_page: SUBJECT_PAGE,
            replica: Default::default(),
            read_pin: std::cell::Cell::new(None),
        };
        b.audience = b.resolve_audience()?;
        super::result::request_phase(false);
        Ok(b)
    }

    // Share the connection pool and signing identity, but never hand a
    // worker pending commit state or open another connection to probe it.
    fn duplicate_reader(&self) -> Self {
        Self {
            #[cfg(unix)]
            graph_sets: None,
            #[cfg(unix)]
            owner_pin: self.owner_pin.clone(),
            base: self.base.clone(),
            graph: self.graph.clone(),
            token: None,
            read_token: self.read_token.clone(),
            owner_snapshots: self.owner_snapshots,
            signer: self.signer.clone(),
            audience: self.audience.clone(),
            cache_audience: self.cache_audience,
            agent: self.agent.clone(),
            writer: self.writer.clone(),
            graph_registered: self.graph_registered,
            lane_caps: self.lane_caps.clone(),
            project_provenance: self.project_provenance,
            ephemeral_registered: self.ephemeral_registered,
            ephemeral_seen: self.ephemeral_seen.clone(),
            last_items: Default::default(),
            command_writes: None,
            sent_receipt: None,
            require_substring: self.require_substring.clone(),
            search_deadline: self.search_deadline.clone(),
            max_write_bytes: self.max_write_bytes,
            max_write_clauses: self.max_write_clauses,
            subject_page: self.subject_page,
            replica: self.replica.clone(),
            read_pin: self.read_pin.clone(),
        }
    }

    pub(super) fn check_health(self) -> Result<Self> {
        let mut b = self;
        // The health check is never signed (aegis-712c). Quipu settles a signed
        // read's nonce under its writer lock BEFORE dispatch, so a signed
        // `/health` queued every sd run behind writes (~1 s per run measured,
        // against ~40 us unsigned). Liveness and the replica staleness headers
        // do not depend on the signature; identity is still checked, and
        // refused with the server's own verdict, by the first signed request.
        // With a signer it still carries the signed-read declarations, so a
        // signing sd never declares an actor (the actor is the key's binding).
        let health = retry_read(|| {
            let request = b.agent.get(&format!("{}/health", b.base));
            let request = if b.signer.is_some() {
                super::provenance::apply_signed_read(request, "health")
            } else {
                quipu_read_request(request, "health")
            };
            request.call().map_err(Box::new)
        })
        .map_err(|e| *e);
        match health {
            Ok(response) => {
                b.observe_replica(&response);
                #[cfg(unix)]
                {
                    b.graph_sets = graph_sets::Mode::from_env(&b)?;
                }
                #[cfg(not(unix))]
                if std::env::var_os("SEEDS_GRAPH_SET_PROFILE").is_some() {
                    return Err(SdError::refused("graph-set pilot requires Unix"));
                }
                Ok(b)
            }
            Err(ureq::Error::Transport(t)) => Err(transport(&b.base, &t)),
            Err(ureq::Error::Status(code, r)) => Err(read_status_error("health check", code, r)),
        }
    }

    /// The store id to sign for (aegis-2idcev): this server's own `store_id`
    /// from its unauthenticated `/stats`, before anything is signed. Never a
    /// caller choice, and never a silent v1: a missing, unreadable or
    /// unpinned-mismatching id refuses the connection.
    fn resolve_audience(&self) -> Result<Option<String>> {
        use super::attest::{audience_ok, Audience};
        let Some(signer) = &self.signer else {
            return Ok(None);
        };
        let pin = match &signer.audience {
            Audience::LegacyV1 => return Ok(None),
            Audience::Store { pin } => pin,
        };
        let refuse = |why: String| {
            SdError::refused(format!(
                "not signing for {}: {why}. Signed writes are bound to the receiving store \
                 (quipu-write-v2); sd does not fall back to the audience-free v1. A server \
                 older than write-v2 needs signing_version = \"v1-legacy\" in \
                 ~/.config/seeds/config.toml.",
                self.base
            ))
        };
        // Reuse only store identity, never auth or replica freshness. A
        // replaced store rejects signatures naming the previous audience.
        if let Some(store_id) = self
            .cache_audience
            .then(|| handshake::get(&self.base))
            .flatten()
        {
            if pin.as_ref().is_some_and(|pin| pin != &store_id) {
                return Err(refuse(format!(
                    "cached store {store_id} disagrees with signing_store_id"
                )));
            }
            return Ok(Some(store_id));
        }
        let response = retry_read(|| {
            quipu_read_request(self.agent.get(&format!("{}/stats", self.base)), "stats")
                .call()
                .map_err(Box::new)
        })
        .map_err(|e| *e);
        let body = match response {
            Ok(r) => r
                .into_string()
                .map_err(|e| refuse(format!("reading /stats: {e}")))?,
            Err(ureq::Error::Transport(t)) => return Err(transport(&self.base, &t)),
            Err(ureq::Error::Status(code, _)) => {
                return Err(refuse(format!("GET /stats answered {code}")));
            }
        };
        let store_id = serde_json::from_str::<Json>(&body)
            .ok()
            .and_then(|v| v["store_id"].as_str().map(str::to_owned))
            .ok_or_else(|| refuse("its /stats names no store_id".into()))?;
        if !audience_ok(&store_id) {
            return Err(refuse(
                "its /stats store_id is not a usable store id".into(),
            ));
        }
        if let Some(pin) = pin {
            if *pin != store_id {
                return Err(refuse(format!(
                    "it reports store {store_id}, but signing_store_id pins {pin}"
                )));
            }
        }
        if self.cache_audience {
            handshake::put(&self.base, &store_id);
        }
        Ok(Some(store_id))
    }

    /// The store id signed requests on this connection name, if any.
    pub fn signing_audience(&self) -> Option<&str> {
        self.audience.as_deref()
    }

    fn signed_request(
        &self,
        method: &str,
        path: &str,
        content_type: &str,
        body: &[u8],
    ) -> Result<ureq::Request> {
        let request = self.agent.request(method, &format!("{}{path}", self.base));
        let mut req = request.set("Content-Type", content_type);
        if let Some(signer) = &self.signer {
            req = req.set(
                super::attest::HEADER,
                &signer.header_now(method, path, content_type, body, self.audience.as_deref())?,
            );
        }
        Ok(req)
    }

    /// Identity returned by the protected binding selected by our signing key.
    /// No environment-provided actor participates in this request or decision.
    pub fn authenticated_identity(&self) -> Result<Json> {
        let signer = self
            .signer
            .as_ref()
            .ok_or_else(|| SdError::refused("identity requires an enrolled signing key"))?;
        let value: Json =
            serde_json::from_str(&self.post("/identity", "application/json", "{}", true)?)
                .map_err(|_| SdError::refused("invalid authenticated identity response"))?;
        let principal = value["principal"]
            .as_str()
            .filter(|p| !p.is_empty() && p.len() <= 2048 && !p.chars().any(char::is_control));
        if value["authenticated"] != true
            || value["auth_class"] != "attested_session"
            || value["key_id"] != signer.key_id()
            || value["session"] != signer.session
            || principal.is_none()
        {
            return Err(SdError::refused(
                "identity response does not match the signing key/session",
            ));
        }
        Ok(value)
    }

    /// The server URL.
    pub fn url(&self) -> &str {
        &self.base
    }

    fn observe_replica(&self, response: &ureq::Response) {
        if let Some(r) = super::replica::Staleness::from_headers(|name| response.header(name)) {
            let _ = self.replica.set(r);
        }
    }

    /// Staleness from the first response that identifies a replica.
    pub fn replica(&self) -> Option<&super::replica::Staleness> {
        self.replica.get()
    }

    /// Cap write requests at `bytes` (see [`Backend::max_write_bytes`]).
    #[must_use]
    pub fn with_max_write_bytes(mut self, bytes: usize) -> Self {
        self.max_write_bytes = bytes;
        self
    }

    /// Cap the guard clauses one write may nest (see
    /// [`Backend::max_write_clauses`]).
    #[must_use]
    pub fn with_max_write_clauses(mut self, clauses: usize) -> Self {
        self.max_write_clauses = clauses;
        self
    }

    pub(super) fn pin_haul_reads(&mut self, at: Option<u64>) -> Result<()> {
        if self.read_pin.get().is_none() {
            if let Some(tx) = match at {
                Some(tx) => Some(tx),
                None => self.watermark()?,
            } {
                self.pin_reads(tx);
            }
        }
        self.read_pin
            .get()
            .ok_or_else(|| SdError::refused("ready --hauls requires a pinned snapshot"))?;
        Ok(())
    }

    /// Answer every read query as of transaction `at`, so a pinned read
    /// (`--at`) can use the scoped reads ([`Backend::read_pin`]) instead of a
    /// whole-graph snapshot. A pinned backend is for reads only: a write
    /// refuses. Graph-set reads keep their own routing and stay unpinned.
    pub(crate) fn pin_reads(&mut self, at: u64) {
        #[cfg(unix)]
        if self.graph_sets.is_some() {
            return;
        }
        self.read_pin.set(Some(at));
    }

    /// Run `read` against current state, whatever this backend is pinned to.
    fn unpinned<T>(&self, read: impl FnOnce() -> T) -> T {
        let pin = self.read_pin.replace(None);
        let out = read();
        self.read_pin.set(pin);
        out
    }

    fn post(&self, path: &str, content_type: &str, body: &str, auth: bool) -> Result<String> {
        self.send(path, content_type, body, auth)
            .map_err(|(_, e)| e)
    }

    /// POST, and say whether a failure leaves the outcome UNKNOWN: a
    /// transport error (the request may have reached the server) or a 5xx
    /// (the server or a proxy failed, possibly after the write), or a replay
    /// refusal that tells us nothing about the first copy.
    fn send(
        &self,
        path: &str,
        content_type: &str,
        body: &str,
        auth: bool,
    ) -> std::result::Result<String, (bool, SdError)> {
        let pinned;
        let body = match self.read_pin.get() {
            Some(_) if auth || path != "/query" => {
                return Err((
                    false,
                    SdError::refused("a read pinned with --at cannot write; nothing was sent"),
                ))
            }
            Some(tx) => {
                pinned = pin_query_body(body, tx).map_err(|e| (false, e))?;
                pinned.as_str()
            }
            None => body,
        };
        #[cfg(unix)]
        if let Some(pin) = &self.owner_pin {
            return self.owner_query(pin, body).map_err(|e| (false, e));
        }
        let search_remaining = self
            .search_deadline
            .get()
            .map(|deadline| {
                deadline
                    .checked_duration_since(std::time::Instant::now())
                    .ok_or_else(|| {
                        (
                            false,
                            SdError::failed(
                                "UNKNOWN: remote search client deadline exhausted; no retry",
                            ),
                        )
                    })
            })
            .transpose()?;
        #[cfg(unix)]
        if let Some(mode) = &self.graph_sets {
            return if search_remaining.is_some() {
                Err((
                    false,
                    SdError::refused("bounded search is unavailable for graph-set reads"),
                ))
            } else if path == "/query" {
                mode.query(self, body).map_err(|e| (false, e))
            } else {
                Err((
                    false,
                    SdError::refused(
                        "graph-set pilot refuses this unjournaled endpoint; no fallback",
                    ),
                ))
            };
        }
        let url = format!("{}{path}", self.base);
        let request = self.agent.post(&url);
        let read = !auth && matches!(path, "/query" | "/resolve");
        let bearer_read = read && self.read_token.is_some();
        let background_read =
            read && search_remaining.is_none() && super::config::background_reads();
        let request = if bearer_read {
            quipu_read_request(request, path.trim_start_matches('/')).set(
                "Authorization",
                &format!("Bearer {}", self.read_token.as_deref().unwrap()),
            )
        } else if self.signer.is_some() {
            // ureq appends X- headers. Keep the background template unsigned
            // so each attempt carries only its own fresh attestation.
            let signed = if background_read {
                request
            } else {
                self.signed_request("POST", path, content_type, body.as_bytes())
                    .map_err(|e| (false, e))?
            };
            if read {
                // aegis-dnw: a signed read still declares its source/operation.
                super::provenance::apply_signed_read(signed, path.trim_start_matches('/'))
            } else {
                super::provenance::apply_signed(signed)
            }
        } else if read {
            quipu_read_request(request, path.trim_start_matches('/'))
        } else {
            quipu_request(request)
        };
        let mut req = request
            .set("Content-Type", content_type)
            .set("Accept", "application/sparql-results+json");
        let require_substring = path == "/query" && !auth && self.require_substring.get();
        if require_substring {
            req = req.set("X-Quipu-Require-Substring", "v6");
        }
        if auth && self.signer.is_none() {
            match &self.signer {
                // A signed write carries the attestation and never the bearer.
                Some(s) if super::attest::SIGNED_PATHS.contains(&path) => {
                    let header = s
                        .header_now(
                            "POST",
                            path,
                            content_type,
                            body.as_bytes(),
                            self.audience.as_deref(),
                        )
                        .map_err(|e| (false, e))?;
                    req = req.set(super::attest::HEADER, &header);
                }
                _ => {
                    if let Some(t) = &self.token {
                        req = req.set("Authorization", &format!("Bearer {t}"));
                    }
                }
            }
        }
        super::result::request_phase(matches!(path, "/update" | "/graph/create"));
        let response = if let Some(remaining) = search_remaining {
            req.timeout(remaining).send_string(body)
        } else if background_read {
            retry_read(|| {
                let mut attempt = req.clone();
                if let Some(signer) = self.signer.as_ref().filter(|_| !bearer_read) {
                    let header = signer
                        .header_now(
                            "POST",
                            path,
                            content_type,
                            body.as_bytes(),
                            self.audience.as_deref(),
                        )
                        .map_err(|e| {
                            Box::new(ureq::Error::from(std::io::Error::other(e.to_string())))
                        })?;
                    attempt = attempt.set(super::attest::HEADER, &header);
                }
                attempt.send_string(body).map_err(Box::new)
            })
            .map_err(|error| *error)
        } else if path == "/query" && !auth && (self.signer.is_none() || bearer_read) {
            retry_read(|| req.clone().send_string(body).map_err(Box::new)).map_err(|error| *error)
        } else {
            req.send_string(body)
        };
        if let Ok(r) | Err(ureq::Error::Status(_, r)) = &response {
            self.observe_replica(r);
        }
        match response {
            Ok(r) if require_substring && r.header("X-Quipu-Substring-Index") != Some("v6") => Err((false,
                SdError::refused("remote title+description/full search requires the supported complete substring index; server did not acknowledge readiness, refusing a snapshot fallback"))),
            Ok(r) => r.into_string().map_err(|e| {
                (
                    true,
                    SdError::failed(format!("{}quipu {path}: reading the response: {e}", if search_remaining.is_some() { "UNKNOWN: search client deadline/response failure; no retry: " } else { "" })),
                )
            }),
            Err(ureq::Error::Status(400, r)) if require_substring => {
                let body = r.into_string().unwrap_or_default();
                if body.contains("substring contract cannot join a composed read") {
                    Err((false, SdError::refused("remote full-text search is unavailable for routed graphs: substring contract cannot join a composed read; refusing a snapshot fallback")))
                } else {
                    Err((false, status_error(path, 400, &body)))
                }
            }
            Err(error) if search_remaining.is_some() => Err((false, SdError::failed(format!(
                "UNKNOWN: remote search failed within client deadline ({} ms remaining at request start): {error}; no retry",
                search_remaining.map_or(0, |remaining| remaining.as_millis())
            )))),
            Err(ureq::Error::Transport(t)) => Err((true, transport(&self.base, &t))),
            // The server refused the body for its size before evaluating
            // it: definite, and the caller may split the write.
            Err(ureq::Error::Status(413, _)) => Err((
                false,
                SdError::refused(format!(
                    "{}: quipu {path} answered HTTP 413 to a {}-byte request; nothing was \
                     written. Lower SEEDS_MAX_WRITE_BYTES below the server's limit.",
                    crate::backend::TOO_LARGE,
                    body.len()
                )),
            )),
            Err(ureq::Error::Status(code @ (429 | 503 | 408), r))
                if !auth && matches!(path, "/query" | "/resolve") && super::config::background_reads()
                    && (code == 429 || r.header("Retry-After").is_some()) => {
                Err((false, busy_error(path, r)))
            }
            Err(ureq::Error::Status(408, r)) if path == "/query" => Err((
                false,
                SdError::failed(format!(
                    "{QUERY_TIMEOUT}: quipu {path} answered HTTP 408: {}",
                    r.into_string().unwrap_or_default()
                )).with_details(json!({"http_status": 408})),
            )),
            // Load shedding on a read, still 429 after its retry: definite
            // (nothing was evaluated) and in the busy class, never timeout.
            Err(ureq::Error::Status(429, r)) if path == "/query" && !auth && (self.signer.is_none() || bearer_read) => {
                Err((false, busy_error(path, r)))
            }
            // A write is never replayed blindly; a 429 stays a definite
            // refusal carrying its status (status_error's details).
            Err(ureq::Error::Status(code, r)) => {
                let error = status_error(path, code, &r.into_string().unwrap_or_default());
                Err((code >= 500 || error.kind == ErrorKind::Indeterminate, error))
            }
        }
    }

    /// Run a SELECT and return its bindings. An answer quipu cut short
    /// refuses (PARTIAL): the callers here (a triple count, an id's
    /// subjects, an item's claims, a legacy count) would otherwise read a
    /// short answer as the whole one. A caller that can use a short answer
    /// asks [`Self::select_marked`].
    fn select(&self, sparql: &str, at: Option<u64>) -> Result<Vec<BTreeMap<String, Obj>>> {
        let (rows, truncated) = self.select_marked(sparql, at)?;
        if truncated {
            return Err(SdError::failed(
                "quipu /query answer was truncated; a short answer is never read as a complete one",
            )
            .with_details(json!({"category":"PARTIAL"})));
        }
        Ok(rows)
    }

    /// [`Self::select`], also returning whether quipu cut the result short
    /// (its `truncated` flag): a short answer must never read as a complete one.
    fn select_marked(
        &self,
        sparql: &str,
        at: Option<u64>,
    ) -> Result<(Vec<BTreeMap<String, Obj>>, bool)> {
        let mut body = json!({ "query": sparql });
        if let Some(t) = at {
            body["tx"] = json!(t);
        }
        let text = self.post("/query", "application/json", &body.to_string(), false)?;
        match decode_select_typed(&text) {
            Some(decoded) => Ok(decoded),
            None => decode_select_general(&text),
        }
    }

    fn count(&self, graph: &str, at: Option<u64>) -> Result<usize> {
        let rows = self.select(
            &format!("SELECT (COUNT(*) AS ?n) WHERE {{ GRAPH <{graph}> {{ ?s ?p ?o }} }}"),
            at,
        )?;
        match rows.first().and_then(|r| r.get("n")) {
            Some(Obj::Int(n)) => Ok(usize::try_from(*n).unwrap_or(0)),
            Some(Obj::Str(s)) => s
                .parse()
                .map_err(|_| SdError::failed("quipu returned a non-numeric count")),
            _ => Ok(0),
        }
    }

    /// A scalar aggregate must be one nonnegative integer, never a missing
    /// row silently interpreted as an empty ledger.
    fn aggregate_number(&self, query: &str) -> Result<usize> {
        let (rows, truncated) = self.select_marked(query, None)?;
        if truncated || rows.len() != 1 {
            return Err(SdError::failed("quipu returned an incomplete aggregate"));
        }
        match rows[0].get("n") {
            Some(Obj::Int(n)) => usize::try_from(*n)
                .map_err(|_| SdError::failed("quipu returned a negative aggregate")),
            Some(Obj::Str(n)) => n
                .parse()
                .map_err(|_| SdError::failed("quipu returned a nonnumeric aggregate")),
            _ => Err(SdError::failed("quipu returned no aggregate value")),
        }
    }

    /// The project graph's facts, grouped by subject.
    fn facts(&self, at: Option<u64>) -> Result<BTreeMap<String, Vec<Fact>>> {
        self.graph_facts(&self.graph, at)
    }

    /// The project's ephemeral graph's facts, grouped by subject.
    fn ephemeral_facts(&self, at: Option<u64>) -> Result<BTreeMap<String, Vec<Fact>>> {
        self.graph_facts(&crate::vocab::ephemeral_graph(&self.graph), at)
    }

    /// The current facts of just these subjects, in the project graph and in
    /// its ephemeral graph. A write needs only the items it touches (their
    /// revisions, the targets of their edges, which graph each lives in), and
    /// reading the whole graph instead made every batch of a large push cost
    /// more than the last (aegis-w3k75d.15).
    fn subjects_facts(&self, subjects: &BTreeSet<String>) -> Result<(Facts, Facts)> {
        let mut main = Facts::new();
        let mut eph = Facts::new();
        if subjects.is_empty() {
            return Ok((main, eph));
        }
        let eph_graph = crate::vocab::ephemeral_graph(&self.graph);
        self.read_all(&self.graph, subjects, None, &mut main)?;
        if self.ephemeral_may_hold_facts()? {
            self.read_all(&eph_graph, subjects, None, &mut eph)?;
        }
        Ok((main, eph))
    }

    /// Whether the ephemeral graph may hold facts, so a read must look in it.
    /// An empty ephemeral graph needs one bounded existence check instead of
    /// an empty fact read for every hydration batch. An "empty" answer is not
    /// remembered, so a later read can observe new ephemeral work; a
    /// "holds facts" answer is (see [`RemoteBackend::ephemeral_seen`]).
    fn ephemeral_may_hold_facts(&self) -> Result<bool> {
        if self.ephemeral_seen.get() {
            return Ok(true);
        }
        let eph_graph = crate::vocab::ephemeral_graph(&self.graph);
        let body =
            json!({"query": format!("ASK {{ GRAPH <{eph_graph}> {{ ?s ?p ?o }} }}")}).to_string();
        let answer = self.post("/query", "application/json", &body, false)?;
        let holds = ask_answer(&eph_graph, &answer)?;
        if holds {
            self.ephemeral_seen.set(true);
        }
        Ok(holds)
    }

    /// Whether `graph` holds a fact matching `pattern`. Keep it to ONE triple
    /// pattern: quipu stops an ASK at its first match only then, and
    /// evaluates the whole pattern otherwise.
    fn graph_holds(&self, graph: &str, pattern: &str) -> Result<bool> {
        let body =
            json!({"query": format!("ASK {{ GRAPH <{graph}> {{ {pattern} }} }}")}).to_string();
        let answer = self.post("/query", "application/json", &body, false)?;
        ask_boolean(&answer).ok_or_else(|| {
            SdError::failed(format!(
                "the existence check on graph {graph} could not be completed: the ASK answer \
                 has no boolean: {}",
                answer.chars().take(200).collect::<String>()
            ))
        })
    }

    /// `items` and their comments the long way: find the comments in each
    /// graph, then read every subject [`FACT_SUBJECTS_PER_READ`] at a time,
    /// halving any read quipu truncates or gives up on.
    fn snapshot_items_bounded(&self, items: &BTreeSet<String>) -> Result<Snapshot> {
        let mut subjects = items.clone();
        for graph in self.both_graphs() {
            subjects.extend(self.subjects_pointing_at(&graph, &[term::comment_on()], items)?);
        }
        self.snapshot_of(&subjects)
    }

    /// `items` and all their comments in one read ([`item_family_query`]), or
    /// `None` when that read is not the right one: more items than one facts
    /// read holds, or an answer quipu truncated or gave up on. The caller then
    /// reads them the long way, which bounds and halves its reads.
    fn item_families(&self, items: &BTreeSet<String>) -> Result<Option<ItemRead>> {
        self.scoped_item_read(items, true)
    }

    /// Read both graphs together, retaining the seed preimage for commit.
    /// A seed-only read must never establish absence of unread comments.
    fn scoped_item_read(
        &self,
        items: &BTreeSet<String>,
        comments: bool,
    ) -> Result<Option<ItemRead>> {
        if items.is_empty() || items.len() > FACT_SUBJECTS_PER_READ {
            return Ok(None);
        }
        let graphs = self.both_graphs();
        let all: Vec<&String> = items.iter().collect();
        let (rows, truncated) =
            match self.select_marked(&item_family_query(&graphs, &all, comments), None) {
                Err(e) if is_query_timeout(&e) => return Ok(None),
                other => other?,
            };
        if truncated || rows.len() >= ROW_CAP {
            return Ok(None);
        }
        let mut read = ItemRead {
            items: if comments {
                items.clone()
            } else {
                BTreeSet::new()
            },
            ..ItemRead::default()
        };
        for mut r in rows {
            if let (Some(Obj::Str(g)), Some(Obj::Iri(s)), Some(Obj::Iri(p)), Some(o)) =
                (r.remove("g"), r.remove("s"), r.remove("p"), r.remove("o"))
            {
                let facts = if g == "1" {
                    &mut read.eph
                } else {
                    &mut read.main
                };
                facts.entry(s.clone()).or_default().push((p, o));
                read.subjects.insert(s);
            }
        }
        if !read.eph.is_empty() {
            self.ephemeral_seen.set(true);
        }
        Ok(Some(read))
    }

    /// A [`Snapshot`] of exactly `subjects` (plus nothing), current state,
    /// read from the project graph and its ephemeral graph like a whole
    /// snapshot is.
    fn snapshot_of(&self, subjects: &BTreeSet<String>) -> Result<Snapshot> {
        let (main, eph) = self.subjects_facts(subjects)?;
        Ok(Snapshot::from_graphs(&main, &eph))
    }

    /// The ids of the work items closed at or after `since`, in both graphs;
    /// `None` when a discovery read is truncated or at the row cap (the
    /// caller then falls back, or treats the read as unbounded).
    fn closed_since_ids(&self, since: Option<&str>) -> Result<Option<BTreeSet<String>>> {
        self.closed_since_ids_within(since, None)
    }

    /// [`Self::closed_since_ids`] for a caller that only wants the ids when
    /// there are at most `cap` of them. Each graph is asked for at most
    /// `cap + 1` DISTINCT ids, so an over-cap window costs a few dozen rows
    /// instead of every id closed in the window (194 KB, 0.8-1.9 s on each
    /// `sd create`). `None` means the same as before: more than
    /// `cap` (or a truncated read), nothing to hydrate.
    fn closed_since_ids_capped(
        &self,
        since: Option<&str>,
        cap: usize,
    ) -> Result<Option<BTreeSet<String>>> {
        Ok(self
            .closed_since_ids_within(since, Some(cap))?
            .filter(|ids| ids.len() <= cap))
    }

    fn closed_since_ids_within(
        &self,
        since: Option<&str>,
        cap: Option<usize>,
    ) -> Result<Option<BTreeSet<String>>> {
        // Over the cap is answered by cap + 1 distinct ids: DISTINCT, so an
        // alias subject repeating an id cannot hide one past the cap.
        let (select, limit) = match cap {
            Some(cap) => ("SELECT DISTINCT", (cap + 1).min(ROW_CAP)),
            None => ("SELECT", ROW_CAP),
        };
        let mut ids = BTreeSet::new();
        for graph in self.both_graphs() {
            let sparql = match (cap, since) {
                (Some(_), Some(date)) => closed_window_query(&graph, date, limit),
                _ => {
                    let time = since.map_or_else(String::new, |date| {
                        format!("FILTER(STR(?closed) >= \"{}\") ", escape_literal(date))
                    });
                    format!(
                        "{select} ?id WHERE {{ GRAPH <{graph}> {{ ?s <{}> \"closed\" ; <{}> ?closed ; <{}> ?id ; a <{}> . {time}}} }} LIMIT {limit}",
                        term::status(),
                        term::closed_at(),
                        term::identifier(),
                        term::work_item()
                    )
                }
            };
            let (rows, truncated) = self.select_marked(&sparql, None)?;
            if truncated || rows.len() >= limit {
                return Ok(None);
            }
            ids.extend(rows.into_iter().filter_map(|mut r| match r.remove("id") {
                Some(Obj::Str(id)) => Some(id),
                _ => None,
            }));
        }
        Ok(Some(ids))
    }

    /// The facts of the seeds with these ids (alias and ephemeral subjects
    /// included), no comments.
    fn snapshot_of_ids(&self, ids: &BTreeSet<String>) -> Result<Snapshot> {
        let all: Vec<&String> = ids.iter().collect();
        let mut subjects = BTreeSet::new();
        for graph in self.both_graphs() {
            for chunk in all.chunks(SUBJECTS_PER_READ) {
                self.subjects_with_ids(&graph, chunk, &mut subjects)?;
            }
        }
        self.snapshot_of(&subjects)
    }

    /// The subjects of `graph` holding a fact `?s <p> <o>` for any `p` in
    /// `predicates` and `o` in `objects`: one bound pattern per pair (an
    /// index lookup each), joined by `UNION`, at most [`SUBJECTS_PER_READ`]
    /// branches per read, a truncated read halved and asked again.
    fn subjects_pointing_at(
        &self,
        graph: &str,
        predicates: &[String],
        objects: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        let all: Vec<&String> = objects.iter().collect();
        let per = (SUBJECTS_PER_READ / predicates.len().max(1)).max(1);
        for chunk in all.chunks(per) {
            self.pointing_at(graph, predicates, chunk, &mut out)?;
        }
        Ok(out)
    }

    fn pointing_at(
        &self,
        graph: &str,
        predicates: &[String],
        objects: &[&String],
        out: &mut BTreeSet<String>,
    ) -> Result<()> {
        if objects.is_empty() {
            return Ok(());
        }
        let branches: Vec<String> = objects
            .iter()
            .flat_map(|o| {
                predicates
                    .iter()
                    .map(move |p| format!("{{ GRAPH <{graph}> {{ ?s <{p}> <{o}> }} }}"))
            })
            .collect();
        let sparql = format!(
            "SELECT ?s WHERE {{ {} }} LIMIT {ROW_CAP}",
            branches.join(" UNION ")
        );
        let (rows, truncated) = match self.select_marked(&sparql, None) {
            Err(e) if is_query_timeout(&e) && objects.len() > 1 => (Vec::new(), true),
            other => other?,
        };
        if truncated || rows.len() >= ROW_CAP {
            if objects.len() == 1 {
                return Err(SdError::failed(format!(
                    "quipu truncated the subjects pointing at {} even read alone; refusing \
                     to act on a partial view",
                    objects[0]
                )));
            }
            let (a, b) = objects.split_at(objects.len() / 2);
            self.pointing_at(graph, predicates, a, out)?;
            return self.pointing_at(graph, predicates, b, out);
        }
        out.extend(rows.into_iter().filter_map(|mut r| match r.remove("s") {
            Some(Obj::Iri(s)) => Some(s),
            _ => None,
        }));
        Ok(())
    }

    /// The work-item subjects of `graph` whose identifier is one of `ids`:
    /// one bound literal pattern per id, joined by `UNION`; a truncated or
    /// timed-out read is halved and asked again.
    fn subjects_with_ids(
        &self,
        graph: &str,
        ids: &[&String],
        out: &mut BTreeSet<String>,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let branches: Vec<String> = ids
            .iter()
            .map(|id| {
                format!(
                    "{{ GRAPH <{graph}> {{ ?s <{}> \"{}\" ; a <{}> }} }}",
                    term::identifier(),
                    escape_literal(id),
                    term::work_item()
                )
            })
            .collect();
        let sparql = format!(
            "SELECT ?s WHERE {{ {} }} LIMIT {ROW_CAP}",
            branches.join(" UNION ")
        );
        let (rows, truncated) = match self.select_marked(&sparql, None) {
            Err(e) if is_query_timeout(&e) && ids.len() > 1 => (Vec::new(), true),
            other => other?,
        };
        if truncated || rows.len() >= ROW_CAP {
            if ids.len() == 1 {
                return Err(SdError::failed(format!(
                    "quipu truncated the subjects of {} even read alone; refusing \
                     to act on a partial view",
                    ids[0]
                )));
            }
            let (a, b) = ids.split_at(ids.len() / 2);
            self.subjects_with_ids(graph, a, out)?;
            return self.subjects_with_ids(graph, b, out);
        }
        out.extend(rows.into_iter().filter_map(|mut r| match r.remove("s") {
            Some(Obj::Iri(s)) => Some(s),
            _ => None,
        }));
        Ok(())
    }

    fn vocabulary_query(&self) -> String {
        let eph = vocab::ephemeral_graph(&self.graph);
        let legacy = vocab::LEGACY_REVISION;
        // At most four tagged rows: bounded existence probes, never seed hydration.
        // Empty is not cached: another writer can add ephemeral facts immediately.
        format!(
            "SELECT ?probe WHERE {{ {{ BIND(\"complete\" AS ?probe) }} \
             UNION {{ SELECT (\"main_legacy\" AS ?probe) WHERE {{ GRAPH <{}> {{ ?s <{legacy}> ?r }} }} LIMIT 1 }} \
             UNION {{ SELECT (\"eph_legacy\" AS ?probe) WHERE {{ GRAPH <{eph}> {{ ?s <{legacy}> ?r }} }} LIMIT 1 }} \
             UNION {{ SELECT (\"eph_present\" AS ?probe) WHERE {{ GRAPH <{eph}> {{ ?s ?p ?o }} }} LIMIT 1 }} }} LIMIT 5",
            self.graph
        )
    }

    /// The graphs a snapshot reads: the project graph and its ephemeral graph.
    fn both_graphs(&self) -> [String; 2] {
        [
            self.graph.clone(),
            crate::vocab::ephemeral_graph(&self.graph),
        ]
    }

    /// The facts of every subject in `subjects`, in `graph`, as of `at`, read
    /// [`BULK_FACT_SUBJECTS_PER_READ`] at a time.
    fn read_all(
        &self,
        graph: &str,
        subjects: &BTreeSet<String>,
        at: Option<u64>,
        out: &mut Facts,
    ) -> Result<()> {
        let all: Vec<&String> = subjects.iter().collect();
        for chunk in all.chunks(BULK_FACT_SUBJECTS_PER_READ) {
            self.read_subjects(graph, chunk, at, out)?;
        }
        Ok(())
    }

    /// One read of `subjects` in `graph`, halved and retried when quipu
    /// reports the answer truncated.
    ///
    /// Shaped as a `UNION` of one bound pattern per subject, never
    /// `VALUES ?s { ... }`: quipu does not push a `VALUES` block into the
    /// pattern, so a `VALUES` read scanned the whole graph on every call
    /// (40 subjects: 6-9 s on a 28k-seed board), while each bound branch is
    /// an index lookup (the same 40: 0.02 s, the same rows).
    fn read_subjects(
        &self,
        graph: &str,
        subjects: &[&String],
        at: Option<u64>,
        out: &mut Facts,
    ) -> Result<()> {
        self.read_subjects_shaped(graph, subjects, at, out, subjects_query)
    }

    /// [`Self::read_subjects`] with the read's text built by `shape`, so a
    /// narrower read (aegis-10m) keeps the same halving and refusals.
    fn read_subjects_shaped(
        &self,
        graph: &str,
        subjects: &[&String],
        at: Option<u64>,
        out: &mut Facts,
        shape: fn(&str, &[&String]) -> String,
    ) -> Result<()> {
        if subjects.is_empty() {
            return Ok(());
        }
        let answer = self.select_marked(&shape(graph, subjects), at);
        // A read quipu gave up on is asked again in halves, like a truncated
        // one: a busy server times out a long read that halves answer.
        let (rows, truncated) = match answer {
            Err(e) if is_query_timeout(&e) && subjects.len() > 1 => (Vec::new(), true),
            other => other?,
        };
        let truncated = truncated || rows.len() >= ROW_CAP;
        if truncated {
            if subjects.len() == 1 {
                return Err(SdError::failed(format!(
                    "quipu truncated the facts of {} even read alone; refusing to act \
                     on a partial view",
                    subjects[0]
                )));
            }
            let (a, b) = subjects.split_at(subjects.len() / 2);
            self.read_subjects_shaped(graph, a, at, out, shape)?;
            return self.read_subjects_shaped(graph, b, at, out, shape);
        }
        for mut r in rows {
            if let (Some(Obj::Iri(s)), Some(Obj::Iri(p)), Some(o)) =
                (r.remove("s"), r.remove("p"), r.remove("o"))
            {
                out.entry(s).or_default().push((p, o));
            }
        }
        Ok(())
    }

    /// List matching subjects without a board-wide server-side sort.
    /// Full unordered pages split into disjoint ranges around an observed
    /// pivot. The pivot is retained once; both open ranges are read, so no
    /// ordering of the returned page is assumed. Only a short complete page
    /// proves a range exhausted. Duplicate-heavy pages still make progress
    /// because their pivot is excluded from both child ranges.
    fn subjects_where(&self, graph: &str, pattern: &str, at: Option<u64>) -> Result<Vec<String>> {
        self.subjects_scoped(&format!("GRAPH <{graph}> {{ {pattern} }}"), graph, at)
    }

    fn subjects_scoped(&self, pattern: &str, graph: &str, at: Option<u64>) -> Result<Vec<String>> {
        match self.subjects_keyset(pattern, graph, at)? {
            Some(found) => Ok(found),
            None => self.subjects_bisected(pattern, graph, at),
        }
    }

    /// The subjects matching `pattern`, read in key order one page after
    /// another (`STR(?s) > last ... ORDER BY STR(?s) LIMIT page`), or `None`
    /// to fall back to [`Self::subjects_bisected`].
    ///
    /// Bisection re-reads every full page after splitting it, and each page
    /// scans the whole pattern: on the live board `sd list --all` spent 33.6s
    /// in ~49 subject queries returning ~208k rows for 87,782 seeds. Ordered
    /// pages read each subject once (18 pages, 12.9s). A bounded `ORDER BY
    /// ... LIMIT` is a top-k quipu answers inside its sort budget. Only an
    /// ordered read quipu refuses (an HTTP 4xx such as that budget) or a page
    /// that cannot be trusted (out of order, not past the last key, no
    /// progress, an invalid binding) falls back to bisection. A 5xx, an
    /// unreachable server, a timeout, a truncated or undecodable answer is a
    /// real failure and is reported as it is: bisection would only ask the
    /// same failing server again and report something else (aegis-ek4.1).
    fn subjects_keyset(
        &self,
        pattern: &str,
        graph: &str,
        at: Option<u64>,
    ) -> Result<Option<Vec<String>>> {
        // Every ordered page scans the whole pattern, so its cost is per page:
        // use the largest page that is never also a truncated one (quipu's
        // 10,000-row cap), unless a smaller page was set (tests use tiny ones).
        let page = if self.subject_page < SUBJECT_PAGE {
            self.subject_page
        } else {
            ROW_CAP - 1
        };
        let mut out = BTreeSet::new();
        let mut lower: Option<String> = None;
        loop {
            let bound = lower
                .as_ref()
                .map(|l| format!("FILTER(STR(?s) > \"{}\") ", escape_literal(l)))
                .unwrap_or_default();
            let answer = self.select_marked(
                &format!(
                    "SELECT ?s WHERE {{ {pattern} FILTER(isIRI(?s)) {bound}}} \
                     ORDER BY STR(?s) LIMIT {page}",
                ),
                at,
            );
            let (rows, truncated) = match answer {
                Err(e) if is_query_refusal(&e) => return Ok(None),
                other => other?,
            };
            if truncated {
                return Err(SdError::failed(format!(
                    "quipu truncated an ordered subject page of {graph}; refusing a partial \
                     snapshot"
                )));
            }
            if rows.len() > page {
                return Ok(None);
            }
            let mut last: Option<String> = None;
            for row in &rows {
                let Some(Obj::Iri(subject)) = row.get("s") else {
                    return Ok(None);
                };
                if lower.as_ref().is_some_and(|l| subject <= l)
                    || last.as_ref().is_some_and(|l| subject < l)
                {
                    return Ok(None);
                }
                out.insert(subject.clone());
                last = Some(subject.clone());
            }
            if rows.len() < page {
                return Ok(Some(out.into_iter().collect()));
            }
            if last.is_none() || last == lower {
                return Ok(None);
            }
            lower = last;
        }
    }

    fn subjects_bisected(
        &self,
        pattern: &str,
        graph: &str,
        at: Option<u64>,
    ) -> Result<Vec<String>> {
        let mut out = BTreeSet::new();
        let mut ranges: Vec<(Option<String>, Option<String>)> = vec![(None, None)];
        while let Some((lower, upper)) = ranges.pop() {
            let mut bounds = String::new();
            if let Some(lower) = &lower {
                bounds += &format!("FILTER(STR(?s) > \"{}\") ", escape_literal(lower));
            }
            if let Some(upper) = &upper {
                bounds += &format!("FILTER(STR(?s) < \"{}\") ", escape_literal(upper));
            }
            let (rows, truncated) = self.select_marked(
                &format!(
                    "SELECT ?s WHERE {{ {pattern} FILTER(isIRI(?s)) {bounds}}} LIMIT {}",
                    self.subject_page,
                ),
                at,
            )?;
            if truncated || rows.len() > self.subject_page {
                return Err(SdError::failed(format!(
                    "quipu truncated a subject range of {graph}; refusing a partial snapshot"
                )));
            }
            let full = rows.len() == self.subject_page;
            let mut observed = BTreeSet::new();
            for row in rows {
                let Some(Obj::Iri(subject)) = row.get("s") else {
                    return Err(SdError::failed("quipu returned an invalid subject binding"));
                };
                if lower.as_ref().is_some_and(|bound| subject <= bound)
                    || upper.as_ref().is_some_and(|bound| subject >= bound)
                {
                    return Err(SdError::failed("quipu returned a subject outside its requested range; refusing a non-progressing snapshot"));
                }
                observed.insert(subject.clone());
            }
            if full {
                let pivot = observed
                    .iter()
                    .nth(observed.len() / 2)
                    .ok_or_else(|| SdError::failed("full subject page has no pivot"))?
                    .clone();
                out.insert(pivot.clone());
                ranges.push((Some(pivot.clone()), upper));
                ranges.push((lower, Some(pivot)));
            } else {
                out.extend(observed);
            }
        }
        Ok(out.into_iter().collect())
    }

    /// One graph's facts, grouped by subject, as of `at`: exactly the facts
    /// of a whole-graph read, without one.
    ///
    /// A whole-graph `ORDER BY ?s ?p ?o LIMIT/OFFSET` scan re-sorted every
    /// triple for every page (726k triples on a 28k-seed board: ~363 pages of
    /// ~5.4 s). Instead the subjects are listed by the classes seeds writes
    /// ([`listed_classes`], bound patterns, range-partitioned) and their facts read
    /// in [`SUBJECTS_PER_READ`] batches. The graph's triple count is the
    /// check: facts left over belong to subjects of no listed class (written
    /// by something other than seeds), and only then are those listed, with
    /// a full scan, so the answer equals the whole-graph read either way.
    fn graph_facts(&self, graph: &str, at: Option<u64>) -> Result<Facts> {
        self.graph_facts_listing(graph, at, &listed_classes())
            .map(|(facts, _)| facts)
    }

    /// [`Self::graph_facts`] over the subjects of `classes`, also returning
    /// how many subjects only the fallback scan found.
    fn graph_facts_listing(
        &self,
        graph: &str,
        at: Option<u64>,
        classes: &[String],
    ) -> Result<(Facts, usize)> {
        // Pin the snapshot: read the store's watermark once and issue every
        // read of it (count, listings, facts) at that transaction. Writes that
        // land meanwhile are not seen, so steady writes no longer turn into a
        // retried read that can still fail.
        if let Some(pin) = at.map_or_else(|| self.watermark(), |t| Ok(Some(t)))? {
            return self
                .graph_facts_pass(graph, Some(pin), classes)?
                .ok_or_else(|| {
                    SdError::failed(format!(
                        "quipu answered fewer facts of {graph} at transaction {pin} than it \
                         counted there (the server truncates results below the page size); \
                         refusing a short ledger"
                    ))
                });
        }
        // A server that names no watermark (older than /watermark, or an
        // empty store): read current state, and read again if it moved.
        for _attempt in 0..3 {
            if let Some(read) = self.graph_facts_pass(graph, None, classes)? {
                return Ok(read);
            }
        }
        Err(SdError::failed(
            "could not read a consistent snapshot of the remote graph (it kept changing, \
             or the server truncates results below the page size)",
        ))
    }

    /// One pass of [`Self::graph_facts_listing`] as of `at`: `None` when the
    /// facts read disagree with the graph's triple count (the graph changed
    /// between reads, which a pinned `at` rules out, or a read was capped).
    fn graph_facts_pass(
        &self,
        graph: &str,
        at: Option<u64>,
        classes: &[String],
    ) -> Result<Option<(Facts, usize)>> {
        let total = |f: &Facts| f.values().map(Vec::len).sum::<usize>();
        let expected = self.count(graph, at)?;
        let mut by_subject = Facts::new();
        if expected == 0 {
            return Ok(Some((by_subject, 0)));
        }
        let mut listed = BTreeSet::new();
        for class in classes {
            listed.extend(self.subjects_where(graph, &format!("?s a <{class}>"), at)?);
        }
        self.read_all(graph, &listed, at, &mut by_subject)?;
        let mut unlisted = 0;
        if total(&by_subject) < expected {
            let not_listed: String = classes
                .iter()
                .map(|c| format!("FILTER NOT EXISTS {{ ?s a <{c}> }} "))
                .collect();
            let others: BTreeSet<String> = self
                .subjects_where(graph, &format!("?s ?p ?o {not_listed}"), at)?
                .into_iter()
                .filter(|s| !listed.contains(s))
                .collect();
            unlisted = others.len();
            if unlisted > 0 && !FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "sd: {unlisted} subject(s) in {graph} are neither seeds nor comments \
                     (written by something else); finding them needs a full scan of the \
                     graph on every snapshot, which is slow on a large board"
                );
            }
            self.read_all(graph, &others, at, &mut by_subject)?;
        }
        Ok((total(&by_subject) == expected).then_some((by_subject, unlisted)))
    }

    /// The store's newest committed transaction (`GET /watermark`), read once
    /// to pin a snapshot. `None` when there is nothing to pin: an empty store
    /// (transaction 0 names no committed transaction), a server that does not
    /// serve the endpoint, an unusable answer, or graph-set reads (their
    /// transactions are the owner's, not this store's).
    fn watermark(&self) -> Result<Option<u64>> {
        #[cfg(unix)]
        if let Some(pin) = &self.owner_pin {
            return Ok(Some(pin.local_tx));
        }
        #[cfg(unix)]
        if self.graph_sets.is_some() {
            return Ok(None);
        }
        // Authenticate the GET as /query reads are: the read bearer when one
        // is configured, else a fresh attestation per attempt, so a deployment
        // that requires signed reads still pins its snapshots.
        let response = retry_read(|| {
            let request = match (self.read_token.as_deref(), &self.signer) {
                (Some(token), _) => quipu_read_request(
                    self.agent.get(&format!("{}/watermark", self.base)),
                    "watermark",
                )
                .set("Authorization", &format!("Bearer {token}")),
                (None, Some(_)) => super::provenance::apply_signed_read(
                    self.signed_request("GET", "/watermark", "", b"")
                        .map_err(|e| {
                            Box::new(ureq::Error::from(std::io::Error::other(e.to_string())))
                        })?,
                    "watermark",
                ),
                (None, None) => quipu_read_request(
                    self.agent.get(&format!("{}/watermark", self.base)),
                    "watermark",
                ),
            };
            request.call().map_err(Box::new)
        });
        let body = match response.map_err(|e| *e) {
            Ok(r) => r
                .into_string()
                .map_err(|e| SdError::failed(format!("reading quipu /watermark: {e}")))?,
            Err(ureq::Error::Transport(t)) => return Err(transport(&self.base, &t)),
            // Only a server that does not serve the endpoint (older than
            // /watermark) falls back to unpinned reads, said once per process.
            // A refusal (401/403) or a failing server is an error: falling back
            // would hide exactly the deployment the pin exists for.
            Err(ureq::Error::Status(code @ (404 | 405 | 501), _)) => {
                if !WATERMARK_FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
                    eprintln!(
                        "sd: quipu does not serve /watermark (HTTP {code}); reading snapshots \
                         unpinned (retried while writes land), which can fail under \
                         steady writes"
                    );
                }
                return Ok(None);
            }
            Err(ureq::Error::Status(code, r)) => {
                return Err(read_status_error("/watermark", code, r));
            }
        };
        Ok(parse_watermark(&body))
    }

    /// The old whole-graph read, kept as the reference the batched read is
    /// tested against.
    #[cfg(test)]
    fn graph_facts_scan(&self, graph: &str, at: Option<u64>) -> Result<Facts> {
        const PAGE: usize = 2000;
        for _attempt in 0..3 {
            let expected = self.count(graph, at)?;
            let mut by_subject: BTreeMap<String, Vec<Fact>> = BTreeMap::new();
            if expected == 0 {
                return Ok(by_subject);
            }
            let mut total = 0;
            let mut offset = 0;
            loop {
                let rows = self.select(
                    &format!(
                        "SELECT ?s ?p ?o WHERE {{ GRAPH <{graph}> {{ ?s ?p ?o }} }} \
                         ORDER BY ?s ?p ?o LIMIT {PAGE} OFFSET {offset}"
                    ),
                    at,
                )?;
                let n = rows.len();
                for mut r in rows {
                    if let (Some(Obj::Iri(s)), Some(Obj::Iri(p)), Some(o)) =
                        (r.remove("s"), r.remove("p"), r.remove("o"))
                    {
                        by_subject.entry(s).or_default().push((p, o));
                        total += 1;
                    }
                }
                if n < PAGE {
                    break;
                }
                offset += PAGE;
            }
            if total == expected {
                return Ok(by_subject);
            }
        }
        Err(SdError::failed("inconsistent scan"))
    }

    fn register_graph(&mut self, ephemeral: bool) -> Result<()> {
        #[cfg(unix)]
        if self.graph_sets.is_some() {
            self.graph_registered = true;
            self.ephemeral_registered = true;
            return Ok(());
        }

        if self.graph_registered && (!ephemeral || self.ephemeral_registered) {
            return Ok(());
        }
        // Create only what is missing. /graphs is an open read, so a client that
        // signs its writes (no bearer) can still write to graphs that exist;
        // /graph/create needs whatever write credential the server accepts.
        let existing = self.graph_iris();
        let missing = |g: &String| !existing.as_ref().is_some_and(|e| e.contains(g));
        let eph = crate::vocab::ephemeral_graph(&self.graph);
        let mut graphs = vec![self.graph.clone(), provenance_graph(&self.graph)];
        if ephemeral {
            graphs.push(eph.clone());
        }
        for g in graphs.iter().filter(|g| missing(g)) {
            // Creating a graph is idempotent, and a graph this write needs
            // must exist: any failure here stops the write.
            self.create_graph(g)?;
        }
        self.graph_registered = true;
        self.ephemeral_registered |= ephemeral;
        // Register the empty ephemeral sibling with the project. Quipu's
        // change feed refuses a graph IRI it has never seen, so a client that
        // follows both graphs of a new project failed until the first
        // ephemeral seed. Only a listing that lacks it proves it missing.
        if !ephemeral && existing.is_some() {
            if !missing(&eph) {
                self.ephemeral_registered = true;
            } else {
                match self.create_graph(&eph) {
                    Ok(()) => self.ephemeral_registered = true,
                    // This write does not use the sibling, so a server that
                    // will not let this client create it does not stop it.
                    // An ephemeral write still asks again, and still fails.
                    Err(e) if refused_permission(&e) => eprintln!(
                        "sd: this client may not create the project's empty ephemeral graph \
                         <{eph}>; the write continues without it ({})",
                        e.message
                    ),
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }

    fn create_graph(&self, graph: &str) -> Result<()> {
        let body = json!({ "graph": graph }).to_string();
        self.post("/graph/create", "application/json", &body, true)
            .map(|_| ())
    }

    fn signed_graphs(&self) -> Result<ureq::Response> {
        let request = || {
            self.signed_request("GET", "/graphs", "", b"")
                .map_err(|e| Box::new(ureq::Error::from(std::io::Error::other(e.to_string()))))
                .and_then(|r| {
                    super::provenance::apply_signed_read(r, "graphs")
                        .call()
                        .map_err(Box::new)
                })
        };
        let response = if super::config::background_reads() {
            retry_background_read(request, std::thread::sleep)
        } else {
            request()
        };
        response.map_err(|e| match *e {
            ureq::Error::Status(code, r) => read_status_error("graphs", code, r),
            ureq::Error::Transport(t) => transport(&self.base, &t),
        })
    }

    /// The server's registered graph IRIs, or `None` if it would not say (an
    /// older server, or any failure): then every graph is created, as before.
    fn graph_iris(&self) -> Option<std::collections::BTreeSet<String>> {
        #[cfg(unix)]
        if let Some(mode) = &self.graph_sets {
            return Some(mode.members().into_iter().collect());
        }

        let response = if self.signer.is_some() {
            self.signed_graphs().ok()?
        } else {
            retry_read(|| {
                quipu_read_request(self.agent.get(&format!("{}/graphs", self.base)), "graphs")
                    .call()
                    .map_err(Box::new)
            })
            .ok()?
        };
        let text = response.into_string().ok()?;
        let v: Json = serde_json::from_str(&text).ok()?;
        Some(
            v["graphs"]
                .as_array()?
                .iter()
                .filter_map(|g| g["iri"].as_str().map(str::to_string))
                .collect(),
        )
    }
}

/// Preserve the bearer-only transport gate. A signed non-bearer request has
/// exactly the exposure it had before the key-derived identity profile.
fn require_token_transport(base: &str, has_bearer: bool, plain_http_ok: &[String]) -> Result<()> {
    if has_bearer && !secure_enough(base) && !plain_http_allowed(base, plain_http_ok) {
        return Err(SdError::new(
            ErrorKind::Config,
            format!(
                "refusing to send a bearer token to {base} over plain http; use https (or a \
                 localhost server), or, if you trust the network path to it, add its host to \
                 [quipu] allow_plain_http_hosts in ~/.config/seeds/config.toml"
            ),
        ));
    }
    Ok(())
}

/// The host of an `http://` URL, lowercased: `(host:port, host)`. `None` for
/// any other scheme.
fn plain_http_host(url: &str) -> Option<(String, String)> {
    let u = url.trim().to_ascii_lowercase();
    let rest = u.strip_prefix("http://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .to_string();
    let bare = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|h| format!("{h}]"))
            .unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default().to_string()
    };
    Some((authority, bare))
}

/// Whether the user allowed a token to reach `url` over plain http: its host
/// (or host:port) is listed EXACTLY in `allowed`. Never a suffix match, so
/// `quipu.internal.example` does not admit `quipu.internal.example.evil.example.org`.
pub fn plain_http_allowed(url: &str, allowed: &[String]) -> bool {
    let Some((authority, bare)) = plain_http_host(url) else {
        return false;
    };
    !bare.is_empty()
        && allowed
            .iter()
            .map(|a| a.trim())
            .any(|a| a.eq_ignore_ascii_case(&authority) || a.eq_ignore_ascii_case(&bare))
}

/// `application/x-www-form-urlencoded` encoding of one value.
fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A name for one connection's writes, see [`RemoteBackend::writer`].
fn writer_id() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| SdError::failed(format!("cannot name this writer: {e}")))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// `(asserted + retracted, tx)` from quipu's `/update` report, or `None` for a
/// server that answers with no body (before quipu#411).
fn update_report(body: &str) -> Option<(u64, Option<u64>)> {
    let v: Json = serde_json::from_str(body).ok()?;
    let changed = v.get("asserted")?.as_u64()? + v.get("retracted")?.as_u64()?;
    Some((changed, v.get("tx").and_then(Json::as_u64)))
}

/// Whether a bearer may be sent to `url`: https anywhere, http only to this
/// machine.
pub fn secure_enough(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    if u.starts_with("https://") {
        return true;
    }
    let Some(rest) = u.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|h| format!("{h}]"))
            .unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default().to_string()
    };
    matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]")
}

/// The named graph a project's write provenance goes to (never exported).
pub use crate::vocab::provenance_graph;

/// Complete bounded W3C probe results only. The sentinel proves the query
/// produced a result; unknown, duplicate or truncated bindings refuse.
fn preflight_answer(body: &str) -> Result<(bool, bool, bool)> {
    let value: Json = serde_json::from_str(body).map_err(|_| invalid_preflight())?;
    preflight_value(&value)
}

fn invalid_preflight() -> SdError {
    SdError::failed("combined vocabulary/presence preflight incomplete or invalid")
        .with_details(json!({"category":"MALFORMED_RESPONSE"}))
}

fn preflight_value(value: &Json) -> Result<(bool, bool, bool)> {
    let invalid = invalid_preflight;
    if value.get("truncated") == Some(&Json::Bool(true)) {
        return Err(
            SdError::failed("combined vocabulary/presence preflight truncated")
                .with_details(json!({"category":"PARTIAL"})),
        );
    }
    if value
        .get("truncated")
        .is_some_and(|v| v != &Json::Bool(false))
    {
        return Err(invalid());
    }
    let rows = value["results"]["bindings"]
        .as_array()
        .ok_or_else(invalid)?;
    if rows.is_empty() || rows.len() > 4 {
        return Err(invalid());
    }
    let mut found = BTreeSet::new();
    for row in rows {
        let row = row.as_object().ok_or_else(invalid)?;
        if row.len() != 1 {
            return Err(invalid());
        }
        let term = row.get("probe").ok_or_else(invalid)?;
        if term["type"] != "literal"
            || term.get("xml:lang").is_some()
            || term
                .get("datatype")
                .is_some_and(|d| d != "http://www.w3.org/2001/XMLSchema#string")
        {
            return Err(invalid());
        }
        let tag = term["value"].as_str().ok_or_else(invalid)?;
        if !matches!(
            tag,
            "complete" | "main_legacy" | "eph_legacy" | "eph_present"
        ) || !found.insert(tag)
        {
            return Err(invalid());
        }
    }
    if !found.contains("complete") {
        return Err(invalid());
    }
    Ok((
        found.contains("main_legacy"),
        found.contains("eph_legacy"),
        found.contains("eph_present"),
    ))
}

/// The transaction a `/watermark` answer names, if it names a committed one.
fn parse_watermark(body: &str) -> Option<u64> {
    serde_json::from_str::<Json>(body).ok()?["watermark_tx"]
        .as_u64()
        .filter(|tx| (1..=i64::MAX as u64).contains(tx))
}

/// The JSON boolean of an ASK answer, or `None` when there is not one.
fn ask_boolean(body: &str) -> Option<bool> {
    serde_json::from_str::<Json>(body)
        .ok()?
        .get("boolean")?
        .as_bool()
}

/// The answer to the old-vocabulary ASK on `graph`, from the server's
/// response body. Fails closed: anything but a JSON boolean is an error,
/// never a "no".
fn ask_answer(graph: &str, body: &str) -> Result<bool> {
    ask_boolean(body).ok_or_else(|| {
        SdError::failed(format!(
            "the old-vocabulary check on graph {graph} could not be completed: the ASK \
                 answer has no boolean: {}",
            body.chars().take(200).collect::<String>()
        ))
    })
}

/// SPARQL JSON results decoded straight into rows, without building a
/// `serde_json::Value` tree for every response (aegis-ek4.1: on the live board
/// `sd list --all` spent most of its remaining client CPU allocating those
/// trees). Strings are borrowed unless escaped.
#[derive(serde::Deserialize)]
struct TypedAnswer<'a> {
    #[serde(borrow)]
    results: TypedResults<'a>,
    #[serde(default)]
    truncated: Option<bool>,
}

#[derive(serde::Deserialize)]
struct TypedResults<'a> {
    #[serde(borrow)]
    bindings: Vec<BTreeMap<std::borrow::Cow<'a, str>, TypedTerm<'a>>>,
}

#[derive(serde::Deserialize)]
struct TypedTerm<'a> {
    #[serde(rename = "type", borrow)]
    kind: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    value: std::borrow::Cow<'a, str>,
    #[serde(default, borrow)]
    datatype: Option<std::borrow::Cow<'a, str>>,
    #[serde(default, borrow, rename = "xml:lang")]
    lang: Option<std::borrow::Cow<'a, str>>,
}

/// The rows and truncation flag of a SELECT answer, or `None` when it is not
/// exactly the well-formed shape: the caller then decodes it the general way,
/// so every answer means what it meant before this fast path existed.
fn decode_select_typed(text: &str) -> Option<(Vec<BTreeMap<String, Obj>>, bool)> {
    let answer: TypedAnswer<'_> = serde_json::from_str(text).ok()?;
    let rows = answer
        .results
        .bindings
        .into_iter()
        .map(|row| {
            row.into_iter()
                .filter_map(|(k, t)| {
                    let obj = match t.kind.as_ref() {
                        "uri" => Obj::Iri(t.value.into_owned()),
                        "literal" | "typed-literal" => Obj::literal(
                            t.value.into_owned(),
                            t.datatype.as_deref(),
                            t.lang.as_deref(),
                        ),
                        _ => return None,
                    };
                    Some((k.into_owned(), obj))
                })
                .collect()
        })
        .collect();
    Some((rows, answer.truncated.unwrap_or(false)))
}

/// The general SELECT decode: any JSON, with the original tolerance of odd
/// rows and terms (skipped, not refused).
fn decode_select_general(text: &str) -> Result<(Vec<BTreeMap<String, Obj>>, bool)> {
    let v: Json = serde_json::from_str(text).map_err(|e| {
        SdError::failed(format!(
            "quipu /query returned something that is not JSON: {e}"
        ))
        .with_details(json!({"category":"MALFORMED_RESPONSE"}))
    })?;
    let Some(rows) = v["results"]["bindings"].as_array() else {
        return Err(SdError::failed(format!(
            "quipu /query did not return SPARQL results JSON: {}",
            text.chars().take(300).collect::<String>()
        ))
        .with_details(json!({"category":"MALFORMED_RESPONSE"})));
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut m = BTreeMap::new();
        if let Some(obj) = row.as_object() {
            for (k, t) in obj {
                if let Some(o) = term(t) {
                    m.insert(k.clone(), o);
                }
            }
        }
        out.push(m);
    }
    Ok((out, v["truncated"].as_bool().unwrap_or(false)))
}

fn term(t: &Json) -> Option<Obj> {
    let value = t["value"].as_str()?.to_string();
    match t["type"].as_str()? {
        "uri" => Some(Obj::Iri(value)),
        "literal" | "typed-literal" => Some(Obj::literal(
            value,
            t["datatype"].as_str(),
            t["xml:lang"].as_str(),
        )),
        _ => None,
    }
}

fn sparql_obj(o: &Obj) -> String {
    match o {
        Obj::Iri(i) => format!("<{i}>"),
        Obj::Str(s) => format!("\"{}\"", escape_literal(s)),
        Obj::Int(n) => format!("\"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>"),
        Obj::Lang { lexical, lang } => format!("\"{}\"@{lang}", escape_literal(lexical)),
        Obj::Typed { lexical, datatype } => {
            format!("\"{}\"^^<{datatype}>", escape_literal(lexical))
        }
    }
}

mod closed_children;
use closed_children::closed_children_guard;

// Routed reads need FROM even for a single owner. Bind the default graph
// structurally so literals and prefixes in custom ASK text stay intact.
fn split_blocker_query(query: &str, graph: &str) -> Result<String> {
    use spargebra::{algebra::QueryDataset, term::NamedNode, Query, SparqlParser};
    let mut parsed = SparqlParser::new()
        .parse_query(query)
        .map_err(|_| SdError::refused("cannot parse split blocker query"))?;
    let dataset = match &mut parsed {
        Query::Select { dataset, .. } | Query::Ask { dataset, .. } if dataset.is_none() => dataset,
        _ => {
            return Err(SdError::refused(
                "expected a blocker SELECT or ASK without its own dataset",
            ))
        }
    };
    *dataset = Some(QueryDataset {
        default: vec![
            NamedNode::new(graph).map_err(|_| SdError::usage("invalid blocker graph IRI"))?
        ],
        named: Some(vec![]),
    });
    Ok(parsed.to_string())
}

impl Backend for RemoteBackend {
    fn message_send(
        &mut self,
        ctx: &Ctx,
        window: &str,
        message: &crate::message::Message,
        source: &str,
    ) -> Result<(bool, u64)> {
        if !crate::message::is_window_of(&self.graph, window) {
            return Err(SdError::usage(format!(
                "{window} is not a message window of {}; nothing was sent",
                self.graph
            )));
        }
        let problems = message.problems();
        if !problems.is_empty() {
            return Err(SdError::usage(format!(
                "message not sent: {}",
                problems.join("; ")
            )));
        }
        self.sent_receipt = None;
        // The update registers every graph it asserts into. Its absence guard
        // sees an existing registered binding, including a prior week's delivery.
        let pg = provenance_graph(window);
        let bg = crate::message::binding_graph(&self.graph);
        let iri = crate::message::message_iri(&message.id);
        let write_iri = format!(
            "urn:seeds:write:{}",
            &crate::pendant::sha256(
                format!("{}\n{}\n{source}\n{iri}", ctx.now, ctx.actor).as_bytes()
            )[7..31]
        );
        let triples = |subject: &str, facts: &[Fact]| -> String {
            facts
                .iter()
                .map(|(p, o)| format!("<{subject}> <{p}> {} . ", sparql_obj(o)))
                .collect()
        };
        let record: Vec<Fact> = vec![
            (
                crate::vocab::RDF_TYPE.into(),
                Obj::Iri(crate::vocab::seeds("Write")),
            ),
            (crate::vocab::seeds("actor"), Obj::Str(ctx.actor.clone())),
            (crate::vocab::seeds("source"), Obj::Str(source.to_string())),
            (crate::vocab::seeds("at"), Obj::Str(ctx.now.clone())),
            (crate::vocab::seeds("wrote"), Obj::Iri(iri.clone())),
        ];
        let update = format!(
            "INSERT {{ GRAPH <{window}> {{ {} }} GRAPH <{pg}> {{ {} }} GRAPH <{bg}> {{ <{iri}> <{binding}> <{window}> }} }} WHERE {{ FILTER NOT EXISTS {{ GRAPH <{bg}> {{ <{iri}> <{binding}> ?original }} }} }}",
            triples(&iri, &message.facts()),
            triples(&write_iri, &record),
            binding = crate::message::binding_predicate()
        );
        let form = format!(
            "update={}&actor={}&source={}",
            form_encode(&update),
            form_encode(&ctx.actor),
            form_encode(source)
        );
        if form.len() > self.max_write_bytes {
            return Err(SdError::refused(format!(
                "{}: this message is {} bytes and the limit is {} (SEEDS_MAX_WRITE_BYTES); nothing was sent",
                crate::backend::TOO_LARGE,
                form.len(),
                self.max_write_bytes
            )));
        }
        match self.send("/update", "application/x-www-form-urlencoded", &form, true) {
            Ok(body) => match update_report(&body) {
                // asserted > 0 exactly when the absence guard matched.
                Some((changed, tx)) => {
                    match self.delivery_receipt(&message.id, window) {
                        Ok(Some((window, original))) if original.same_delivery(message) => {
                            self.sent_receipt = Some((window, original));
                            Ok((changed > 0, tx.unwrap_or(0)))
                        },
                        Ok(Some(_)) => Err(SdError::conflict("delivery key is already bound to a different message")),
                        other => Err(SdError::new(ErrorKind::Indeterminate, format!(
                            "message update returned but original delivery binding is unverified ({other:?}); do not assume delivery"))),
                    }
                },
                None => Err(SdError::new(
                    ErrorKind::Indeterminate,
                    format!(
                        "the server took the message write but did not report what it committed; \
                         check `sd msg show {}` before resending",
                        message.id
                    ),
                )),
            },
            Err((false, e)) => Err(e),
            Err((true, e)) => {
                // The request may have landed: look before saying anything.
                match self.delivery_receipt(&message.id, window) {
                    Ok(Some((window, original))) if original.same_delivery(message) => {
                        self.sent_receipt = Some((window, original));
                        eprintln!(
                            "sd: the server's response was lost ({}); a read-back shows the message landed",
                            e.message
                        );
                        Ok((true, 0))
                    }
                    Ok(Some(_)) => Err(SdError::conflict("delivery key is already bound to a different message")),
                    Ok(None) => Err(SdError::new(
                        ErrorKind::Indeterminate,
                        format!(
                            "the message's outcome is UNKNOWN: the response was lost ({}) and a \
                             read-back does not show {} yet. A resend with the same delivery key \
                             is safe: it cannot write a second copy.",
                            e.message, message.id
                        ),
                    )),
                    Err(read) => Err(SdError::new(
                        ErrorKind::Indeterminate,
                        format!(
                            "the message's outcome is UNKNOWN: the response was lost ({}) and the \
                             read-back failed ({}). A resend with the same delivery key is safe.",
                            e.message, read.message
                        ),
                    )),
                }
            }
        }
    }

    fn message_deliver(
        &mut self,
        ctx: &Ctx,
        window: &str,
        message: &crate::message::Message,
        source: &str,
    ) -> Result<(bool, u64, String, crate::message::Message)> {
        let (written, tx) = self.message_send(ctx, window, message, source)?;
        let (window, original) = self.sent_receipt.take().ok_or_else(|| {
            SdError::new(ErrorKind::Indeterminate, "message receipt is unverified")
        })?;
        Ok((written, tx, window, original))
    }

    fn message_inbox(
        &self,
        windows: &[String],
        recipient: &str,
        since: Option<&str>,
        limit: usize,
    ) -> Result<crate::message::Inbox> {
        inbox::collect(&self.graph, windows, recipient, since, limit, |q| {
            self.select_marked(q, None)
        })
    }

    fn message_ack(&mut self, ctx: &Ctx, window: &str, id: &str, recipient: &str) -> Result<bool> {
        crate::message::validate_ack(&self.graph, window, id, recipient)?;
        let iri = crate::message::message_iri(id);
        let s = vocab::SCHEMA;
        let (p, o) = crate::message::read_fact(&ctx.now);
        let update = format!("INSERT {{ GRAPH <{window}> {{ <{iri}> <{p}> {} }} }} WHERE {{ GRAPH <{window}> {{ <{iri}> a <{s}Message> ; <{s}recipient> <{}> . FILTER NOT EXISTS {{ <{iri}> <{s}dateRead> ?read }} }} }}", sparql_obj(&o), vocab::principal_iri(recipient));
        let form = format!(
            "update={}&actor={}&source={}",
            form_encode(&update),
            form_encode(&ctx.actor),
            form_encode("sd msg ack")
        );
        match self.send("/update", "application/x-www-form-urlencoded", &form, true) {
            Ok(body) => update_report(&body).map(|(n, _)| n > 0).ok_or_else(|| {
                SdError::new(
                    ErrorKind::Indeterminate,
                    "server did not report the ACK affected count",
                )
            }),
            Err((false, e)) => Err(e),
            Err((true, e)) => Err(SdError::new(
                ErrorKind::Indeterminate,
                format!(
                    "ACK outcome is UNKNOWN ({}); repeating the same ACK is safe",
                    e.message
                ),
            )),
        }
    }

    fn message_receipt(&self, id: &str) -> Result<Option<(String, crate::message::Message)>> {
        let bg = crate::message::binding_graph(&self.graph);
        let iri = crate::message::message_iri(id);
        let (rows, truncated) = self.select_marked(
            &format!(
                "SELECT ?window WHERE {{ GRAPH <{bg}> {{ <{iri}> <{}> ?window }} }} LIMIT 2",
                crate::message::binding_predicate()
            ),
            None,
        )?;
        if truncated || rows.len() > 1 {
            return Err(SdError::failed("ambiguous or truncated message binding"));
        }
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let window = match row.get("window") {
            Some(Obj::Iri(w)) if crate::message::is_window_of(&self.graph, w) => w.clone(),
            _ => return Err(SdError::failed("malformed message binding")),
        };
        let (rows, truncated) = self.select_marked(
            &format!("SELECT ?p ?o WHERE {{ GRAPH <{window}> {{ <{iri}> ?p ?o }} }} LIMIT 1000"),
            None,
        )?;
        if truncated || rows.len() >= 1000 {
            return Err(SdError::failed("truncated bound message"));
        }
        let mut facts = Vec::new();
        for row in rows {
            match (row.get("p"), row.get("o")) {
                (Some(Obj::Iri(p)), Some(o)) => facts.push((p.clone(), o.clone())),
                _ => return Err(SdError::failed("malformed bound message row")),
            }
        }
        let message = crate::message::Message::from_facts(&facts)
            .filter(|m| m.id == id)
            .ok_or_else(|| {
                SdError::failed("message binding points at a missing or malformed message")
            })?;
        Ok(Some((window, message)))
    }

    fn message_in_window(&self, window: &str, id: &str) -> Result<Option<crate::message::Message>> {
        let suffix = id.strip_prefix("msg-").unwrap_or("");
        if suffix.len() != 20 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(SdError::usage("invalid message id"));
        }
        if !crate::message::is_window_of(&self.graph, window) {
            return Err(SdError::usage("not a message window of this project"));
        }
        let iri = crate::message::message_iri(id);
        let (rows, truncated) = self.select_marked(
            &format!("SELECT ?p ?o WHERE {{ GRAPH <{window}> {{ <{iri}> ?p ?o }} }} LIMIT 1000"),
            None,
        )?;
        if truncated || rows.len() >= 1000 {
            return Err(SdError::failed(format!(
                "truncated message {id} in {window}"
            )));
        }
        let mut facts = Vec::new();
        for row in rows {
            match (row.get("p"), row.get("o")) {
                (Some(Obj::Iri(p)), Some(o)) => facts.push((p.clone(), o.clone())),
                _ => {
                    return Err(SdError::failed(format!(
                        "malformed message row for {id} in {window}"
                    )))
                }
            }
        }
        if facts.is_empty() {
            return Ok(None);
        }
        crate::message::Message::from_facts(&facts)
            .filter(|m| m.id == id)
            .map(Some)
            .ok_or_else(|| SdError::failed(format!("message {id} in {window} is malformed")))
    }

    fn message_mark_read(&mut self, ctx: &Ctx, window: &str, id: &str) -> Result<bool> {
        if !crate::message::is_window_of(&self.graph, window) {
            return Err(SdError::usage(format!(
                "{window} is not a message window of {}",
                self.graph
            )));
        }
        let s = crate::vocab::SCHEMA;
        let iri = crate::message::message_iri(id);
        let (p, o) = crate::message::read_fact(&ctx.now);
        let update = format!(
            "INSERT {{ GRAPH <{window}> {{ <{iri}> <{p}> {} . }} }} WHERE {{ GRAPH <{window}> {{ <{iri}> a <{s}Message> FILTER NOT EXISTS {{ <{iri}> <{s}dateRead> ?r }} }} }}",
            sparql_obj(&o)
        );
        let form = format!(
            "update={}&actor={}&source={}",
            form_encode(&update),
            form_encode(&ctx.actor),
            form_encode("sd msg read")
        );
        match self.send("/update", "application/x-www-form-urlencoded", &form, true) {
            Ok(body) => match update_report(&body) {
                Some((changed, _)) => Ok(changed > 0),
                None => Err(SdError::new(
                    ErrorKind::Indeterminate,
                    format!(
                        "the server did not report the read mark of {id}; check `sd msg show {id}`"
                    ),
                )),
            },
            Err((false, e)) => Err(e),
            // Marking read is idempotent (the guard keeps the first mark), so
            // the caller may simply repeat it; say so instead of guessing.
            Err((true, e)) => Err(SdError::new(
                ErrorKind::Indeterminate,
                format!(
                    "the read mark of {id} is UNKNOWN ({}); repeating `sd msg read {id}` is safe",
                    e.message
                ),
            )),
        }
    }

    fn message_windows(&self) -> Result<Vec<String>> {
        let response = if self.signer.is_some() {
            self.signed_graphs()?
        } else {
            retry_read(|| {
                quipu_read_request(self.agent.get(&format!("{}/graphs", self.base)), "graphs")
                    .call()
                    .map_err(Box::new)
            })
            .map_err(|e| SdError::failed(format!("message window registry unreadable: {e}")))?
        };
        let text = response
            .into_string()
            .map_err(|e| SdError::failed(format!("message window registry unreadable: {e}")))?;
        let value: Json = serde_json::from_str(&text)
            .map_err(|e| SdError::failed(format!("message window registry malformed: {e}")))?;
        live_message_windows(&self.graph, &value)
    }

    fn messages(
        &self,
        windows: &[String],
        recipient: Option<&str>,
    ) -> Result<Vec<crate::message::Message>> {
        let listing = self.message_listing(windows, recipient)?;
        if !listing.warnings.is_empty() {
            return Err(SdError::failed(listing.warnings.join("; ")));
        }
        Ok(listing.messages)
    }

    fn message_listing(
        &self,
        windows: &[String],
        recipient: Option<&str>,
    ) -> Result<crate::message::Listing> {
        for window in windows {
            if !crate::message::is_window_of(&self.graph, window) {
                return Err(SdError::usage(format!(
                    "{window} is not a message window of {}",
                    self.graph
                )));
            }
        }
        message_listing::collect(windows, recipient, None, |q| self.select_marked(q, None))
    }

    fn message_listing_since(
        &self,
        windows: &[String],
        recipient: Option<&str>,
        since: Option<&str>,
    ) -> Result<crate::message::Listing> {
        for window in windows {
            if !crate::message::is_window_of(&self.graph, window) {
                return Err(SdError::usage(format!(
                    "{window} is not a message window of {}",
                    self.graph
                )));
            }
        }
        message_listing::collect(windows, recipient, since, |q| self.select_marked(q, None))
    }

    fn message_unread_listing_since(
        &self,
        windows: &[String],
        recipient: Option<&str>,
        since: Option<&str>,
    ) -> Result<crate::message::Listing> {
        for window in windows {
            if !crate::message::is_window_of(&self.graph, window) {
                return Err(SdError::usage(format!(
                    "{window} is not a message window of {}",
                    self.graph
                )));
            }
        }
        message_listing::collect_unread(windows, recipient, since, |q| self.select_marked(q, None))
    }

    fn directive_rank_evidence(
        &self,
        candidates: &[Seed],
    ) -> Result<Option<crate::directive_rank::Evidence>> {
        use crate::directive_rank::{label_query, Evidence, MAX_ROWS};
        // A composed/pilot board cannot silently escape its declared dataset.
        #[cfg(unix)]
        if self.graph_sets.is_some() {
            return Ok(None);
        }
        // Separate bounds per read. Label or link evidence failing is UNKNOWN
        // for the whole signal; typed failing leaves it partial.
        let mut evidence = Evidence::default();
        let labels = label_query(&self.graph);
        for row in self.directive_column(&labels, "e", MAX_ROWS, DIRECTIVE_TIMEOUT)? {
            evidence.add_label(&row)?;
        }
        match self.directive_typed_targets() {
            Ok(targets) => evidence.targets.extend(targets),
            Err(_) => evidence.typed_unknown = true,
        }
        let deadline = Instant::now() + DIRECTIVE_TIMEOUT;
        evidence.climb(candidates, |children| {
            self.directive_links(children, deadline)
        })?;
        Ok(Some(evidence))
    }

    fn lane_cap_config(&self) -> crate::model::LaneCapSettings {
        self.lane_caps.clone()
    }

    fn lane_cap_graph(&self) -> Result<crate::model::LaneCapSettings> {
        let q = format!(
            "SELECT ?v WHERE {{ GRAPH <{}> {{ <{}> <{}> ?v }} }} LIMIT {}",
            self.graph,
            vocab::board_iri(&self.graph),
            term::lane_cap(),
            crate::model::LANE_CAP_FACTS_MAX + 1
        );
        let (rows, truncated) = self.select_marked(&q, None)?;
        if truncated || rows.len() > crate::model::LANE_CAP_FACTS_MAX {
            return Err(crate::model::lane_cap_facts_truncated());
        }
        let mut out = crate::model::LaneCapSettings::new();
        for row in rows {
            if let Some(Obj::Str(v)) = row.get("v") {
                crate::model::insert_lane_cap_fact(&mut out, v)?;
            }
        }
        Ok(out)
    }

    fn spec_change_ids(&self) -> Result<Vec<String>> {
        let graphs = [self.graph.clone(), vocab::ephemeral_graph(&self.graph)];
        let (rows, truncated) = self.select_marked(&spec_change_ids_query(&graphs), None)?;
        if truncated || rows.len() >= 501 {
            return Err(SdError::failed(
                "spec change read exceeded its bounded 500-item ceiling",
            ));
        }
        let mut ids = BTreeSet::new();
        for mut row in rows {
            match row.remove("id") {
                Some(Obj::Str(id)) if !id.is_empty() => {
                    ids.insert(id);
                }
                _ => return Err(SdError::failed("invalid spec change identity")),
            }
        }
        Ok(ids.into_iter().collect())
    }
    fn project_graph(&self) -> Option<&str> {
        Some(&self.graph)
    }
    fn blocker_requires_graph(&self) -> bool {
        #[cfg(unix)]
        if self.graph_sets.is_some() {
            return true;
        }
        self.owner_snapshots
    }

    fn blocker_query(
        &self,
        query: &str,
        graph: Option<&str>,
        at: Option<u64>,
    ) -> Result<serde_json::Value> {
        let mut body = json!({"query": query});
        if let Some(graph) = graph {
            crate::blockers::condition::validate_iri(graph)?;
            if self.blocker_requires_graph() {
                body["query"] = split_blocker_query(query, graph)?.into();
            } else {
                body["graph"] = graph.into();
            }
        }
        if let Some(at) = at {
            body["tx"] = at.into();
        }
        let text = self.post("/query", "application/json", &body.to_string(), false)?;
        serde_json::from_str(&text)
            .map_err(|_| SdError::failed("unreadable blocker query response"))
    }

    fn blocker_snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        if at.is_some() {
            return Err(SdError::refused(
                "external blocker discovery requires current state",
            ));
        }
        let mut subjects = BTreeSet::new();
        for graph in self.both_graphs() {
            for predicate in [
                crate::blockers::ledger_predicate(),
                crate::blockers::edge_predicate(),
            ] {
                subjects.extend(self.subjects_where(
                    &graph,
                    &format!("?s <{predicate}> ?state"),
                    None,
                )?);
            }
        }
        self.snapshot_of(&subjects)
    }
    fn list_page(&self, req: &crate::engine::ListReq) -> Result<Option<crate::engine::Page>> {
        self.list_summary(req).map(Some)
    }
    fn dependent_counts(&self, ids: &[String]) -> Result<Option<BTreeMap<String, usize>>> {
        self.incoming_counts(ids).map(Some)
    }
    fn hidden_kind_count(&self, req: &crate::engine::HiddenKindReq) -> Result<Option<usize>> {
        self.hidden_kind_summary(req).map(Some)
    }

    fn aggregate_count(
        &self,
        req: &crate::engine::CountReq,
    ) -> Result<Option<crate::engine::Count>> {
        self.count_summary(req).map(Some)
    }

    fn aggregate_stats(
        &self,
        ctx: &Ctx,
        req: crate::engine::StatsReq,
    ) -> Result<Option<crate::engine::Stats>> {
        self.stats_summary(ctx, req).map(Some)
    }
    fn search_page(
        &self,
        req: &crate::engine::SearchReq,
    ) -> Result<Option<crate::engine::SearchPage>> {
        // Like legacy historical search, use the pinned snapshot. The
        // substring index only describes current data.
        #[cfg(unix)]
        if self.owner_pin.is_some() {
            return Ok(None);
        }
        {
            for needle in crate::engine::search_terms(&req.query)? {
                if needle.contains('\0') || needle.chars().count() < 3 {
                    return Err(SdError::refused(
                    "remote title+description/full search requires at least three lowercase Unicode characters and no NUL; refusing an unindexed scan",
                ));
                }
            }
        }
        let mut req = req.clone();
        req.limit = Some(req.limit.unwrap_or(20));
        if !matches!(req.limit, Some(1..=100)) {
            return Err(SdError::usage(
                "remote search --limit must be in 1..=100 (default 20)",
            ));
        }
        let budget = super::config::search_timeout()?;
        struct DeadlineRestore<'a>(
            &'a std::cell::Cell<Option<std::time::Instant>>,
            Option<std::time::Instant>,
        );
        impl Drop for DeadlineRestore<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let previous_deadline = self
            .search_deadline
            .replace(Some(std::time::Instant::now() + budget));
        let _deadline_restore = DeadlineRestore(&self.search_deadline, previous_deadline);
        // RemoteBackend is not Sync (it already has per-call Cell state).
        // Restore the scoped requirement on all returns and unwinding, so
        // unrelated verbs retain their contract. Both search scopes require the index.
        struct Restore<'a>(&'a std::cell::Cell<bool>, bool);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let previous = self.require_substring.replace(true);
        let _restore = Restore(&self.require_substring, previous);
        {
            let text = self.post("/query", "application/json", r#"{"query":"ASK {}"}"#, false)?;
            let answer: Json = serde_json::from_str(&text)
                .map_err(|_| SdError::failed("invalid substring readiness response"))?;
            if answer["boolean"].as_bool() != Some(true) {
                return Err(SdError::failed("substring readiness control was not true"));
            }
        }
        self.search_summary(&req).map(Some)
    }

    fn presence(&self) -> Result<Option<Presence>> {
        let seed = format!("?s a <{}>", term::work_item());
        for graph in self.both_graphs() {
            if self.graph_holds(&graph, &seed)? {
                return Ok(Some(Presence::Seeds));
            }
        }
        if self.graph_holds(&self.graph, "?s ?p ?o")? {
            return Ok(Some(Presence::NoSeeds));
        }
        // A graph that does not exist reads exactly like an empty one, so
        // only the server's own list tells them apart.
        Ok(Some(match self.graph_iris() {
            Some(listed) if listed.contains(&self.graph) => Presence::Empty,
            Some(_) => Presence::Missing,
            None => Presence::Unlisted,
        }))
    }

    fn ledger_issue_count(&self) -> Result<(usize, u64)> {
        if let Some(count) = self.certified_ledger_issue_count()? {
            return Ok(count);
        }
        let graphs = self.both_graphs();
        let seeds = self.aggregate_number(&format!(
            "SELECT (COUNT(DISTINCT ?id) AS ?n) WHERE {{ {{ GRAPH <{}> {{ ?s a <{}> ; <{}> ?id . FILTER(isLiteral(?id) && sameTerm(?id, STR(?id))) }} }} UNION {{ GRAPH <{}> {{ ?s a <{}> ; <{}> ?id . FILTER(isLiteral(?id) && sameTerm(?id, STR(?id))) }} }} }}",
            graphs[0], term::work_item(), term::identifier(), graphs[1], term::work_item(), term::identifier()
        ))?;
        Ok((seeds, 0))
    }

    fn ledger_counts(&self) -> Result<(usize, usize, u64)> {
        let (seeds, tx) = self.ledger_issue_count()?;
        let graphs = self.both_graphs();
        let mut comments = 0;
        for graph in graphs {
            comments += self.aggregate_number(&format!(
                "SELECT (COUNT(DISTINCT ?s) AS ?n) WHERE {{ GRAPH <{graph}> {{ ?s a <{}> . FILTER EXISTS {{ ?s <{}> ?index FILTER({}) }} FILTER EXISTS {{ ?s <{}> ?parent FILTER(isIRI(?parent) && STRSTARTS(STR(?parent), \"{}item/\")) }} }} }}",
                term::comment(), term::comment_index(), summary::nonnegative_integer_guard("?index"), term::comment_on(), vocab::SEEDS_BASE
            ))?;
        }
        Ok((seeds, comments, tx))
    }

    fn routed_history_owner(&self) -> Result<Option<Json>> {
        #[cfg(unix)]
        if let Some(mode) = &self.graph_sets {
            let owner = mode.history_admit(self)?;
            super::result::admit_routed_history();
            return Ok(Some(owner));
        }
        if self.owner_snapshots {
            return Err(SdError::refused(
                "split history requires SEEDS_GRAPH_SET_PROFILE for the project owner",
            ));
        }
        Ok(None)
    }

    fn history_transaction_at_or_after(&self, probe: u64) -> Result<Option<u64>> {
        use std::io::Read as _;
        let since = probe.saturating_sub(1);
        if probe == 0 || probe > i64::MAX as u64 {
            return Err(SdError::failed("invalid history transaction probe"));
        }
        // A routed owner numbers its own transactions; never the legacy log.
        #[cfg(unix)]
        if let Some(mode) = &self.graph_sets {
            return mode.history_tx_at_or_after(self, probe);
        }
        let path = format!("/transactions?since={since}&limit=1");
        let response = retry_read(|| {
            quipu_read_request(
                self.agent.get(&format!("{}{path}", self.base)),
                "transactions",
            )
            .call()
            .map_err(Box::new)
        })
        .map_err(|e| match *e {
            ureq::Error::Transport(t) => transport(&self.base, &t),
            ureq::Error::Status(code, r) => {
                read_status_error("history transaction lookup", code, r)
            }
        })?;
        // One metadata row only. Never accept an ignored limit or a truncated
        // body as an empty feed, and never hydrate source transaction payloads.
        let mut body = Vec::new();
        response
            .into_reader()
            .take(65537)
            .read_to_end(&mut body)
            .map_err(|e| SdError::failed(format!("reading history transaction lookup: {e}")))?;
        if body.len() > 65536 {
            return Err(SdError::failed(
                "history transaction metadata byte cap exceeded",
            ));
        }
        let value: Json = serde_json::from_slice(&body)
            .map_err(|_| SdError::failed("invalid history transaction metadata"))?;
        let rows = value["transactions"]
            .as_array()
            .ok_or_else(|| SdError::failed("missing history transaction metadata"))?;
        if rows.len() > 1
            || value["count"].as_u64() != Some(rows.len() as u64)
            || value.get("error").is_some()
            || value
                .get("truncated")
                .is_some_and(|v| v != &Json::Bool(false))
        {
            return Err(SdError::failed(
                "incomplete or unbounded history transaction metadata",
            ));
        }
        rows.first()
            .map(|row| {
                row["id"]
                    .as_u64()
                    .filter(|tx| *tx >= probe && *tx <= i64::MAX as u64)
                    .ok_or_else(|| SdError::failed("invalid committed history transaction ID"))
            })
            .transpose()
    }

    fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        // A central watermark can advance on unrelated message writes. Pin a
        // separate reader so subsequent writes on this connection stay current.
        #[cfg(unix)]
        if self.owner_snapshots && self.graph_sets.is_none() && self.owner_pin.is_none() {
            if at.is_some() {
                return Err(SdError::refused(
                    "a split snapshot requires a qualified pin",
                ));
            }
            let mut reader = self.duplicate_reader();
            let pin = reader.pin_owner(&super::cli::At::OwnerHead)?;
            let at = Some(pin.local_tx);
            return Ok(Snapshot::from_graphs(
                &reader.facts(at)?,
                &reader.ephemeral_facts(at)?,
            ));
        }
        // One watermark for both graphs, so the project graph and its
        // ephemeral graph are read as of the same transaction.
        let pin = match at {
            Some(tx) => Some(tx),
            None => self.watermark()?,
        };
        let mut snap = Snapshot::from_graphs(&self.facts(pin)?, &self.ephemeral_facts(pin)?);
        snap.tx = at.unwrap_or(0);
        Ok(snap)
    }

    fn indexed_label_counts(&self, at: Option<u64>) -> Result<Option<Vec<(String, usize)>>> {
        let eph = vocab::ephemeral_graph(&self.graph);
        let fields = format!("?s a <{}> ; <{}> ?id ; <{}> ?label . FILTER(isLiteral(?id) && sameTerm(?id, STR(?id)))", term::work_item(), term::identifier(), term::label());
        // Snapshot::from_subjects retains the lexically last subject for
        // duplicate IDs. Match that rule before aggregating labels.
        let winner = |graph: &str| {
            format!("FILTER NOT EXISTS {{ GRAPH <{graph}> {{ ?later a <{}> ; <{}> ?id }} FILTER(STR(?later) > STR(?s)) }}", term::work_item(), term::identifier())
        };
        let main_winner = winner(&self.graph);
        let eph_winner = winner(&eph);
        let pattern = format!("{{ GRAPH <{}> {{ {fields} }} {main_winner} FILTER NOT EXISTS {{ GRAPH <{eph}> {{ ?shadow a <{}> ; <{}> ?id }} }} }} UNION {{ GRAPH <{eph}> {{ {fields} }} {eph_winner} }}", self.graph, term::work_item(), term::identifier());
        // Group before returning: no board-wide triple sort or hydration.
        let query = format!("SELECT ?label (COUNT(DISTINCT ?id) AS ?n) WHERE {{ {{ {pattern} }} FILTER(isLiteral(?label) && sameTerm(?label, STR(?label))) }} GROUP BY ?label LIMIT {ROW_CAP}");
        let (rows, truncated) = self.select_marked(&query, at)?;
        if truncated || rows.len() >= ROW_CAP {
            return Err(SdError::failed(
                "quipu truncated label counts; refusing a partial label list",
            ));
        }
        let mut counts = BTreeMap::new();
        for row in rows {
            let Some(Obj::Str(label)) = row.get("label") else {
                return Err(SdError::failed("quipu returned an invalid label"));
            };
            let count = match row.get("n") {
                Some(Obj::Int(n)) => usize::try_from(*n).ok(),
                Some(Obj::Str(n)) => n.parse().ok(),
                _ => None,
            }
            .filter(|n| *n > 0)
            .ok_or_else(|| SdError::failed("quipu returned an invalid label count"))?;
            if counts.insert(label.clone(), count).is_some() {
                return Err(SdError::failed("quipu returned duplicate label groups"));
            }
        }
        Ok(Some(counts.into_iter().collect()))
    }

    fn scoped_reads(&self) -> bool {
        true
    }

    fn read_pin(&self) -> Option<u64> {
        self.read_pin.get()
    }

    /// The named seeds and their comments: the seeds by IRI, the comments
    /// found by a bound `schema:parentItem` pattern per seed, in both graphs.
    fn snapshot_seed_at(&self, id: &str, at: Option<u64>) -> Result<Snapshot> {
        let subject = vocab::item_iri(id);
        let mut graphs = Vec::new();
        for graph in self.both_graphs() {
            let mut facts = Facts::new();
            // A single bound subject per graph. Truncation/timeout refuses;
            // neither a historical failure nor an absent item falls back to
            // graph_facts or a current-state answer.
            self.read_subjects(&graph, &[&subject], at, &mut facts)?;
            graphs.push(facts);
        }
        let mut snapshot = Snapshot::from_graphs(&graphs[0], &graphs[1]);
        snapshot.tx = at.unwrap_or(0);
        Ok(snapshot)
    }

    fn snapshot_seed_comments_at(&self, id: &str, at: u64) -> Result<Snapshot> {
        // Prove target visibility through the existing seed-only historical
        // seam. Do not make version-history probes hydrate comment families.
        let mut snapshot = self.snapshot_seed_at(id, Some(at))?;
        snapshot.get(id)?;
        let subject = vocab::item_iri(id);
        let (rows, truncated) = self.select_marked(
            &item_family_query(&self.both_graphs(), &[&subject], true),
            Some(at),
        )?;
        if truncated || rows.len() >= ROW_CAP {
            return Err(SdError::failed(
                "quipu truncated historical comments; view UNKNOWN, no fallback",
            ));
        }
        let mut graphs = [Facts::new(), Facts::new()];
        for mut row in rows {
            let (Some(Obj::Str(graph)), Some(Obj::Iri(s)), Some(Obj::Iri(p)), Some(o)) = (
                row.remove("g"),
                row.remove("s"),
                row.remove("p"),
                row.remove("o"),
            ) else {
                return Err(SdError::failed(
                    "quipu returned malformed historical comments; view UNKNOWN, no fallback",
                ));
            };
            let index = match graph.as_str() {
                "0" => 0,
                "1" => 1,
                _ => {
                    return Err(SdError::failed(
                        "quipu returned an unknown historical graph; view UNKNOWN, no fallback",
                    ))
                }
            };
            graphs[index].entry(s).or_default().push((p, o));
        }
        snapshot.comments = Snapshot::from_graphs(&graphs[0], &graphs[1]).comments;
        Ok(snapshot)
    }

    fn snapshot_items(&self, ids: &[String]) -> Result<Snapshot> {
        let items: BTreeSet<String> = ids.iter().map(|id| vocab::item_iri(id)).collect();
        if let Some(read) = self.item_families(&items)? {
            let snapshot = Snapshot::from_graphs(&read.main, &read.eph);
            *self.last_items.borrow_mut() = Some(read);
            return Ok(snapshot);
        }
        *self.last_items.borrow_mut() = None;
        self.snapshot_items_bounded(&items)
    }

    fn snapshot_seeds(&self, ids: &[String]) -> Result<Snapshot> {
        let items: BTreeSet<String> = ids.iter().map(|id| vocab::item_iri(id)).collect();
        if let Some(read) = self.scoped_item_read(&items, false)? {
            let snapshot = Snapshot::from_graphs(&read.main, &read.eph);
            *self.last_items.borrow_mut() = Some(read);
            return Ok(snapshot);
        }
        *self.last_items.borrow_mut() = None;
        self.snapshot_of(&items)
    }

    fn occupied_child_ids(&self, ids: &[String]) -> Result<BTreeSet<String>> {
        // Keep each request to 96 indexed lookups (16 IDs x six graphs).
        // VALUES does not constrain Quipu's scan of an unbound triple.
        // DISTINCT yields at most 16 rows, well below the unmarked row cap.
        let graphs = identity_graphs(&self.graph);
        let mut occupied = BTreeSet::new();
        for batch in ids.chunks(SUBJECTS_PER_READ / graphs.len()) {
            let candidates: BTreeMap<_, _> =
                batch.iter().map(|id| (vocab::item_iri(id), id)).collect();
            // Group by subject to keep the UNION evaluation stack shallow.
            // As in the commit guard, even a single partial fact counts.
            let mut branches = Vec::new();
            for subject in candidates.keys() {
                let family = graphs
                    .iter()
                    .map(|g| format!("{{ GRAPH <{g}> {{ <{subject}> ?p ?o }} }}"))
                    .collect::<Vec<_>>()
                    .join(" UNION ");
                branches.push(format!("{{ BIND(<{subject}> AS ?s) {{ {family} }} }}"));
            }
            let query = format!(
                "SELECT DISTINCT ?s WHERE {{ {} }}",
                branches.join(" UNION ")
            );
            for row in self.select(&query, None)? {
                let id = match row.get("s") {
                    Some(Obj::Iri(s)) => candidates.get(s),
                    _ => None,
                }
                .ok_or_else(|| SdError::failed("child ID reservation is UNKNOWN; no create"))?;
                occupied.insert((*id).clone());
            }
        }
        Ok(occupied)
    }

    fn id_reserved_elsewhere(&self, id: &str) -> Result<bool> {
        let mut graphs = identity_graphs(&self.graph);
        graphs.remove(&self.graph);
        graphs.remove(&vocab::ephemeral_graph(&self.graph));
        graphs.remove(&vocab::archive_graph(&self.graph));
        let subject = vocab::item_iri(id);
        let branches = graphs
            .iter()
            .map(|graph| format!("{{ GRAPH <{graph}> {{ <{subject}> ?p ?o }} }}"))
            .collect::<Vec<_>>()
            .join(" UNION ");
        let query = format!("ASK {{ {branches} }}");
        let body = self.post(
            "/query",
            "application/json",
            &json!({"query": query}).to_string(),
            false,
        )?;
        serde_json::from_str::<Json>(&body)
            .ok()
            .and_then(|v| v.get("boolean").and_then(Json::as_bool))
            .ok_or_else(|| SdError::failed("related-graph ID reservation is UNKNOWN; no create"))
    }

    /// One COUNT over the archive graph's seeds. A timeout is `None`
    /// (unknown), never zero.
    fn archived_count(&self) -> Result<Option<usize>> {
        let sparql = format!(
            "SELECT (COUNT(?s) AS ?n) WHERE {{ GRAPH <{}> {{ ?s a <{}> }} }}",
            vocab::archive_graph(&self.graph),
            term::work_item()
        );
        let rows = match self.select_marked(&sparql, None) {
            Err(e) if is_query_timeout(&e) || is_query_busy(&e) => return Ok(None),
            Err(e) => return Err(e),
            Ok((rows, _)) => rows,
        };
        Ok(rows
            .into_iter()
            .next()
            .and_then(|mut r| match r.remove("n") {
                Some(Obj::Int(n)) => usize::try_from(n).ok(),
                Some(Obj::Str(s)) => s.parse().ok(),
                _ => None,
            }))
    }

    /// The named seeds and their comments in the board archive graph
    /// (aegis-n0wc.1). Reads only that graph, bounded like every scoped read,
    /// and never replaces the live read a write retains as its preimage: an
    /// archived seed is read-only until it is unarchived.
    fn snapshot_archived(&self, ids: &[String]) -> Result<Snapshot> {
        if ids.is_empty() {
            return Ok(Snapshot::default());
        }
        let archive = vocab::archive_graph(&self.graph);
        let items: BTreeSet<String> = ids.iter().map(|id| vocab::item_iri(id)).collect();
        // One combined item-and-comments read, like a live show: a miss costs
        // a NOT_FOUND show exactly one request (aegis-83l read budget).
        if items.len() <= FACT_SUBJECTS_PER_READ {
            let all: Vec<&String> = items.iter().collect();
            let query = archive_family_query(&archive, &all);
            match self.select_marked(&query, None) {
                Err(e) if is_query_timeout(&e) => {}
                Err(e) => return Err(e),
                Ok((rows, truncated)) if !truncated && rows.len() < ROW_CAP => {
                    let mut facts = Facts::new();
                    for mut r in rows {
                        if let (Some(Obj::Iri(s)), Some(Obj::Iri(p)), Some(o)) =
                            (r.remove("s"), r.remove("p"), r.remove("o"))
                        {
                            facts.entry(s).or_default().push((p, o));
                        }
                    }
                    return Ok(Snapshot::from_graphs(&facts, &Facts::new()));
                }
                Ok(_) => {}
            }
        }
        // Too many, truncated or timed out: the long way, bounded and halved.
        let mut subjects = items.clone();
        subjects.extend(self.subjects_pointing_at(&archive, &[term::comment_on()], &items)?);
        let mut facts = Facts::new();
        self.read_all(&archive, &subjects, None, &mut facts)?;
        Ok(Snapshot::from_graphs(&facts, &Facts::new()))
    }

    fn spawn_duplicate_reads(
        &self,
        closed: Option<(&str, usize)>,
        title: &str,
        description: Option<&str>,
    ) -> Option<crate::backend::DuplicateJobs> {
        #[cfg(unix)]
        if self.graph_sets.is_some() {
            return None;
        }
        let closed = closed.map(|(since, cap)| {
            let reader = self.duplicate_reader();
            let since = since.to_owned();
            super::intake::spawn_read(move || {
                reader.snapshot_closed_since_capped(Some(&since), cap)
            })
        });
        let reader = self.duplicate_reader();
        let title = title.to_owned();
        let description = description.map(str::to_owned);
        let resolve = super::intake::spawn_read(move || {
            reader.creation_resolution(&title, description.as_deref())
        });
        Some(crate::backend::DuplicateJobs { closed, resolve })
    }

    /// Shared Quipu episode resolver; caller filters the complete bounded
    /// candidate set to active seeds in this project.
    fn creation_resolution(
        &self,
        title: &str,
        description: Option<&str>,
    ) -> Result<crate::backend::CreationResolution> {
        use crate::backend::CreationResolution;
        // Never an empty answer: the caller must say the check was partial.
        #[cfg(unix)]
        if self.graph_sets.is_some() {
            return Ok(CreationResolution::NotQueried {
                why: "not available with split stores",
                candidates: vec![],
            });
        }
        let input = serde_json::json!({
            "name": title.trim(), "properties": {"description": description.unwrap_or("")},
            "threshold": crate::intake::THRESHOLD, "top_k": crate::intake::CANDIDATE_CAP
        });
        match self.post("/resolve", "application/json", &input.to_string(), false) {
            Ok(body) => super::intake::decode_resolution(&body, &self.graph),
            // The refusal names one moved graph, not all of them, and nothing
            // was searched: whichever it names, this board was not checked.
            Err(e) if refused_moved_graph(&e) => Ok(CreationResolution::NotQueried {
                why: super::intake::GRAPH_MOVED,
                candidates: vec![],
            }),
            Err(e) => Err(e),
        }
    }

    /// Semantic ranking over the operator directives only: asserted
    /// a:Directive (no RDFS subclass expansion, which would add rules and
    /// alert rules) whose name is an operator directive's (stiwi-...).
    fn directive_hints(&self, text: &str, limit: usize) -> Result<Option<Vec<(String, f64)>>> {
        let body = self.post(
            "/hybrid_search",
            "application/json",
            &directive_hints_input(text, limit),
            false,
        )?;
        parse_directive_hints(&body).map(Some)
    }

    /// The same `/hybrid_search` request, signed or labelled here exactly as
    /// [`RemoteBackend::send`] would, then sent from its own thread. Only the
    /// owned request crosses the thread; this backend stays on the caller's.
    /// Any failure (a refusal, transport error or bad body) is an error the
    /// caller reports as UNKNOWN; hints never block a create.
    fn spawn_directive_hints(
        &self,
        text: &str,
        limit: usize,
    ) -> Option<crate::backend::DirectiveHintsJob> {
        #[cfg(unix)]
        if self.graph_sets.is_some() {
            return None;
        }
        let path = "/hybrid_search";
        let content_type = "application/json";
        let body = directive_hints_input(text, limit);
        let request = if self.signer.is_some() {
            match self.signed_request("POST", path, content_type, body.as_bytes()) {
                Ok(request) => super::provenance::apply_signed(request),
                Err(e) => return Some(std::thread::spawn(move || Err(e))),
            }
        } else {
            quipu_request(self.agent.post(&format!("{}{path}", self.base)))
        };
        let request = request
            .set("Content-Type", content_type)
            .set("Accept", "application/sparql-results+json");
        Some(std::thread::spawn(move || {
            let response = request.send_string(&body).map_err(|e| match e {
                ureq::Error::Status(code, _) => {
                    SdError::failed(format!("directive hints: HTTP {code}"))
                }
                other => SdError::failed(format!("directive hints: {other}")),
            })?;
            let text = response
                .into_string()
                .map_err(|e| SdError::failed(format!("directive hints: {e}")))?;
            parse_directive_hints(&text).map(Some)
        }))
    }

    fn snapshot_where_brief(&self, q: &crate::backend::SeedQuery) -> Result<Snapshot> {
        self.brief_snapshot_where(q)
    }

    fn snapshot_where(&self, q: &crate::backend::SeedQuery) -> Result<Snapshot> {
        if vocab::seed_query_pattern(q).is_none() {
            return self.snapshot(None);
        }
        let mut subjects = BTreeSet::new();
        for graph in self.both_graphs() {
            let pattern = self
                .owner_seed_query_pattern(&graph, q)?
                .expect("constrained seed query retains a pattern");
            subjects.extend(self.subjects_where(&graph, &pattern, None)?);
        }
        self.snapshot_of(&subjects)
    }

    /// Closed seeds at or after `since` (aegis-6vto.1). Three cheap steps
    /// instead of a whole-board snapshot with every comment:
    ///
    /// 1. per graph, one bound pattern for closed items with an end time at
    ///    or after `since`, returning their identifiers;
    /// 2. per graph, every subject carrying one of those identifiers (bound
    ///    literal patterns, [`SUBJECTS_PER_READ`] per read), so an alias IRI
    ///    or an ephemeral shadow that reopened or re-dated an item is read;
    /// 3. the facts of exactly those subjects, no comments.
    ///
    /// The engine re-applies status and date, so a superset is harmless. A
    /// discovery answer at the row cap falls back to the whole snapshot.
    fn snapshot_closed_since(&self, since: Option<&str>) -> Result<Snapshot> {
        match self.closed_since_ids(since)? {
            Some(ids) => self.snapshot_of_ids(&ids),
            None => self.snapshot(None),
        }
    }

    /// A best-effort reader's bounded closed-since read (aegis-n0wc): the
    /// facts are read seed by seed, so a 30-day window of a few hundred
    /// closed seeds cost every `sd create` ~15 s. Over `cap` ids, or when
    /// discovery itself is truncated, nothing is hydrated and the answer is
    /// `None`; the caller records that half as UNKNOWN.
    fn snapshot_closed_since_capped(
        &self,
        since: Option<&str>,
        cap: usize,
    ) -> Result<Option<Snapshot>> {
        match self.closed_since_ids_capped(since, cap)? {
            Some(ids) => self.snapshot_of_ids(&ids).map(Some),
            None => Ok(None),
        }
    }

    /// The seeds with a dependency edge of any type on one of `ids`: bound
    /// `?s <edge> <item>` patterns, in both graphs.
    fn snapshot_dependents(&self, ids: &[String]) -> Result<Snapshot> {
        let items: BTreeSet<String> = ids.iter().map(|id| vocab::item_iri(id)).collect();
        let edges = simple_show::dependency_edges();
        let mut subjects = BTreeSet::new();
        for graph in self.both_graphs() {
            subjects.extend(self.subjects_pointing_at(&graph, &edges, &items)?);
        }
        self.snapshot_of(&subjects)
    }

    fn haul_member_edges(&self, hauls: &[String]) -> Result<BTreeSet<(String, String)>> {
        let mut edges = BTreeSet::new();
        for chunk in hauls.chunks(SUBJECTS_PER_READ) {
            let branches: Vec<String> = chunk
                .iter()
                .map(|id| {
                    format!(
                        "{{ GRAPH <{}> {{ ?s <{}> <{}> }} BIND(\"{}\" AS ?haul) }}",
                        self.graph,
                        term::in_haul(),
                        vocab::item_iri(id),
                        escape_literal(id)
                    )
                })
                .collect();
            let (rows, truncated) = self.select_marked(
                &format!(
                    "SELECT ?s ?haul WHERE {{ {} }} LIMIT {ROW_CAP}",
                    branches.join(" UNION ")
                ),
                None,
            )?;
            if truncated || rows.len() >= ROW_CAP {
                return Err(SdError::failed(
                    "quipu truncated haul membership; refusing a partial view",
                ));
            }
            for mut row in rows {
                match (row.remove("s"), row.remove("haul")) {
                    (Some(Obj::Iri(s)), Some(Obj::Str(id))) => edges.insert((s, id)),
                    _ => return Err(SdError::failed("quipu returned a malformed haul member")),
                };
            }
        }
        Ok(edges)
    }

    fn subjects_of_id(&self, id: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for graph in self.both_graphs() {
            let rows = self.select(
                &format!(
                    "SELECT ?s WHERE {{ GRAPH <{graph}> {{ ?s <{}> \"{}\" }} }}",
                    term::identifier(),
                    escape_literal(id)
                ),
                None,
            )?;
            out.extend(rows.into_iter().filter_map(|mut r| match r.remove("s") {
                Some(Obj::Iri(s)) => Some(s),
                _ => None,
            }));
        }
        Ok(out)
    }

    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
        let (rows, truncated) = self.select_marked(
            &format!("{} LIMIT {ROW_CAP}", vocab::ready_query(&self.graph)),
            at,
        )?;
        if truncated || rows.len() >= ROW_CAP {
            return Err(SdError::failed(
                "quipu readiness reached its bounded row ceiling; refusing a partial ready set",
            ));
        }
        let mut ids: Vec<String> = rows
            .into_iter()
            .filter_map(|mut r| match r.remove("id") {
                Some(Obj::Str(s)) => Some(s),
                _ => None,
            })
            .collect();
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    fn ready_ids_where(&self, query: &crate::backend::SeedQuery) -> Result<Option<Vec<String>>> {
        if let Some(owner) = &query.assignee {
            // Candidate owner index first, then readiness with a bound source.
            // Joining owner UNION to the open Action class materializes the
            // unrelated class before applying the owner restriction.
            // Readiness requires explicit open status below. Apply that
            // same necessary condition during owner discovery so closed
            // ownership history never creates readiness batches.
            let owners = format!(
                "{{ ?s <{}> <{}> ; <{}> \"open\" }} UNION {{ ?s <{}> \"{}\" ; <{}> \"open\" }}",
                term::assigned_to(),
                vocab::principal_iri(owner),
                term::status(),
                term::assigned_to(),
                escape_literal(owner),
                term::status()
            );
            let subjects = self.subjects_where(&self.graph, &owners, None)?;
            let subjects = subjects.into_iter().collect::<Vec<_>>();
            let mut ids = BTreeSet::new();
            for chunk in subjects.chunks(10) {
                let haul_kind = term::issue_type();
                let branches = chunk.iter().map(|s| format!(
                    "{{ GRAPH <{}> {{ <{s}> <{}> \"open\" ; a <{}> ; <{}> ?id . FILTER NOT EXISTS {{ <{s}> <{}> \"ops\" }} FILTER NOT EXISTS {{ <{s}> <{}> \"ask\" }} FILTER NOT EXISTS {{ <{s}> <{haul_kind}> \"haul\" }} FILTER NOT EXISTS {{ <{s}> <{}> \"{}\" }} FILTER NOT EXISTS {{ <{s}> <{}> ?blocker . ?blocker <{}> ?bs . <{s}> a <{}> . FILTER(?bs != \"closed\" && ?bs != \"tombstone\") }} }} }}",
                    self.graph, term::status(), term::work_item(), term::identifier(), term::issue_type(), term::issue_type(),
                    term::label(), vocab::DEPLOY_OPERATION, term::blocked_on(), term::status(), term::work_item()
                )).collect::<Vec<_>>().join(" UNION ");
                let (rows, truncated) = self.select_marked(
                    &format!("SELECT ?id WHERE {{ {branches} }} LIMIT {ROW_CAP}"),
                    None,
                )?;
                if truncated || rows.len() >= ROW_CAP {
                    return Err(SdError::failed("quipu truncated owner readiness"));
                }
                for mut row in rows {
                    if let Some(Obj::Str(id)) = row.remove("id") {
                        ids.insert(id);
                    }
                }
            }
            // Engine::ready validates all remaining filters after hydration.
            return Ok(Some(ids.into_iter().collect()));
        }
        let Some(pattern) = vocab::seed_query_pattern_var(query, "?item") else {
            return Ok(None);
        };
        let query = vocab::ready_query(&self.graph).replace(
            "  ?item seeds:status",
            &format!("  {pattern} \n  ?item seeds:status"),
        );
        let (rows, truncated) = self.select_marked(&format!("{query} LIMIT {ROW_CAP}"), None)?;
        if truncated || rows.len() >= ROW_CAP {
            return Err(SdError::failed("quipu truncated filtered readiness"));
        }
        let mut ids = rows
            .into_iter()
            .filter_map(|mut r| match r.remove("id") {
                Some(Obj::Str(s)) => Some(s),
                _ => None,
            })
            .collect::<Vec<_>>();
        ids.sort();
        ids.dedup();
        Ok(Some(ids))
    }

    fn claims_of(&self, id: &str) -> Result<Vec<(u64, crate::backend::Claims)>> {
        let rows = self.select(&vocab::claims_query(&self.graph, id), None)?;
        Ok(crate::backend::claims_rows(id, rows))
    }

    fn max_write_bytes(&self) -> Option<usize> {
        Some(self.max_write_bytes)
    }

    /// Legacy pins check current vocabulary. Owner pins stay on the owner snapshot.
    fn legacy_present(&self) -> Result<bool> {
        let query = self.vocabulary_query();
        let body = json!({"query": query});
        #[cfg(unix)]
        let pinned = self.owner_pin.is_some();
        #[cfg(not(unix))]
        let pinned = false;
        let answer = if pinned {
            self.post("/query", "application/json", &body.to_string(), false)?
        } else {
            self.unpinned(|| self.post("/query", "application/json", &body.to_string(), false))?
        };
        let (main_legacy, eph_legacy, eph_present) = preflight_answer(&answer)?;
        if eph_present {
            self.ephemeral_seen.set(true);
        }
        Ok(main_legacy || eph_legacy)
    }

    fn legacy_items(&self) -> Result<u64> {
        let mut n = 0;
        for graph in [
            self.graph.clone(),
            crate::vocab::ephemeral_graph(&self.graph),
        ] {
            let rows = self.select(&vocab::legacy_count_query(&graph), None)?;
            let counts: Vec<Option<&Obj>> = rows.iter().map(|r| r.get("n")).collect();
            n += crate::backend::legacy_count(&graph, &counts)?;
        }
        Ok(n)
    }

    fn max_write_clauses(&self) -> Option<usize> {
        Some(self.max_write_clauses)
    }

    fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> Result<u64> {
        self.commit_inner(batch, ctx, None)
    }

    fn commit_if_closed_children(
        &mut self,
        batch: &WriteBatch,
        ctx: &Ctx,
        children: &[String],
    ) -> Result<u64> {
        let [write] = batch.seeds.as_slice() else {
            return Err(SdError::refused("guarded close needs one parent"));
        };
        if write.seed.ephemeral
            || write.seed.status != "closed"
            || write.expected_revision.is_none()
            || !batch.delete_seeds.is_empty()
            || !batch.delete_comments.is_empty()
            || batch.comments.iter().any(|c| c.seed != write.seed.id)
        {
            return Err(SdError::refused(
                "guarded close needs a revision-checked shared parent",
            ));
        }
        self.commit_inner(batch, ctx, Some(children))
    }
}

impl RemoteBackend {
    pub(super) fn with_write_tracking<T>(
        &mut self,
        run: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.command_writes = Some(BTreeSet::new());
        let result = run(self);
        let ids = self.command_writes.take().unwrap_or_default();
        match result {
            Err(e) if e.kind == ErrorKind::Busy && !ids.is_empty() => {
                let ids: Vec<_> = ids.into_iter().collect();
                Err(SdError::new(ErrorKind::Indeterminate, format!(
                    "a read could not start after a write was sent. Check {} before doing anything; do not simply retry.",
                    ids.join(", ")
                )).with_details(json!({"item_ids": ids, "outcome": "UNKNOWN"})))
            }
            other => other,
        }
    }

    fn commit_inner(
        &mut self,
        batch: &WriteBatch,
        ctx: &Ctx,
        children: Option<&[String]>,
    ) -> Result<u64> {
        if batch.is_empty() {
            return Ok(0);
        }
        // Validate first, against the server's current state. When this
        // command's snapshot_items just read exactly what the batch touches,
        // that read is the current state: reading it again costs a second
        // round of reads and decides nothing more, because the update's WHERE
        // clause (revision guards, absence filters) is what makes the write
        // atomic, here as before (aegis-83l).
        let subjects = batch_subjects(batch);
        let reused = self
            .last_items
            .take()
            .and_then(|read| read.facts_of(&subjects));
        let (current, current_eph) = match reused {
            Some(facts) => facts,
            None => self.subjects_facts(&subjects)?,
        };
        let in_eph = |id: &str| current_eph.contains_key(&vocab::item_iri(id));
        validate::validate_batch(batch, &mut |id| {
            let iri = vocab::item_iri(id);
            Ok(current.get(&iri).or_else(|| current_eph.get(&iri)).cloned())
        })?;
        validate::no_shared_edge_to_ephemeral(batch, &mut |id| Ok(in_eph(id)))?;
        // Which graph each written entity lives in (a comment with its seed).
        // A seed never moves between the shared and the ephemeral graph.
        let mut eph: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for w in &batch.seeds {
            let id = &w.seed.id;
            let in_main = current.contains_key(&vocab::item_iri(id));
            if (w.seed.ephemeral && in_main) || (!w.seed.ephemeral && in_eph(id)) {
                return Err(SdError::conflict(format!(
                    "{id} already exists in the {} graph, and a seed cannot move between the \
                     shared and the ephemeral graph; nothing was written",
                    if in_eph(id) { "ephemeral" } else { "shared" }
                )));
            }
            if w.seed.ephemeral {
                eph.insert(id.clone());
            }
        }
        for id in batch
            .delete_seeds
            .iter()
            .map(|(id, _)| id)
            .chain(batch.comments.iter().map(|c| &c.seed))
            .chain(batch.delete_comments.iter().map(|(s, _)| s))
        {
            if !batch.seeds.iter().any(|w| &w.seed.id == id) && in_eph(id) {
                eph.insert(id.clone());
            }
        }
        // Check the revisions locally too, so a stale write gets a precise
        // message; the update's WHERE clause is what makes it atomic.
        let snap = Snapshot::from_graphs(&current, &current_eph);
        for w in &batch.seeds {
            let cur = snap.seeds.get(&w.seed.id);
            let iri = vocab::item_iri(&w.seed.id);
            crate::quipu_backend::check_revision(
                &w.seed.id,
                w.expected_revision,
                current.contains_key(&iri) || current_eph.contains_key(&iri),
                cur.map(|s| s.revision),
            )?;
        }
        // A batch that only replaces seeds this commit just found in the
        // project graph writes into a project that exists, so it skips the
        // registry listing (GET /graphs lists every graph on the server: 5 s
        // measured, the largest read of an update; aegis-83l). Its graphs were
        // registered by the project's first write. Measured on quipu: an
        // /update into a graph that is not registered still commits and
        // registers it as committed (with no creation actor), so the skip
        // never loses a write. Creates, deletions and ephemeral writes still
        // register first.
        let existing_only = eph.is_empty()
            && batch.delete_seeds.is_empty()
            && !batch.seeds.is_empty()
            && batch.seeds.iter().all(|w| {
                w.expected_revision.is_some() && current.contains_key(&vocab::item_iri(&w.seed.id))
            });
        // Comment-only writes have no replacement seed, but their target
        // preimages prove the same project-existence premise as an update.
        // Keep registration for creates, removals, ephemeral writes and any
        // target that was not found in this commit's project read.
        let existing_comments_only = eph.is_empty()
            && batch.seeds.is_empty()
            && batch.delete_seeds.is_empty()
            && batch.delete_comments.is_empty()
            && !batch.comments.is_empty()
            && batch
                .comments
                .iter()
                .all(|c| current.contains_key(&vocab::item_iri(&c.seed)));
        if !existing_only && !existing_comments_only {
            self.register_graph(!eph.is_empty())?;
        }

        let main_graph = self.graph.clone();
        let eph_graph = crate::vocab::ephemeral_graph(&main_graph);
        let graph_of = |id: &str| -> &str {
            if eph.contains(id) {
                &eph_graph
            } else {
                &main_graph
            }
        };
        let rev = term::revision();
        // Per graph: [0] the project graph, [1] its ephemeral graph.
        let ix = |id: &str| usize::from(graph_of(id) != main_graph.as_str());
        let graphs = [main_graph.as_str(), eph_graph.as_str()];
        let mut delete = [String::new(), String::new()];
        let mut insert = [String::new(), String::new()];
        let mut guards = [String::new(), String::new()];
        for (id, expected) in &batch.read_revisions {
            guards[0].push_str(&format!("<{}> <{rev}> {expected} . ", vocab::item_iri(id)));
        }
        let mut absent = String::new();
        let mut unions: Vec<String> = Vec::new();
        let mut var = 0usize;
        // Replacing a seed deletes only the predicates this build models: any
        // other fact on it came from a newer sd and is carried forward
        // (aegis-w3k75d.13). Removing an entity outright deletes everything.
        let owned = crate::model::Seed::owned_extra_predicates();
        let modelled = crate::model::Seed::modelled_predicates()
            .iter()
            .chain(owned.iter())
            .map(|p| format!("<{p}>"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut replace = |gi: usize,
                           iri: &str,
                           only_modelled: bool,
                           delete: &mut [String; 2],
                           unions: &mut Vec<String>| {
            delete[gi].push_str(&format!("<{iri}> ?p{var} ?o{var} . "));
            let filter = if only_modelled {
                format!(" FILTER(?p{var} IN ({modelled}))")
            } else {
                String::new()
            };
            unions.push(format!(
                "{{ GRAPH <{}> {{ <{iri}> ?p{var} ?o{var} }}{filter} }}",
                graphs[gi]
            ));
            var += 1;
        };
        for w in &batch.seeds {
            let gi = ix(&w.seed.id);
            let iri = vocab::item_iri(&w.seed.id);
            match w.expected_revision {
                Some(r) => {
                    guards[gi].push_str(&format!("<{iri}> <{rev}> {r} . "));
                    if let Some(children) = children {
                        absent.push_str(&closed_children_guard(graphs, &w.seed.id, r, children));
                    }
                    replace(gi, &iri, true, &mut delete, &mut unions);
                }
                // IDs remain reserved across the fixed work/log family.
                // Two bounded unions retain the original two-filter budget.
                None => {
                    let family: Vec<_> = identity_graphs(&self.graph).into_iter().collect();
                    for group in family.chunks(3) {
                        let branches = group
                            .iter()
                            .map(|gr| format!("{{ GRAPH <{gr}> {{ <{iri}> ?x ?y }} }}"))
                            .collect::<Vec<_>>()
                            .join(" UNION ");
                        absent.push_str(&format!("FILTER NOT EXISTS {{ {branches} }} "));
                    }
                }
            }
            for (p, o) in w.seed.facts() {
                insert[gi].push_str(&format!("<{iri}> <{p}> {} . ", sparql_obj(&o)));
            }
        }
        for (id, r) in &batch.delete_seeds {
            let gi = ix(id);
            let iri = vocab::item_iri(id);
            guards[gi].push_str(&format!("<{iri}> <{rev}> {r} . "));
            replace(gi, &iri, false, &mut delete, &mut unions);
        }
        for (seed, index) in &batch.delete_comments {
            replace(
                ix(seed),
                &vocab::comment_iri(seed, *index),
                false,
                &mut delete,
                &mut unions,
            );
        }
        for c in &batch.comments {
            let gi = ix(&c.seed);
            let iri = vocab::comment_iri(&c.seed, c.index);
            if !batch
                .delete_comments
                .iter()
                .any(|(s, i)| *s == c.seed && *i == c.index)
            {
                absent.push_str(&format!(
                    "FILTER NOT EXISTS {{ GRAPH <{}> {{ <{iri}> ?x ?y }} }} ",
                    graphs[gi]
                ));
            }
            for (p, o) in c.facts() {
                insert[gi].push_str(&format!("<{iri}> <{p}> {} . ", sparql_obj(&o)));
            }
        }
        unions.push("{ }".to_string());
        // A block per graph that has content. The ephemeral graph only
        // appears when this batch touches it, so a project that never uses it
        // writes exactly the update it always did.
        let blocks = |parts: &[String; 2]| -> String {
            (0..2)
                .filter(|&i| i == 0 || !parts[i].is_empty())
                .map(|i| format!("GRAPH <{}> {{ {}}} ", graphs[i], parts[i]))
                .collect()
        };
        let mut update = String::new();
        if delete.iter().any(|d| !d.is_empty()) {
            update.push_str(&format!("DELETE {{ {}}}\n", blocks(&delete)));
        }
        // Provenance: quipu's /update records every write as the same
        // anonymous "sparql-update", so seeds says who and why itself, in a
        // side graph that exports and snapshots never read.
        let written: Vec<String> = batch
            .seeds
            .iter()
            .map(|w| w.seed.id.clone())
            .chain(batch.delete_seeds.iter().map(|(id, _)| id.clone()))
            .chain(batch.comments.iter().map(|c| c.seed.clone()))
            .chain(batch.delete_comments.iter().map(|(id, _)| id.clone()))
            .collect();
        let write_iri = format!(
            "urn:seeds:write:{}",
            &crate::pendant::sha256(
                format!(
                    "{}\n{}\n{}\n{update}{}{}{}{}",
                    self.writer, ctx.now, ctx.actor, insert[0], insert[1], delete[0], delete[1]
                )
                .as_bytes()
            )[7..31]
        );
        let mut prov = String::new();
        let write_record = crate::backend::write_record(&write_iri, batch, ctx);
        for (iri, facts) in &write_record {
            for (p, o) in facts {
                prov.push_str(&format!("<{iri}> <{p}> {} . ", sparql_obj(o)));
            }
        }
        update.push_str(&format!(
            "INSERT {{ {}GRAPH <{}> {{ {prov} }} }}\n",
            blocks(&insert),
            self.write_record_graph()
        ));
        let guard_block: String = (0..2)
            .filter(|&i| !guards[i].is_empty())
            .map(|i| format!("GRAPH <{}> {{ {}}} ", graphs[i], guards[i]))
            .collect();
        update.push_str(&format!(
            "WHERE {{ {guard_block}{absent}{} }}",
            unions.join(" UNION ")
        ));
        // Form-encoded so the caller's actor and source travel as fields: quipu
        // records them on the transaction (>= quipu#413), and a signed write may
        // not carry a query string. Older servers ignore the extra fields.
        let form = format!(
            "update={}&actor={}&source=seeds",
            form_encode(&update),
            form_encode(&ctx.actor)
        );
        // Every branch but the closing `{ }` is a guard, and so is every
        // absence filter. quipu-server aborts on deep nesting (aegis-rq1afp).
        let clauses = absent.matches("FILTER NOT EXISTS").count() + unions.len() - 1;
        if clauses > self.max_write_clauses {
            return Err(SdError::refused(format!(
                "{}: this write nests {clauses} guard clauses and the limit is {} \
                 (SEEDS_MAX_WRITE_CLAUSES); nothing was sent. sd sync splits a larger push into \
                 batches.",
                crate::backend::TOO_LARGE,
                self.max_write_clauses
            )));
        }
        if form.len() > self.max_write_bytes {
            // Refused here, unsent: a server that refuses an oversized body can
            // close the connection mid-request, and that reads as a lost
            // response (exit 8) for a write that was never evaluated.
            return Err(SdError::refused(format!(
                "{}: this write is {} bytes and the limit is {} (SEEDS_MAX_WRITE_BYTES); nothing \
                 was sent. sd sync splits a larger push into batches; a single verb this large \
                 means one seed or comment is over the limit.",
                crate::backend::TOO_LARGE,
                form.len(),
                self.max_write_bytes
            )));
        }
        #[cfg(unix)]
        if let Some(mode) = &self.graph_sets {
            let tx = mode.commit(self, batch, &update, &form, &write_record)?;
            if let Some(ids) = &mut self.command_writes {
                ids.extend(written);
            }
            return Ok(tx);
        }
        let sent = match self.send("/update", "application/x-www-form-urlencoded", &form, true) {
            Err((false, e)) => return Err(e),
            Err((true, e)) => Err(e),
            Ok(body) => Ok(body),
        };
        if let Some(ids) = &mut self.command_writes {
            ids.extend(written.iter().cloned());
        }
        let unknown = |message| {
            SdError::new(ErrorKind::Indeterminate, message).with_details(json!({
                "schema": "seed-write-outcome/v1", "operation_id": write_iri,
                "provenance_graph": self.write_record_graph(),
                "item_ids": written, "outcome": "UNKNOWN",
            }))
        };
        let replay = matches!(&sent, Err(e) if e.kind == ErrorKind::Indeterminate);
        let failure_reason = |e: &SdError| {
            if replay {
                "the server refused a replay".to_owned()
            } else {
                format!("the server's response was lost ({})", e.message)
            }
        };
        let unread = |read: SdError| {
            let reason = match &sent {
                Err(e) => format!("{} and ", failure_reason(e)),
                Ok(_) => String::new(),
            };
            let failure = if read.kind == ErrorKind::Busy {
                "could not start".to_owned()
            } else {
                format!("failed ({})", read.message)
            };
            unknown(format!(
                "the write's outcome is UNKNOWN: {reason}the read-back {failure}. Check {} \
                 before doing anything; do not simply retry.",
                written.join(", ")
            ))
        };
        let confirm = || self.unconfirmed(batch, &write_record).map_err(unread);
        if sent.is_ok() && !insert[1].is_empty() {
            // The server took a write inserting into the ephemeral graph. If
            // its guard did not match, the graph may still be empty, and the
            // remembered answer only makes a read look in it.
            self.ephemeral_seen.set(true);
        }
        let report = sent.as_ref().ok().and_then(|body| update_report(body));
        // A replay refusal concerns only the second copy. For every verb,
        // the first copy may have committed and been edited since.
        if replay
            || (batch.seeds.iter().any(|w| w.expected_revision.is_none())
                && report.is_none_or(|(changed, _)| changed == 0))
        {
            // The caller of a create that conflicts takes another id, so
            // "conflict" must mean this write never landed. The seed's facts
            // cannot say that: someone may have edited it since, and a
            // replayed request reports 0 changes for a write its first copy
            // committed. The marker can. It is in the same transaction, no
            // other write shares its name, and nothing edits it.
            let landed = self.own_marker(&write_record).map_err(unread)?;
            return match (&sent, landed) {
                (Ok(_), true) => Ok(report.and_then(|(_, tx)| tx).unwrap_or(0)),
                (Ok(_), false) => Err(SdError::conflict(self.lost_race(batch))),
                (Err(e), true) => {
                    eprintln!(
                        "sd: {}; a read-back shows the write landed",
                        failure_reason(e)
                    );
                    Ok(0)
                }
                // Without an answer the write may still be on its way.
                (Err(e), false) => Err(unknown(format!(
                    "the write's outcome is UNKNOWN: {} and a read-back does not yet show it \
                     for {}. It may still land. Check with `sd show` on those ids before doing \
                     anything; do not simply retry.",
                    failure_reason(e),
                    written.join(", ")
                ))),
            };
        }
        if sent.is_ok() {
            // quipu >= #411 reports what it committed. Every seeds write also
            // inserts a fresh write-provenance record, so asserted > 0 exactly
            // when the WHERE guard matched: the count, not a full re-read of the
            // project graph, decides landed vs lost (aegis-w3k75d.15).
            if let Some((changed, tx)) = report {
                if changed == 0 {
                    if children.is_some() {
                        return Err(SdError::conflict(
                            "guarded close preconditions failed; re-read parent and children",
                        ));
                    }
                    // A replay of this connection's own write may legitimately
                    // be a no-op. Matching comment fields alone cannot prove
                    // that: another writer may have won the index with the same
                    // fields, even in the same second under the same actor.
                    if !batch.comments.is_empty() && confirm()?.is_empty() {
                        return Ok(tx.unwrap_or(0));
                    }
                    return Err(SdError::conflict(self.lost_race(batch)));
                }
                return Ok(tx.unwrap_or(0));
            }
        }
        let missing = confirm()?;
        if let Err(e) = &sent {
            if missing.is_empty() {
                eprintln!(
                    "sd: the server's response was lost ({}); a read-back shows the write landed",
                    e.message
                );
                return Ok(0);
            }
            return Err(unknown(format!(
                "the write's outcome is UNKNOWN: the server's response was lost ({}) and \
                 a read-back does not yet show it for {}. It may still land. Check with \
                 `sd show` / `sd comments list` on those ids before doing anything; do \
                 not simply retry.",
                e.message,
                missing.join(", ")
            )));
        }

        if !missing.is_empty() {
            return Err(SdError::conflict(self.lost_race(batch)));
        }
        // quipu's /update returns no transaction id, so there is none to
        // report; callers see that a write happened through `Report::wrote`.
        Ok(0)
    }
}

impl RemoteBackend {
    /// The refusal for a write whose guard did not match: another writer moved
    /// the seed first. Names who holds each written seed NOW, so a lost claim
    /// says "claimed by X" instead of only "re-read and retry".
    fn lost_race(&self, batch: &WriteBatch) -> String {
        let holders: Vec<String> = match self.subjects_facts(&batch_subjects(batch)) {
            Ok((f, e)) => {
                let now = Snapshot::from_graphs(&f, &e);
                batch
                    .seeds
                    .iter()
                    .map(|w| match now.seeds.get(&w.seed.id) {
                        Some(s) => format!(
                            "{} is now {}{}",
                            s.id,
                            s.status,
                            s.assignee
                                .as_deref()
                                .map(|a| format!(", claimed by {a}"))
                                .unwrap_or_default()
                        ),
                        None => format!("{} does not exist now", w.seed.id),
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        let mut ids: Vec<String> = batch.seeds.iter().map(|w| w.seed.id.clone()).collect();
        // A comment-only batch has no seeds: name the comments, or the refusal
        // reads "for ;" and says nothing about what was lost (aegis-epi).
        ids.extend(
            batch
                .comments
                .iter()
                .map(|c| format!("comment {} on {}", c.index, c.seed)),
        );
        let detail = if holders.is_empty() {
            format!("for {}", ids.join(", "))
        } else {
            format!("({})", holders.join("; "))
        };
        format!(
            "another writer changed it first {detail}; nothing was written. Re-read before \
             retrying."
        )
    }

    /// Whether this operation's own write marker is stored: the proof that a
    /// create landed, whatever has happened to its seed since. An error means
    /// UNKNOWN and never "absent": the read failed, the answer was cut short
    /// or incomplete, or a read copy that may be behind the store did not
    /// show the marker.
    fn own_marker(&self, write_record: &[(String, Vec<Fact>)]) -> Result<bool> {
        let subjects: Vec<&String> = write_record.iter().map(|(iri, _)| iri).collect();
        let query = subjects_query(&self.write_record_graph(), &subjects);
        let rows = self.select(&query, None)?;
        if rows.is_empty() {
            return match self.replica() {
                None => Ok(false),
                Some(_) => Err(SdError::failed(
                    "a read copy, which may be behind, does not show the write marker",
                )),
            };
        }
        let whole = write_record.iter().all(|(iri, facts)| {
            facts.iter().all(|(p, o)| {
                rows.iter().any(|r| {
                    matches!((r.get("s"), r.get("p")), (Some(Obj::Iri(s)), Some(Obj::Iri(q)))
                        if s == iri && q == p)
                        && r.get("o") == Some(o)
                })
            })
        });
        if whole {
            Ok(true)
        } else {
            Err(SdError::failed("only part of the write marker was read"))
        }
    }

    /// What of `batch` the server does NOT show (empty when all of it landed).
    /// /update reports no affected count, so this read-back is the only proof
    /// that the precondition held.
    fn unconfirmed(
        &self,
        batch: &WriteBatch,
        write_record: &[(String, Vec<Fact>)],
    ) -> Result<Vec<String>> {
        let (f, e) = self.subjects_facts(&batch_subjects(batch))?;
        let after = Snapshot::from_graphs(&f, &e);
        let mut missing = Vec::new();
        for w in &batch.seeds {
            if after.seeds.get(&w.seed.id) != Some(&w.seed) {
                missing.push(w.seed.id.clone());
            }
        }
        for (id, _) in &batch.delete_seeds {
            if after.seeds.contains_key(id) {
                missing.push(id.clone());
            }
        }
        for c in &batch.comments {
            if !after.comments.contains(c) {
                missing.push(format!("{} comment {}", c.seed, c.index));
            }
        }
        {
            // A lost reply must not turn another writer's identical post-state
            // into success. Check this operation's marker for field updates as
            // well as comments. Its facts are declarations, not authentication.
            let subjects = write_record.iter().map(|(iri, _)| iri.clone()).collect();
            let mut recorded = Facts::new();
            self.read_all(&self.write_record_graph(), &subjects, None, &mut recorded)?;
            for (iri, expected) in write_record {
                if !recorded
                    .get(iri)
                    .is_some_and(|facts| expected.iter().all(|fact| facts.contains(fact)))
                {
                    missing.push(format!("write marker {iri}"));
                }
            }
        }
        Ok(missing)
    }
}

#[cfg(test)]
#[path = "remote_scoped_tests.rs"]
mod scoped_tests;

/// The bounded spec-change identity read. The few subjects carrying
/// `seeds:specVersion` are selected FIRST in their own bounded subquery and
/// only then joined to `schema:identifier`. A flat
/// `?s seeds:specVersion ?v ; schema:identifier ?id` let the store drive the
/// join from the identifier of every item on the board: on a large production
/// board that hit the 10s query deadline (HTTP 408) for six rows, while the
/// subquery form returned the same six in 0.03s (measured 2026-11-22).
fn spec_change_ids_query(graphs: &[String]) -> String {
    let branches: Vec<_> = graphs
        .iter()
        .map(|graph| {
            format!(
                "{{ {{ SELECT DISTINCT ?s WHERE {{ GRAPH <{graph}> {{ ?s <{}> ?v }} }} LIMIT 501 }} \
                 GRAPH <{graph}> {{ ?s <{}> ?id }} }}",
                vocab::seeds("specVersion"),
                term::identifier()
            )
        })
        .collect();
    format!(
        "SELECT ?id WHERE {{ {} }} LIMIT 501",
        branches.join(" UNION ")
    )
}

#[cfg(test)]
mod tests {
    mod blocker_lookup;
    mod child_slots;
    mod closed_children;
    mod doctor;
    mod ephemeral_sibling;
    use super::*;

    #[test]
    fn seed_only_preimage_does_not_claim_unread_comment_absence() {
        let item = vocab::item_iri("seed-read-control");
        let comment = vocab::comment_iri("seed-read-control", 13);
        let read = ItemRead {
            subjects: BTreeSet::from([item.clone()]),
            ..ItemRead::default()
        };
        assert!(read.facts_of(&BTreeSet::from([item.clone()])).is_some());
        assert!(read.facts_of(&BTreeSet::from([comment.clone()])).is_none());
        let family = ItemRead {
            items: BTreeSet::from([item.clone()]),
            ..read
        };
        assert!(family.facts_of(&BTreeSet::from([comment])).is_some());
        let graphs = ["urn:project".into(), "urn:ephemeral".into()];
        let seeds = item_family_query(&graphs, &[&item], false);
        let history = item_family_query(&graphs, &[&item], true);
        assert!(!seeds.contains(term::comment_on().as_str()));
        assert!(history.contains(term::comment_on().as_str()));
        assert!(seeds.contains("urn:project") && seeds.contains("urn:ephemeral"));
    }

    #[test]
    fn spec_change_ids_select_the_bounded_spec_subjects_before_joining_identifiers() {
        let graphs = [
            "urn:project".to_string(),
            "urn:project#seeds-ephemeral".to_string(),
        ];
        let query = spec_change_ids_query(&graphs);
        let version = vocab::seeds("specVersion");
        let identifier = term::identifier();
        for graph in &graphs {
            let inner = format!(
                "{{ SELECT DISTINCT ?s WHERE {{ GRAPH <{graph}> {{ ?s <{version}> ?v }} }} LIMIT 501 }}"
            );
            let join = format!("GRAPH <{graph}> {{ ?s <{identifier}> ?id }}");
            let at = query.find(&inner).expect("bounded spec subquery per graph");
            assert!(query[at + inner.len()..].trim_start().starts_with(&join));
        }
        // The flat join that drove from every item's identifier is gone.
        assert!(!query.contains(&format!("?v ; <{identifier}>")));
        assert!(query.starts_with("SELECT ?id WHERE") && query.ends_with("LIMIT 501"));
        assert_eq!(query.matches(" UNION ").count(), 1);
    }

    /// quipu's 401 for a refused signed write, byte-for-byte as captured from a
    /// real server on 2026-10-21 (aegis-m6o, the #687 incident).
    const REFUSED_INVALID: &str = r#"{"credential_type":"attested_signature","error":"unauthorized: signed write refused (invalid)","expected_scope":"write","message":"declared identity differs from the authenticated session","provisioning":"Ask the identity introducer to register the client public key and bind its agent/session with allow_write; renew expired bindings. A rejected signature never falls back to bearer authentication.","reason":"attestation_refused","verdict":"invalid"}"#;

    // aegis-ek4.1: the typed fast path yields exactly what the general decode
    // yields, and declines (so the general decode runs) every odd shape.
    #[test]
    fn typed_select_decode_matches_the_general_decode() {
        let same = [
            r#"{"results":{"bindings":[]}}"#,
            r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:a"},"o":{"type":"literal","value":"x \"q\" \u00e9\n"}}]},"truncated":false}"#,
            r#"{"results":{"bindings":[{"o":{"type":"literal","value":"hi","xml:lang":"en"},"n":{"type":"typed-literal","value":"7","datatype":"http://www.w3.org/2001/XMLSchema#integer"},"b":{"type":"bnode","value":"b0"}}]},"truncated":true}"#,
            r#"{"head":{"vars":["s"]},"results":{"bindings":[{"s":{"type":"uri","value":"urn:a","extra":1}},{}]},"truncated":null,"count":2}"#,
        ];
        for text in same {
            let typed = decode_select_typed(text).expect("well-formed answer decodes typed");
            let general = decode_select_general(text).unwrap();
            assert_eq!(typed, general, "{text}");
        }
        for odd in [
            r#"{"results":{"bindings":[{"s":{"type":"uri","value":7}}]}}"#,
            r#"{"results":{"bindings":[{"s":{"value":"urn:a"}}]}}"#,
            r#"{"results":{"bindings":[["not","an","object"]]}}"#,
            r#"{"results":{"bindings":[]},"truncated":"yes"}"#,
            r#"{"results":{"bindings":[{"o":{"type":"literal","value":"x","datatype":5}}]}}"#,
            r#"{"rows":[]}"#,
        ] {
            assert!(decode_select_typed(odd).is_none(), "{odd}");
        }
    }

    #[test]
    fn only_a_structured_replay_refusal_leaves_the_update_in_doubt() {
        let replay = r#"{"reason":"attestation_refused","verdict":"replay"}"#;
        let error = status_error("/update", 401, replay);
        assert_eq!(error.kind, ErrorKind::Indeterminate);
        assert!(!error.message.contains("nothing was written"));
        for (path, code, body) in [
            ("/query", 401, replay),
            ("/update", 403, replay),
            ("/update", 401, REFUSED_INVALID),
            ("/update", 401, r#"{"message":"replay"}"#),
        ] {
            assert_ne!(
                status_error(path, code, body).kind,
                ErrorKind::Indeterminate
            );
        }
    }

    #[test]
    fn a_refused_signed_write_says_why() {
        // aegis-wn3: only "(invalid)" was printed. The reason that named the
        // #687 check was in the body and sd dropped it.
        let e = status_error("/update", 401, REFUSED_INVALID);
        assert_eq!(
            e.message,
            "quipu /update: signed write refused (invalid): declared identity differs from \
             the authenticated session."
        );
    }

    #[test]
    fn the_server_reason_keeps_the_verdict_hint() {
        let body = r#"{"reason":"attestation_refused","verdict":"unbound","message":"no binding"}"#;
        let e = status_error("/update", 401, body);
        assert!(e
            .message
            .starts_with("quipu /update: signed write refused (unbound): no binding."));
        assert!(e.message.contains("quipu attest register"), "{}", e.message);
    }

    #[test]
    fn a_refusal_without_a_reason_reads_as_before() {
        let body = r#"{"reason":"attestation_refused","verdict":"invalid"}"#;
        assert_eq!(
            status_error("/update", 401, body).message,
            "quipu /update: signed write refused (invalid)."
        );
        let blank = r#"{"reason":"attestation_refused","verdict":"invalid","message":"  "}"#;
        assert_eq!(
            status_error("/update", 401, blank).message,
            "quipu /update: signed write refused (invalid)."
        );
    }

    #[test]
    fn the_server_reason_is_one_bounded_line() {
        let long = "x\ny\u{1b}[31m".to_string() + &"z".repeat(1000);
        let body = serde_json::json!({
            "reason": "attestation_refused", "verdict": "invalid", "message": long,
        })
        .to_string();
        let m = status_error("/update", 401, &body).message;
        assert!(!m.contains('\n') && !m.contains('\u{1b}'), "{m:?}");
        assert!(m.chars().count() < 400, "{}", m.chars().count());
    }

    fn preflight_fixture(a: bool, b: bool, c: bool) -> Json {
        let mut rows = vec![json!({"probe":{"type":"literal","value":"complete"}})];
        for (present, tag) in [(a, "main_legacy"), (b, "eph_legacy"), (c, "eph_present")] {
            if present {
                rows.push(json!({"probe":{"type":"literal","value":tag}}));
            }
        }
        json!({"results":{"bindings":rows}})
    }

    #[test]
    fn combined_preflight_requires_complete_typed_probes() {
        for a in [false, true] {
            for b in [false, true] {
                for c in [false, true] {
                    assert_eq!(
                        preflight_answer(&preflight_fixture(a, b, c).to_string()).unwrap(),
                        (a, b, c)
                    );
                }
            }
        }
        let good = preflight_fixture(false, false, false);
        let mut bad = Vec::new();
        let mut x = good.clone();
        x["results"]["bindings"] = json!([]);
        bad.push(x);
        let mut x = good.clone();
        x["truncated"] = json!(true);
        bad.push(x);
        let mut x = good.clone();
        x["truncated"] = json!("false");
        bad.push(x);
        let mut x = good.clone();
        x["results"]["bindings"][0] = json!({});
        bad.push(x);
        let mut x = good.clone();
        x["results"]["bindings"][0]["probe"]["type"] = json!("uri");
        bad.push(x);
        let mut x = good.clone();
        x["results"]["bindings"][0]["probe"]["datatype"] =
            json!("http://www.w3.org/2001/XMLSchema#boolean");
        bad.push(x);
        let mut x = good.clone();
        x["results"]["bindings"][0]["probe"]["value"] = json!("UNKNOWN");
        bad.push(x);
        let mut x = good.clone();
        let duplicate = x["results"]["bindings"][0].clone();
        x["results"]["bindings"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        bad.push(x);
        let mut x = preflight_fixture(true, false, false);
        x["results"]["bindings"].as_array_mut().unwrap().remove(0);
        bad.push(x);
        for x in bad {
            assert!(preflight_answer(&x.to_string()).is_err(), "{x}");
        }
        for x in ["", "not json", "{}", "{\"boolean\":false}"] {
            assert!(preflight_answer(x).is_err());
        }
    }

    #[test]
    fn combined_preflight_native_scope_counts_and_new_facts() {
        let Some(server) = quipu_server() else {
            eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER for native preflight control");
            return;
        };
        let graph = "https://seeds.local/project/preflight-fixture";
        let eph = vocab::ephemeral_graph(graph);
        let mut reader = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        reader.register_graph(true).unwrap();
        let subject = vocab::item_iri("fixture-item");
        update(
            &reader,
            &format!("INSERT DATA {{ GRAPH <{graph}> {{ <{subject}> <urn:p> \"main\" }} }}"),
        );
        let before = seeds_queries(&server.base);
        assert!(!reader.legacy_present().unwrap());
        let calls = seeds_queries(&server.base) - before;
        assert_eq!(calls, 1);
        eprintln!("empty-graph vocabulary preflight: {calls} request (old: 2)");
        assert!(!reader.ephemeral_seen.get(), "absence must not be cached");
        update(
            &reader,
            &format!("INSERT DATA {{ GRAPH <{eph}> {{ <{subject}> <urn:p> \"new\" }} }}"),
        );
        let (_, facts) = reader.subjects_facts(&[subject.clone()].into()).unwrap();
        assert!(
            facts.contains_key(&subject),
            "new work after preflight must be observed"
        );
        eprintln!("new ephemeral fact after an empty preflight: observed");
        // A fresh preflight can remember only PRESENT and avoids the later ASK.
        let fresh = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let before = seeds_queries(&server.base);
        assert!(!fresh.legacy_present().unwrap());
        assert!(fresh.ephemeral_seen.get());
        fresh.subjects_facts(&[subject.clone()].into()).unwrap();
        assert_eq!(
            seeds_queries(&server.base) - before,
            3,
            "one preflight plus two facts reads"
        );
        for g in [graph.to_string(), eph.clone()] {
            update(
                &reader,
                &format!(
                    "INSERT DATA {{ GRAPH <{g}> {{ <{subject}> <{}> 1 }} }}",
                    vocab::LEGACY_REVISION
                ),
            );
            assert!(reader.legacy_present().unwrap(), "legacy graph {g} escaped");
            update(
                &reader,
                &format!(
                    "DELETE DATA {{ GRAPH <{g}> {{ <{subject}> <{}> 1 }} }}",
                    vocab::LEGACY_REVISION
                ),
            );
        }
        // Foreign graph's old data cannot taint this project's preflight.
        reader
            .post(
                "/graph/create",
                "application/json",
                &json!({"graph":"urn:foreign:preflight"}).to_string(),
                true,
            )
            .unwrap();
        update(
            &reader,
            &format!(
                "INSERT DATA {{ GRAPH <urn:foreign:preflight> {{ <{subject}> <{}> 1 }} }}",
                vocab::LEGACY_REVISION
            ),
        );
        assert!(!reader.legacy_present().unwrap());
    }

    // seeds#96 follow-up: the old-vocabulary ASK fails closed.
    #[test]
    fn the_old_vocabulary_ask_fails_closed() {
        assert!(ask_answer("urn:g", r#"{"head":{},"boolean":true}"#).unwrap());
        assert!(!ask_answer("urn:g", r#"{"head":{},"boolean":false}"#).unwrap());
        for bad in [
            "",
            "not json",
            "{}",
            r#"{"head":{},"boolean":"false"}"#,
            r#"{"head":{},"boolean":null}"#,
            r#"{"head":{"vars":["n"]},"results":{"bindings":[]}}"#,
        ] {
            let e = ask_answer("urn:g", bad).expect_err(bad);
            assert!(
                e.message.contains("could not be completed"),
                "{bad}: {}",
                e.message
            );
        }
    }

    /// A one-thread HTTP server: `/health` is 200, a `/query` binding more
    /// than one subject (or a subject named `slow`) is HTTP 408 (quipu's
    /// query timeout), and a one-subject `/query` returns one fact for it.
    /// Returns the base URL and the number of `/query` requests seen.
    fn timing_out_server() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let queries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = std::sync::Arc::clone(&queries);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; length];
                let _ = reader.read_exact(&mut body);
                let body = String::from_utf8_lossy(&body).to_string();
                let (status, reply) = if first.contains("/query") {
                    seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let subjects: Vec<&str> = body
                        .split("BIND(<")
                        .skip(1)
                        .filter_map(|rest| rest.split('>').next())
                        .collect();
                    if subjects.len() > 1 || subjects.iter().any(|s| s.contains("slow")) {
                        (
                            "408 Request Timeout",
                            r#"{"error":"query timeout"}"#.to_string(),
                        )
                    } else {
                        let s = subjects.first().copied().unwrap_or("");
                        (
                            "200 OK",
                            format!(
                                r#"{{"results":{{"bindings":[{{"s":{{"type":"uri","value":"{s}"}},"p":{{"type":"uri","value":"urn:p"}},"o":{{"type":"literal","value":"v"}}}}]}}}}"#
                            ),
                        )
                    }
                } else {
                    ("200 OK", r#"{"status":"ok"}"#.to_string())
                };
                let mut stream = reader.into_inner();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (base, queries)
    }

    /// Each request a [`recording_server`] saw: its first line and headers.
    type Recorded = std::sync::Arc<std::sync::Mutex<Vec<(String, Vec<(String, String)>)>>>;

    /// A one-thread HTTP server that answers 200 to everything and records
    /// each request's first line and lowercased header names and values.
    fn recording_server() -> (String, Recorded) {
        recording_server_with_contract(None)
    }
    fn recording_server_with_contract(contract: Option<&'static str>) -> (String, Recorded) {
        recording_server_with_replies(contract, vec![])
    }
    fn recording_server_with_replies(
        contract: Option<&'static str>,
        replies: Vec<(&'static str, &'static str)>,
    ) -> (String, Recorded) {
        recording_server_with_delay(contract, replies, Duration::ZERO)
    }
    fn recording_server_with_delay(
        contract: Option<&'static str>,
        replies: Vec<(&'static str, &'static str)>,
        delay: Duration,
    ) -> (String, Recorded) {
        use std::io::{BufRead, BufReader, Read, Write};
        let contract_header = contract
            .map(|v| format!("X-Quipu-Substring-Index: {v}\r\n"))
            .unwrap_or_default();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let mut headers = Vec::new();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.trim_end().split_once(':') {
                        let k = k.trim().to_ascii_lowercase();
                        if k == "content-length" {
                            length = v.trim().parse().unwrap_or(0);
                        }
                        headers.push((k, v.trim().to_string()));
                    }
                }
                let mut body = vec![0u8; length];
                let _ = reader.read_exact(&mut body);
                headers.push((
                    "test-body".into(),
                    String::from_utf8_lossy(&body).into_owned(),
                ));
                log.lock()
                    .unwrap()
                    .push((first.trim_end().to_string(), headers));
                let (status, reply) = if first.starts_with("POST ") {
                    replies.next().unwrap_or(("200 OK", r#"{"graphs":[]}"#))
                } else {
                    ("200 OK", r#"{"graphs":[]}"#)
                };
                if first.starts_with("POST ") {
                    std::thread::sleep(delay);
                }
                let mut stream = reader.into_inner();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nRetry-After: 0\r\n{contract_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (base, seen)
    }

    #[test]
    fn read_bearer_is_separate_from_write_authentication() {
        for signed in [false, true] {
            for configured in [false, true] {
                let (base, seen) = recording_server();
                let signer = signed.then(|| {
                    let mut signer =
                        super::super::attest::Signer::from_seed([7; 32], "s", "i").unwrap();
                    signer.audience = super::super::attest::Audience::LegacyV1;
                    signer
                });
                let backend =
                    RemoteBackend::connect(&base, "urn:g", Some("FAKE_WRITE".into()), signer, &[])
                        .unwrap()
                        .with_read_token(configured.then(|| "FAKE_READ".into()), &[])
                        .unwrap();
                for path in ["/query", "/resolve", "/update"] {
                    backend
                        .post(path, "application/json", "{}", path == "/update")
                        .unwrap();
                }
                let requests = seen.lock().unwrap();
                for (line, headers) in requests
                    .iter()
                    .filter(|(line, _)| line.starts_with("POST "))
                {
                    let write = line.starts_with("POST /update ");
                    let get = |key: &str| {
                        headers
                            .iter()
                            .find(|(name, _)| name == key)
                            .map(|(_, v)| v.as_str())
                    };
                    assert_eq!(
                        get("authorization"),
                        if write && !signed {
                            Some("Bearer FAKE_WRITE")
                        } else if !write && configured {
                            Some("Bearer FAKE_READ")
                        } else {
                            None
                        },
                        "{line}"
                    );
                    assert_eq!(
                        get(super::super::attest::HEADER).is_some(),
                        signed && (write || !configured),
                        "{line}"
                    );
                    if !write {
                        assert!(get("x-quipu-source").is_some(), "{headers:?}");
                        assert!(get("x-quipu-operation").is_some(), "{headers:?}");
                    }
                }
            }
        }
    }

    // Called in the priority test's isolated background child.
    pub(super) fn signed_background_retry_wire() {
        use base64::Engine as _;
        for path in ["/query", "/resolve"] {
            let (base, seen) =
                recording_server_with_replies(None, vec![("429 Too Many Requests", "busy")]);
            let mut signer = super::super::attest::Signer::from_seed([7; 32], "s", "i").unwrap();
            signer.audience = super::super::attest::Audience::LegacyV1;
            let backend = RemoteBackend::connect(&base, "urn:g", None, Some(signer), &[]).unwrap();
            backend.post(path, "application/json", "{}", false).unwrap();
            let requests = seen.lock().unwrap();
            let mut nonces = Vec::new();
            for (_, headers) in requests
                .iter()
                .filter(|(line, _)| line.starts_with(&format!("POST {path} ")))
            {
                assert!(headers
                    .iter()
                    .any(|(k, v)| k == "x-quipu-priority" && v == "background"));
                assert!(!headers.iter().any(|(k, _)| k == "authorization"));
                let mut attestations = headers
                    .iter()
                    .filter(|(k, _)| k == super::super::attest::HEADER);
                let (_, header) = attestations.next().expect("missing attestation");
                assert!(attestations.next().is_none(), "duplicate attestation");
                let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(header)
                    .unwrap();
                let envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                nonces.push(envelope["nonce"].as_str().unwrap().to_owned());
            }
            assert_eq!(nonces.len(), 2);
            assert_ne!(nonces[0], nonces[1]);
        }
    }

    #[test]
    fn read_bearer_survives_query_retries_with_a_signer() {
        for path in ["/query", "/resolve"]
            .into_iter()
            .filter(|path| *path == "/query" || super::super::config::background_reads())
        {
            let (base, seen) =
                recording_server_with_replies(None, vec![("429 Too Many Requests", "busy")]);
            let mut signer = super::super::attest::Signer::from_seed([7; 32], "s", "i").unwrap();
            signer.audience = super::super::attest::Audience::LegacyV1;
            let backend = RemoteBackend::connect(&base, "urn:g", None, Some(signer), &[])
                .unwrap()
                .with_read_token(Some("FAKE_READ".into()), &[])
                .unwrap();
            backend.post(path, "application/json", "{}", false).unwrap();
            let requests = seen.lock().unwrap();
            let queries: Vec<_> = requests
                .iter()
                .filter(|(line, _)| line.starts_with(&format!("POST {path} ")))
                .collect();
            assert_eq!(queries.len(), 2);
            for (_, headers) in queries {
                assert!(headers
                    .iter()
                    .any(|(k, v)| k == "authorization" && v == "Bearer FAKE_READ"));
                assert!(!headers
                    .iter()
                    .any(|(k, _)| k == super::super::attest::HEADER));
            }
        }
    }

    #[test]
    fn read_bearer_obeys_plain_http_transport_policy() {
        let (base, _) = recording_server();
        let mut backend = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        backend.base = "http://remote.example.org".into();
        assert_eq!(
            backend
                .with_read_token(Some("FAKE_READ".into()), &[])
                .err()
                .unwrap()
                .kind,
            ErrorKind::Config
        );
    }

    #[test]
    fn routed_full_text_refusal_has_no_snapshot_fallback() {
        let (base, seen) = recording_server_with_replies(
            None,
            vec![(
                "400 Bad Request",
                "substring contract cannot join a composed read",
            )],
        );
        let backend = RemoteBackend::connect(&base, "urn:g", None, None, &[])
            .unwrap()
            .with_read_token(Some("FAKE_READ".into()), &[])
            .unwrap();
        let error = backend
            .search_page(&crate::engine::SearchReq {
                query: "needle".into(),
                full: true,
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Refused);
        assert!(error.message.contains("routed graphs"), "{error:?}");
        assert!(error.message.contains("refusing a snapshot fallback"));
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[1]
            .1
            .iter()
            .any(|(k, v)| k == "x-quipu-require-substring" && v == "v6"));
    }

    // aegis-712c: a signed health check made every sd run wait on Quipu's
    // writer lock (signed reads spend their nonce there before dispatch). The
    // health check goes out unsigned even when a signer is configured; the
    // signer still signs the real request that follows.
    #[test]
    fn the_health_check_is_unsigned_even_with_a_signer() {
        let (base, seen) = recording_server();
        let mut signer = super::super::attest::Signer::from_seed([7; 32], "s", "i").unwrap();
        signer.audience = super::super::attest::Audience::LegacyV1;
        let remote = RemoteBackend::connect(&base, "urn:g", None, Some(signer), &[]).unwrap();
        remote
            .post(
                "/update",
                "application/sparql-update",
                "INSERT DATA {}",
                true,
            )
            .unwrap();
        let requests = seen.lock().unwrap().clone();
        let signed = |prefix: &str| {
            let (line, headers) = requests
                .iter()
                .find(|(l, _)| l.starts_with(prefix))
                .unwrap_or_else(|| panic!("{prefix} not sent: {requests:?}"));
            (
                line.clone(),
                headers
                    .iter()
                    .any(|(k, _)| k == super::super::attest::HEADER),
            )
        };
        assert!(!signed("GET /health").1, "health must not be signed");
        assert!(signed("POST /update").1, "the real write is still signed");
    }

    // aegis-1jh5en: every request seeds sends to quipu (the health check,
    // the graph listing, a signed-or-bearer POST and a graph-create POST)
    // carries the client label and the appropriate read/write declarations.
    #[test]
    fn every_quipu_request_carries_the_provenance_headers() {
        use clap::Parser;
        let cli =
            super::super::cli::Cli::try_parse_from(["sd", "show", "private-subject"]).unwrap();
        let _command_scope = super::super::command_context::Scope::new(&cli.command);
        let (base, seen) = recording_server();
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        remote.graph_iris().expect("graph listing");
        remote
            .post(
                "/update",
                "application/sparql-update",
                "INSERT DATA {}",
                true,
            )
            .unwrap();
        remote
            .post("/graph/create", "application/json", "{}", true)
            .unwrap();

        let expected = super::super::provenance::headers();
        let names: Vec<&str> = expected.iter().map(|(n, _)| *n).collect();
        // The producer always names an agent and a harness.
        assert!(names.contains(&"X-Quipu-Agent"), "{expected:?}");
        assert!(names.contains(&"X-Quipu-Harness"), "{expected:?}");

        let requests = seen.lock().unwrap().clone();
        let lines: Vec<&str> = requests.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(requests.len(), 4, "{lines:?}");
        for path in [
            "GET /health",
            "GET /graphs",
            "POST /update",
            "POST /graph/create",
        ] {
            assert!(
                lines.iter().any(|l| l.starts_with(path)),
                "{path} not sent: {lines:?}"
            );
        }
        for (line, headers) in &requests {
            let operation = if line.starts_with("GET /health") {
                Some("health")
            } else if line.starts_with("GET /graphs") {
                Some("graphs")
            } else {
                None
            };
            let read_expected;
            let expected = if let Some(operation) = operation {
                read_expected = super::super::provenance::read_headers_from(
                    |k| std::env::var(k).ok(),
                    super::super::provenance::hostname,
                    operation,
                );
                read_expected.as_slice()
            } else {
                expected
            };
            let names: Vec<&str> = expected.iter().map(|(n, _)| *n).collect();
            let get = |name: &str| {
                let name = name.to_ascii_lowercase();
                headers
                    .iter()
                    .filter(|(k, _)| *k == name)
                    .map(|(_, v)| v.as_str())
                    .collect::<Vec<_>>()
            };
            assert_eq!(get("X-Quipu-Client"), ["seeds/show"], "{line}");
            assert_eq!(get("X-Quipu-Operation"), ["show"], "{line}");
            for (name, value) in expected {
                assert_eq!(get(name), [value.as_str()], "{line}: {name}");
            }
            // Nothing beyond the computed set is sent as provenance.
            for (field, header) in super::super::provenance::FIELDS {
                if !names.contains(&header) {
                    assert!(get(header).is_empty(), "{line}: {field} sent unfilled");
                }
            }
        }
    }

    #[test]
    fn a_read_quipu_times_out_is_asked_again_in_halves() {
        let (base, queries) = timing_out_server();
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let ids: Vec<String> = (0..4).map(|i| format!("urn:s{i}")).collect();
        let refs: Vec<&String> = ids.iter().collect();
        let mut out = Facts::new();
        remote
            .read_subjects("urn:g", &refs, None, &mut out)
            .unwrap();
        assert_eq!(
            out.len(),
            4,
            "every subject read once the halves fit: {out:?}"
        );
        // 4 -> 2+2 -> 1+1+1+1: three timed-out reads, then four that answer.
        assert_eq!(queries.load(std::sync::atomic::Ordering::SeqCst), 7);

        // One subject that still times out is a definite error, never a gap.
        let lone = String::from("urn:slow");
        let e = remote
            .read_subjects("urn:g", &[&lone], None, &mut Facts::new())
            .unwrap_err();
        assert!(is_query_timeout(&e), "{}", e.message);
    }

    /// A one-thread HTTP server: `/health` is 200, and the n-th request to
    /// any other path (from 0) is answered by `reply(n)` as (status line,
    /// extra header lines, body). Returns the base URL and that count.
    fn scripted_server(
        reply: impl Fn(usize) -> (&'static str, String, String) + Send + 'static,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        scripted_requests(move |n, _| reply(n))
    }

    fn scripted_requests(
        reply: impl Fn(usize, &str) -> (&'static str, String, String) + Send + 'static,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = std::sync::Arc::clone(&count);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                }
                let _ = reader.read_exact(&mut vec![0u8; length]);
                let (status, headers, body) = if first.contains("/health") {
                    ("200 OK", String::new(), r#"{"status":"ok"}"#.to_string())
                } else {
                    reply(
                        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
                        &first,
                    )
                };
                let mut stream = reader.into_inner();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (base, count)
    }

    const EMPTY_SELECT: &str = r#"{"results":{"bindings":[]}}"#;

    fn shed(retry_after: &str) -> (&'static str, String, String) {
        (
            "429 Too Many Requests",
            format!("Retry-After: {retry_after}\r\n"),
            r#"{"error":"busy"}"#.to_string(),
        )
    }

    #[test]
    fn busy_read_during_create_distinguishes_sent_write_from_preflight() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        for (before, counts) in [(false, false), (false, true), (true, false)] {
            let updates = Arc::new(AtomicUsize::new(0));
            let seen = updates.clone();
            let (base, _) = scripted_requests(move |_, request| {
                if request.starts_with("POST /update ") {
                    seen.fetch_add(1, Ordering::SeqCst);
                    if counts {
                        (
                            "200 OK",
                            String::new(),
                            r#"{"asserted":0,"retracted":0}"#.into(),
                        )
                    } else {
                        ("204 No Content", String::new(), String::new())
                    }
                } else if before || seen.load(Ordering::SeqCst) > 0 {
                    shed("0")
                } else {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"boolean":false,"results":{"bindings":[]}}"#.into(),
                    )
                }
            });
            let mut remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
            let error = crate::engine::create(
                &mut remote,
                &ctx83l(),
                &crate::engine::CreateReq {
                    title: "busy read".into(),
                    intake_comment: counts.then(|| "note".into()),
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert_eq!(
                updates.load(Ordering::SeqCst),
                usize::from(!before),
                "{error:?}"
            );
            if before {
                assert_eq!(error.kind.exit_code(), 9);
            } else {
                assert_eq!(error.kind.exit_code(), 8, "{error:?}");
                let details = error.details.unwrap();
                assert_eq!(details["outcome"], "UNKNOWN");
                let id = details["item_ids"][0].as_str().unwrap();
                assert!(id.starts_with("f-") && error.message.contains(id));
            }
        }
    }

    #[test]
    fn busy_read_after_counted_commit_is_scoped_to_one_command() {
        let (base, _) = scripted_requests(|_, request| {
            if request.starts_with("POST /update ") {
                (
                    "200 OK",
                    String::new(),
                    r#"{"asserted":1,"retracted":0}"#.into(),
                )
            } else {
                (
                    "200 OK",
                    String::new(),
                    r#"{"boolean":false,"results":{"bindings":[]}}"#.into(),
                )
            }
        });
        let mut remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let busy = || Err::<(), _>(SdError::new(ErrorKind::Busy, "busy"));
        let mut id = String::new();
        let error = remote
            .with_write_tracking(|b| {
                id = seed_with_comments(b, "follow-up", 0);
                busy()
            })
            .unwrap_err();
        assert_eq!(error.kind.exit_code(), 8);
        assert_eq!(error.details.unwrap()["item_ids"], json!([id]));
        let error = remote.with_write_tracking(|_| busy()).unwrap_err();
        assert_eq!(error.kind.exit_code(), 9);
    }

    #[test]
    fn background_busy_reads_share_one_retry_and_cap_the_wait() {
        for (first, second, header) in [
            (429, 429, Some("99")),
            (503, 408, Some("2")),
            (408, 503, Some("0")),
            (429, 429, None),
        ] {
            let mut calls = 0;
            let mut waits = Vec::new();
            let result = retry_background_read(
                || {
                    calls += 1;
                    let code = if calls == 1 { first } else { second };
                    let mut wire = format!("HTTP/1.1 {code} Busy\r\nContent-Length: 0\r\n");
                    if let Some(value) = header {
                        wire.push_str(&format!("Retry-After: {value}\r\n"));
                    }
                    wire.push_str("\r\n");
                    Err(Box::new(ureq::Error::Status(code, wire.parse().unwrap())))
                },
                |wait| waits.push(wait),
            );
            assert_eq!(calls, 2);
            let base = match header {
                Some("99") => BUSY_WAIT_CAP,
                Some("2") => Duration::from_secs(2),
                Some("0") => Duration::ZERO,
                _ => Duration::from_secs(1),
            };
            // Jittered: never earlier than asked, at most half again.
            assert_eq!(waits.len(), 1);
            assert!(
                waits[0] >= base && waits[0] <= base + base / 2,
                "{waits:?} vs {base:?}"
            );
            assert!(
                matches!(result, Err(e) if matches!(*e, ureq::Error::Status(code, _) if code == second))
            );
        }
    }

    #[test]
    fn background_reads_do_not_replay_unmarked_failures_or_refusals() {
        for code in [400, 401, 403, 408, 500, 502, 503] {
            let mut calls = 0;
            let result = retry_background_read(
                || {
                    calls += 1;
                    Err(Box::new(ureq::Error::Status(
                        code,
                        ureq::Response::new(code, "Failure", "").unwrap(),
                    )))
                },
                |_| panic!("unexpected wait"),
            );
            assert!(result.is_err());
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn a_read_shed_with_429_is_asked_again_after_retry_after() {
        let (base, count) = scripted_server(|n| match n {
            0 => shed("1"),
            _ => ("200 OK", String::new(), EMPTY_SELECT.to_string()),
        });
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let start = std::time::Instant::now();
        let rows = remote.select("SELECT * WHERE { ?s ?p ?o }", None).unwrap();
        let took = start.elapsed();
        assert!(rows.is_empty());
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            took >= Duration::from_millis(900) && took < Duration::from_secs(4),
            "waited the 1s Retry-After: {took:?}"
        );
    }

    /// A truncated SELECT answer is never read as complete: a triple count,
    /// an id's subjects and an item's claims all refuse it as PARTIAL, while
    /// `select_marked` still hands the flag to a caller that can use it.
    #[test]
    fn a_truncated_select_refuses_instead_of_reading_as_complete() {
        const CUT: &str =
            r#"{"results":{"bindings":[{"n":{"type":"literal","value":"3"}}]},"truncated":true}"#;
        let (base, _) = scripted_server(|_| ("200 OK", String::new(), CUT.to_string()));
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let partial = |e: SdError| {
            assert_eq!(e.details.as_ref().unwrap()["category"], "PARTIAL", "{e:?}");
        };
        partial(
            remote
                .select("SELECT * WHERE { ?s ?p ?o }", None)
                .unwrap_err(),
        );
        partial(remote.count("urn:g", None).unwrap_err());
        partial(remote.occupied_child_ids(&["p.1".into()]).unwrap_err());
        partial(remote.subjects_of_id("x-1").unwrap_err());
        partial(remote.claims_of("x-1").unwrap_err());
        partial(remote.legacy_items().unwrap_err());
        let (rows, truncated) = remote
            .select_marked("SELECT * WHERE { ?s ?p ?o }", None)
            .unwrap();
        assert!(truncated);
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn jitter_never_waits_less_than_asked_and_at_most_half_again() {
        let wait = Duration::from_secs(2);
        assert_eq!(with_jitter(wait, 0), wait);
        assert_eq!(with_jitter(wait, 500), Duration::from_millis(2500));
        assert!(with_jitter(wait, 999) < Duration::from_secs(3));
        assert_eq!(with_jitter(wait, 5000), with_jitter(wait, 999));
        assert_eq!(with_jitter(Duration::ZERO, 999), Duration::ZERO);
        for _ in 0..50 {
            let j = jittered(wait);
            assert!(j >= wait && j < Duration::from_secs(3), "{j:?}");
        }
    }

    /// A batch read that would halve on a timeout must NOT halve on busy
    ///: the server started nothing, so smaller reads only add
    /// load. One request plus its one retry, then the busy error.
    #[test]
    fn a_busy_batch_read_is_never_narrowed() {
        let (base, count) = scripted_server(|_| shed("0"));
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let ids: Vec<String> = (0..4).map(|i| format!("urn:s{i}")).collect();
        let refs: Vec<&String> = ids.iter().collect();
        let e = remote
            .read_subjects("urn:g", &refs, None, &mut Facts::new())
            .unwrap_err();
        assert!(is_query_busy(&e), "{}", e.message);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn a_read_always_shed_is_a_bounded_busy_error_not_a_refusal() {
        let (base, count) = scripted_server(|_| shed("1"));
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let start = std::time::Instant::now();
        let e = remote
            .select("SELECT * WHERE { ?s ?p ?o }", None)
            .unwrap_err();
        let took = start.elapsed();
        // One request, then exactly one more after the jittered Retry-After
        //: two, as a 408 costs a gated caller, never 0.39's six.
        assert_eq!(BUSY_RETRIES, 1);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            took >= Duration::from_millis(900) && took <= Duration::from_secs(4),
            "{took:?}"
        );
        // Its own class: no caller reads it as a timeout and asks for less.
        assert!(is_query_busy(&e), "{}", e.message);
        assert!(!is_query_timeout(&e), "{}", e.message);
        assert!(!is_query_refusal(&e), "{}", e.message);
        // Machine-readable: the Busy kind (exit 9) and its details.code,
        // so no caller has to match the message.
        assert_eq!(e.kind, ErrorKind::Busy, "{}", e.message);
        assert_eq!(e.kind.exit_code(), 9);
        assert_eq!(
            e.details,
            Some(json!({
                "code": "read_not_started",
                "retryable": true,
                "http_status": 429,
                "retry_after_s": 1,
                "retry_after_ms": 1000,
            }))
        );
    }

    /// The busy class is the kind plus details.code, not the wording: a
    /// rewrapped message stays busy, and a FAILED error that merely quotes
    /// the old prefix is not busy.
    #[test]
    fn busy_is_classified_by_kind_and_code_not_by_message() {
        let busy = SdError::new(ErrorKind::Busy, "reworded by a caller")
            .with_details(json!({"code": READ_NOT_STARTED, "retry_after_ms": 2000}));
        assert!(is_query_busy(&busy));
        let quoted = SdError::failed(format!("{QUERY_BUSY}: quoted, not shed"));
        assert!(!is_query_busy(&quoted));
        let reader = SdError::new(ErrorKind::Busy, "push read BUSY")
            .with_details(json!({"code": "reader_starting"}));
        assert!(
            !is_query_busy(&reader),
            "the local reader is not a shed read"
        );
        let bare = SdError::new(ErrorKind::Busy, QUERY_BUSY);
        assert!(!is_query_busy(&bare), "no details, no class");
        let failed = SdError::failed("not busy").with_details(json!({"code": READ_NOT_STARTED}));
        assert!(!is_query_busy(&failed), "the kind is part of the class");
    }

    #[test]
    fn retry_after_reads_seconds_and_http_dates_capped() {
        let now = std::time::UNIX_EPOCH + Duration::from_secs(784_111_777); // Sun, 06 Nov 1994 08:49:37 GMT
        assert_eq!(
            http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(now),
            "IMF-fixdate parsed"
        );
        assert_eq!(
            retry_after(Some("Sun, 06 Nov 1994 08:49:40 GMT"), now),
            Duration::from_secs(3)
        );
        assert_eq!(
            retry_after(Some("Sun, 06 Nov 1994 08:49:30 GMT"), now),
            Duration::ZERO,
            "a past date waits nothing"
        );
        assert_eq!(
            retry_after(Some("Mon, 07 Nov 1994 08:49:37 GMT"), now),
            BUSY_WAIT_CAP
        );
        assert_eq!(retry_after(Some("2"), now), Duration::from_secs(2));
        assert_eq!(retry_after(Some("3600"), now), BUSY_WAIT_CAP);
        assert_eq!(retry_after(None, now), Duration::from_secs(1));
        assert_eq!(retry_after(Some("soon"), now), Duration::from_secs(1));
        assert_eq!(http_date("Sun, 06 Foo 1994 08:49:37 GMT"), None);
    }

    #[test]
    fn a_read_with_an_http_date_retry_after_is_asked_again() {
        let (base, count) = scripted_server(|n| match n {
            // A date already past: ask again without waiting.
            0 => shed("Sun, 06 Nov 1994 08:49:37 GMT"),
            _ => ("200 OK", String::new(), EMPTY_SELECT.to_string()),
        });
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let start = std::time::Instant::now();
        remote.select("SELECT * WHERE { ?s ?p ?o }", None).unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn a_write_shed_with_429_is_not_replayed() {
        let (base, count) = scripted_server(|_| shed("1"));
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let (unknown, e) = remote
            .send(
                "/update",
                "application/sparql-update",
                "INSERT DATA {}",
                true,
            )
            .unwrap_err();
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!unknown, "a 429 is definite: nothing was written");
        assert!(!is_query_timeout(&e), "{}", e.message);
        assert_eq!(e.details, Some(json!({"http_status": 429})));
    }

    #[test]
    fn a_read_answered_408_is_not_retried() {
        let (base, count) = scripted_server(|_| {
            (
                "408 Request Timeout",
                String::new(),
                r#"{"error":"query timeout"}"#.to_string(),
            )
        });
        let remote = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let e = remote
            .select("SELECT * WHERE { ?s ?p ?o }", None)
            .unwrap_err();
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(is_query_timeout(&e), "{}", e.message);
        assert_eq!(e.details, Some(json!({"http_status": 408})));
    }

    #[test]
    fn a_token_is_never_sent_over_plain_http_to_another_host() {
        // No network probe or host exception: signed-only traffic passes the
        // same production gate, while a bearer (even beside a signer) refuses.
        assert!(require_token_transport("http://server.example.org", false, &[]).is_ok());
        assert!(require_token_transport("http://server.example.org", true, &[]).is_err());
        assert!(secure_enough("https://quipu.example.org"));
        assert!(secure_enough("http://localhost:8080"));
        assert!(secure_enough("http://127.0.0.1:9/x"));
        assert!(secure_enough("http://[::1]:9"));
        assert!(!secure_enough("http://quipu.example.org"));
        assert!(!secure_enough("http://localhost.evil.example.org"));
        assert!(!secure_enough("http://user@quipu.example.org"));
        let e = RemoteBackend::connect(
            "http://quipu.example.org",
            "urn:g",
            Some("t".into()),
            None,
            &[],
        )
        .err()
        .unwrap();
        assert_eq!(e.kind, ErrorKind::Config);
        assert!(
            e.message.contains("allow_plain_http_hosts"),
            "{}",
            e.message
        );
    }

    #[test]
    fn plain_http_is_allowed_only_to_exactly_listed_hosts() {
        let ok = vec![
            "quipu.internal.example".to_string(),
            "lan.example.org:8080".to_string(),
        ];
        assert!(plain_http_allowed("http://quipu.internal.example", &ok));
        assert!(plain_http_allowed("http://QUIPU.internal.example/x", &ok));
        assert!(plain_http_allowed("http://quipu.internal.example:80/", &ok));
        assert!(plain_http_allowed("http://lan.example.org:8080/q", &ok));
        // host:port entries admit only that port
        assert!(!plain_http_allowed("http://lan.example.org:9090", &ok));
        assert!(!plain_http_allowed("http://lan.example.org", &ok));
        // never a suffix or prefix match
        assert!(!plain_http_allowed(
            "http://quipu.internal.example.evil.example.org",
            &ok
        ));
        assert!(!plain_http_allowed(
            "http://evilquipu.internal.example",
            &ok
        ));
        // userinfo cannot smuggle a listed host
        assert!(!plain_http_allowed(
            "http://quipu.internal.example@evil.example.org",
            &ok
        ));
        assert!(!plain_http_allowed("http://other.example.org", &ok));
        assert!(!plain_http_allowed("http://quipu.internal.example", &[]));
        // not an http URL: this allowance is not what decides
        assert!(!plain_http_allowed("ftp://quipu.internal.example", &ok));
    }

    #[test]
    fn a_listed_host_passes_the_token_check_and_an_unlisted_one_is_refused() {
        // Port 9 on the loopback-free TEST-NET: the token check runs first, so
        // a refusal is Config and a pass reaches the health check (Unreachable).
        let ok = vec!["192.0.2.1:9".to_string()];
        let e = RemoteBackend::connect("http://192.0.2.1:9", "urn:g", Some("t".into()), None, &ok)
            .err()
            .unwrap();
        assert_ne!(e.kind, ErrorKind::Config, "{}", e.message);
        let e = RemoteBackend::connect("http://192.0.2.2:9", "urn:g", Some("t".into()), None, &ok)
            .err()
            .unwrap();
        assert_eq!(e.kind, ErrorKind::Config);
    }

    #[test]
    fn search_membership_preserves_identifier_and_shadow_validation() {
        use quipu::sparql::{query_temporal, TemporalContext};
        use quipu::store::Datum;
        use quipu::types::{Op, Value};

        let (base, _) = recording_server_with_replies(Some("v6"), vec![]);
        let backend = RemoteBackend::connect(&base, "urn:search", None, None, &[]).unwrap();
        let mut store = quipu::Store::open_in_memory().unwrap();
        let main = store.graph_create("urn:search").unwrap();
        let ephemeral = vocab::ephemeral_graph("urn:search");
        let eph = store.graph_create(&ephemeral).unwrap();
        let mut facts = Vec::new();
        let mut add = |subject: &str, predicate: String, object: Obj| {
            let value = match object {
                Obj::Iri(iri) => Value::Ref(store.intern(&iri).unwrap()),
                Obj::Str(value) => Value::Str(value),
                Obj::Lang { lexical, lang } => Value::Lang { lexical, lang },
                _ => unreachable!(),
            };
            facts.push(Datum {
                entity: store.intern(subject).unwrap(),
                attribute: store.intern(&predicate).unwrap(),
                value,
                valid_from: "2026-01-01T00:00:00Z".into(),
                valid_to: None,
                op: Op::Assert,
            });
        };
        for subject in [
            "urn:plain",
            "urn:missing",
            "urn:lang",
            "urn:shadowed",
            "urn:multiple",
            "urn:label",
            "urn:fallback-blocked",
        ] {
            add(subject, vocab::RDF_TYPE.into(), Obj::Iri(term::work_item()));
            if subject != "urn:label" {
                add(
                    subject,
                    term::name(),
                    Obj::Str(
                        if subject == "urn:fallback-blocked" {
                            "other"
                        } else {
                            "needle"
                        }
                        .into(),
                    ),
                );
            }
            if subject != "urn:missing" {
                add(
                    subject,
                    term::identifier(),
                    if subject == "urn:lang" {
                        Obj::Lang {
                            lexical: subject.into(),
                            lang: "en".into(),
                        }
                    } else {
                        Obj::Str(subject.into())
                    },
                );
            }
        }
        add(
            "urn:multiple",
            term::identifier(),
            Obj::Str("unshadowed".into()),
        );
        for subject in ["urn:label", "urn:fallback-blocked"] {
            add(subject, vocab::RDFS_LABEL.into(), Obj::Str("needle".into()));
        }
        store
            .transact_graph_batches(&[(main, facts)], "2026-01-01T00:00:00Z", None, None)
            .unwrap();
        let mut shadows = Vec::new();
        for (subject, id) in [("urn:e1", "urn:shadowed"), ("urn:e2", "urn:multiple")] {
            for (predicate, value) in [
                (
                    vocab::RDF_TYPE.to_string(),
                    Value::Ref(store.intern(&term::work_item()).unwrap()),
                ),
                (term::identifier(), Value::Str(id.into())),
            ] {
                shadows.push(Datum {
                    entity: store.intern(subject).unwrap(),
                    attribute: store.intern(&predicate).unwrap(),
                    value,
                    valid_from: "2026-01-01T00:00:00Z".into(),
                    valid_to: None,
                    op: Op::Assert,
                });
            }
        }
        store
            .transact_graph_batches(&[(eph, shadows)], "2026-01-01T00:00:00Z", None, None)
            .unwrap();
        for full in [false, true] {
            let branches = backend
                .search_branches("\"needle\"", full, "urn:search")
                .join(" UNION ");
            let query =
                format!("SELECT DISTINCT ?s WHERE {{ GRAPH <urn:search> {{ {branches} }} }}");
            let result = query_temporal(&store, &query, &TemporalContext::default()).unwrap();
            // Plain identity, one unshadowed identifier, and label fallback.
            assert_eq!(result.rows().len(), 3, "{result:?}");
        }
    }

    #[test]
    fn bounded_search_selects_cross_field_hits_before_capping() {
        use quipu::sparql::{query_temporal, TemporalContext};
        use quipu::store::Datum;
        use quipu::types::{Op, Value};

        let (base, _) = recording_server_with_replies(Some("v6"), vec![]);
        let backend = RemoteBackend::connect(&base, "urn:search", None, None, &[]).unwrap();
        let graphs = backend.both_graphs();
        let mut store = quipu::Store::open_in_memory().unwrap();
        let mut batches = Vec::new();
        for (i, graph) in graphs.iter().enumerate() {
            let mut facts = vec![];
            for n in 0..100 {
                let id = format!("urn:hit-{i}-{n}");
                let entity = store.intern(&id).unwrap();
                let title = if n >= 80 { "Gemini" } else { "other" };
                for (predicate, value) in [
                    (
                        vocab::RDF_TYPE.into(),
                        Value::Ref(store.intern(&term::work_item()).unwrap()),
                    ),
                    (term::identifier(), Value::Str(id.clone())),
                    (term::name(), Value::Str(title.into())),
                    (term::description(), Value::Str("application".into())),
                ] {
                    facts.push(Datum {
                        entity,
                        attribute: store.intern(&predicate).unwrap(),
                        value,
                        valid_from: "2026-01-01T00:00:00Z".into(),
                        valid_to: None,
                        op: Op::Assert,
                    });
                }
            }
            batches.push((store.graph_create(graph).unwrap(), facts));
        }
        store
            .transact_graph_batches(&batches, "2026-01-01T00:00:00Z", None, None)
            .unwrap();
        for (any, expected) in [(false, 40), (true, 41)] {
            let req = crate::engine::SearchReq {
                query: "Gemini app".into(),
                any,
                limit: Some(40),
                ..Default::default()
            };
            let query = backend.search_candidate_query(&req, &graphs, 41).unwrap();
            assert!(!query.contains("ORDER BY"));
            assert_eq!(query.matches("LIMIT").count(), 1);
            let result = query_temporal(&store, &query, &TemporalContext::default()).unwrap();
            assert_eq!(result.rows().len(), expected);
        }
    }

    #[test]
    fn bounded_search_has_one_identity_request_and_refuses_more() {
        for (full, any) in [(false, false), (false, true), (true, false), (true, true)] {
            let (base, seen) = recording_server_with_replies(
                Some("v6"),
                vec![
                    ("200 OK", r#"{"boolean":true}"#),
                    ("200 OK", r#"{"boolean":false}"#),
                    (
                        "200 OK",
                        r#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:a"}},{"s":{"type":"uri","value":"urn:b"}}]}}"#,
                    ),
                ],
            );
            let backend = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
            let error = backend
                .search_page(&crate::engine::SearchReq {
                    query: "beads RETIRED".into(),
                    any,
                    full,
                    limit: Some(1),
                    ..Default::default()
                })
                .unwrap_err();
            assert!(
                error.message.contains("more than 1 matching identities"),
                "{error:?}"
            );
            assert!(backend.search_deadline.get().is_none());
            let requests = seen.lock().unwrap();
            let bodies = requests
                .iter()
                .flat_map(|(_, headers)| headers.iter())
                .filter(|(name, _)| name == "test-body")
                .filter_map(|(_, body)| serde_json::from_str::<Json>(body).ok())
                .filter_map(|body| body["query"].as_str().map(str::to_owned))
                .filter(|query| query.starts_with("SELECT DISTINCT ?s WHERE"))
                .collect::<Vec<_>>();
            assert_eq!(bodies.len(), 1, "{requests:?}");
            assert!(bodies[0].ends_with("LIMIT 2"), "{}", bodies[0]);
            assert_eq!(bodies[0].contains(&term::comment_on()), full);
            // An empty ephemeral graph needs no second set of text probes.
            assert_eq!(
                bodies[0].matches("CONTAINS(").count(),
                if full { 10 } else { 6 }
            );
            assert!(!bodies[0].contains("ORDER BY"));
            for term in ["beads", "retired"] {
                assert!(bodies[0].contains(&format!("\"{term}\"")), "{}", bodies[0]);
            }
        }
    }

    #[test]
    fn a_pinned_query_body_names_its_pin_once() {
        let body = pin_query_body(r#"{"query":"ASK {}"}"#, 7).unwrap();
        let value: Json = serde_json::from_str(&body).unwrap();
        assert_eq!(value, json!({"query": "ASK {}", "tx": 7}));
        let same = pin_query_body(r#"{"query":"ASK {}","tx":7}"#, 7).unwrap();
        assert_eq!(serde_json::from_str::<Json>(&same).unwrap(), value);
        let other = pin_query_body(r#"{"query":"ASK {}","tx":8}"#, 7).unwrap_err();
        assert_eq!(other.kind, ErrorKind::Refused);
        assert!(pin_query_body("ASK {}", 7).is_err());
        assert!(pin_query_body("[1]", 7).is_err());
    }

    #[test]
    fn a_pinned_show_gates_vocabulary_on_current_state_and_reads_the_item_at_its_pin() {
        let (base, seen) = recording_server_with_replies(
            None,
            vec![
                (
                    "200 OK",
                    r#"{"results":{"bindings":[{"probe":{"type":"literal","value":"complete"}}]}}"#,
                ),
                ("200 OK", r#"{"results":{"bindings":[]}}"#),
            ],
        );
        let mut backend = RemoteBackend::connect(&base, "urn:board", None, None, &[]).unwrap();
        backend.pin_reads(7);
        assert!(backend
            .simple_show("sd-one", "fixture")
            .unwrap()
            .unwrap()
            .seeds
            .is_empty());
        // A pinned backend never writes and sends nothing when asked to.
        let write = backend
            .post("/query", "application/json", r#"{"query":"ASK {}"}"#, true)
            .unwrap_err();
        assert_eq!(write.kind, ErrorKind::Refused);
        let requests = seen.lock().unwrap();
        assert_eq!(
            requests.len(),
            3,
            "health, the vocabulary gate, one item read"
        );
        let body = |i: usize| -> Json {
            let (_, body) = requests[i]
                .1
                .iter()
                .find(|(k, _)| k == "test-body")
                .unwrap();
            serde_json::from_str(body).unwrap()
        };
        assert!(body(1).get("tx").is_none(), "the gate reads current state");
        assert!(body(1)["query"].as_str().unwrap().contains("main_legacy"));
        assert_eq!(body(2)["tx"], 7);
        let item = body(2)["query"].as_str().unwrap().to_string();
        assert!(item.contains(&vocab::item_iri("sd-one")));
        assert!(!item.contains("main_legacy"));
    }

    #[test]
    fn operations_log_timeout_is_unknown_without_board_fallback() {
        let (base, seen) = recording_server_with_replies(
            None,
            vec![("408 Request Timeout", r#"{"error":"query timeout"}"#)],
        );
        let backend = RemoteBackend::connect(&base, "urn:board#part", None, None, &[]).unwrap();
        let error = backend.operations_record("sd-one").unwrap_err();
        assert!(error.message.contains("UNKNOWN"), "{error:?}");
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2, "health and one exact read");
        let (_, body) = requests[1]
            .1
            .iter()
            .find(|(k, _)| k == "test-body")
            .unwrap();
        let payload: Json = serde_json::from_str(body).unwrap();
        let query = payload["query"].as_str().unwrap();
        assert!(query.contains("GRAPH <urn:board#part-operations-log>"));
        assert!(query.contains(&vocab::item_iri("sd-one")));
        assert!(!query.contains("GRAPH <urn:board#part>"));
    }

    #[test]
    fn bounded_search_candidate_timeout_stops_before_metadata() {
        let (base, seen) = recording_server_with_replies(
            Some("v6"),
            vec![
                ("200 OK", r#"{"boolean":true}"#),
                ("200 OK", r#"{"boolean":false}"#),
                ("408 Request Timeout", r#"{"error":"query timeout"}"#),
            ],
        );
        let backend = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let error = backend
            .search_page(&crate::engine::SearchReq {
                query: "Gemini app".into(),
                limit: Some(40),
                ..Default::default()
            })
            .unwrap_err();
        for expected in [
            "UNKNOWN",
            "client deadline",
            "no retry",
            "search candidate selection",
        ] {
            assert!(error.message.contains(expected), "{error:?}");
        }
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 4, "health, readiness, overlay, candidates");
        assert!(requests[3]
            .1
            .iter()
            .any(|(key, body)| key == "test-body" && body.contains("LIMIT 41")));
        assert!(backend.search_deadline.get().is_none());
        assert!(!backend.require_substring.get());
    }

    #[test]
    fn bounded_search_timeout_is_unknown_without_retry() {
        let (base, seen) = recording_server_with_replies(
            Some("v6"),
            vec![
                ("408 Request Timeout", r#"{"error":"query timeout"}"#),
                ("200 OK", r#"{"boolean":true}"#),
            ],
        );
        let backend = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let error = backend
            .search_page(&crate::engine::SearchReq {
                query: "needle".into(),
                ..Default::default()
            })
            .unwrap_err();
        assert!(error.message.contains("UNKNOWN"), "{error:?}");
        assert!(error.message.contains("client deadline"), "{error:?}");
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "health and one readiness request"
        );
        assert!(backend.search_deadline.get().is_none());
        assert!(!backend.require_substring.get());
    }

    #[test]
    fn bounded_search_client_deadline_stops_a_slow_response_without_retry() {
        let (base, seen) =
            recording_server_with_delay(Some("v6"), vec![], Duration::from_millis(250));
        let backend = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        let start = std::time::Instant::now();
        backend
            .search_deadline
            .set(Some(start + Duration::from_millis(50)));
        let error = backend
            .post("/query", "application/json", "{}", false)
            .unwrap_err();
        assert!(error.message.contains("UNKNOWN"), "{error:?}");
        assert!(start.elapsed() < Duration::from_millis(200));
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "health and one search request"
        );
    }

    #[test]
    fn bounded_search_expired_deadline_sends_nothing() {
        let (base, seen) = recording_server();
        let backend = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
        backend
            .search_deadline
            .set(Some(std::time::Instant::now() - Duration::from_millis(1)));
        let error = backend
            .post("/query", "application/json", "{}", false)
            .unwrap_err();
        assert!(error.message.contains("UNKNOWN"));
        assert_eq!(seen.lock().unwrap().len(), 1, "health only");
    }

    #[test]
    fn bounded_search_refuses_unbounded_limits_before_queries() {
        for limit in [0, 101, usize::MAX] {
            let (base, seen) = recording_server();
            let backend = RemoteBackend::connect(&base, "urn:g", None, None, &[]).unwrap();
            let error = backend
                .search_page(&crate::engine::SearchReq {
                    query: "needle".into(),
                    limit: Some(limit),
                    ..Default::default()
                })
                .unwrap_err();
            assert_eq!(error.kind, ErrorKind::Usage);
            assert_eq!(seen.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn full_search_contract_refuses_missing_or_wrong_echo_and_restores_scope() {
        for (full, echo) in [
            (false, None),
            (false, Some("wrong")),
            (true, None),
            (true, Some("wrong")),
        ] {
            let (base, seen) = recording_server_with_contract(echo);
            let backend =
                RemoteBackend::connect(&base, "https://example.org/project", None, None, &[])
                    .unwrap();
            let req = crate::engine::SearchReq {
                query: "needle".into(),
                full,
                ..Default::default()
            };
            let error = backend.search_page(&req).unwrap_err();
            assert!(
                error.message.contains("did not acknowledge readiness"),
                "{error:?}"
            );
            assert!(!backend.require_substring.get());
            let requests = seen.lock().unwrap();
            assert_eq!(requests.len(), 2, "health plus cheap readiness only");
            assert!(requests[1]
                .1
                .iter()
                .any(|(k, v)| k == "x-quipu-require-substring" && v == "v6"));
            drop(requests);
            backend
                .post("/query", "application/json", r#"{"query":"ASK {}"}"#, false)
                .unwrap();
            assert!(!seen
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .1
                .iter()
                .any(|(k, _)| k == "x-quipu-require-substring"));
        }
    }

    #[test]
    fn full_search_contract_accepts_only_current_echo() {
        let (base, _) = recording_server_with_contract(Some("v6"));
        let backend =
            RemoteBackend::connect(&base, "https://example.org/project", None, None, &[]).unwrap();
        backend.require_substring.set(true);
        assert!(backend
            .post("/query", "application/json", r#"{"query":"ASK {}"}"#, false)
            .is_ok());
    }

    #[test]
    fn full_search_contract_refuses_unindexable_terms_before_any_query() {
        for (full, term) in [false, true].into_iter().flat_map(|full| {
            ["a", "ab", "  ab  ", "éé", "😃😃", "needle\0"]
                .into_iter()
                .map(move |term| (full, term))
        }) {
            let (base, seen) = recording_server_with_contract(Some("v6"));
            let backend =
                RemoteBackend::connect(&base, "https://example.org/project", None, None, &[])
                    .unwrap();
            let req = crate::engine::SearchReq {
                query: term.into(),
                full,
                ..Default::default()
            };
            assert!(backend
                .search_page(&req)
                .unwrap_err()
                .message
                .contains("unindexed scan"));
            assert!(!backend.require_substring.get());
            assert_eq!(seen.lock().unwrap().len(), 1, "health only for {term:?}");
        }
    }

    /// A quipu-server of our own on a free loopback port, killed on drop.
    pub(super) struct Server {
        child: std::process::Child,
        pub(super) base: String,
        dir: std::path::PathBuf,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let pid = self.child.id();
            let status = self.child.try_wait();
            let _ = self.child.kill();
            let _ = self.child.wait();
            if std::thread::panicking() {
                use std::io::{Read, Seek, SeekFrom};
                eprintln!("owned quipu fixture pid={pid} status_before_cleanup={status:?}");
                if let Ok(mut log) = std::fs::File::open(self.dir.join("server.stderr")) {
                    if let Ok(metadata) = log.metadata() {
                        let _ = log.seek(SeekFrom::Start(metadata.len().saturating_sub(16_384)));
                        let mut tail = Vec::new();
                        let _ = log.take(16_384).read_to_end(&mut tail);
                        eprintln!(
                            "owned quipu fixture stderr tail:\n{}",
                            String::from_utf8_lossy(&tail)
                        );
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Start `SEEDS_TEST_QUIPU_SERVER`, or `None` when it is not set.
    pub(super) fn quipu_server() -> Option<Server> {
        let bin = std::env::var("SEEDS_TEST_QUIPU_SERVER").ok()?;
        Some(quipu_server_config(&bin, None))
    }

    pub(super) fn quipu_server_config(bin: &str, config: Option<&str>) -> Server {
        for attempt in 0..5 {
            let dir = std::env::temp_dir().join(format!(
                "seeds-remote-test-{}-{attempt}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(config) = config {
                std::fs::create_dir_all(dir.join(".bobbin")).unwrap();
                std::fs::write(dir.join(".bobbin/config.toml"), config).unwrap();
            }
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            if let Ok(prepare) = std::env::var("SEEDS_TEST_QUIPU_INDEX_PREPARER") {
                let status = std::process::Command::new(prepare)
                    .args([dir.join("q.db").to_str().unwrap(), "--provision"])
                    .current_dir(&dir)
                    .env("HOME", &dir)
                    .status()
                    .unwrap();
                assert!(
                    status.success(),
                    "explicit owned-fixture index preparation failed"
                );
            }
            let stderr = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dir.join("server.stderr"))
                .unwrap();
            let child = std::process::Command::new(bin)
                .args(["--db", dir.join("q.db").to_str().unwrap()])
                .args(["--bind", &format!("127.0.0.1:{port}")])
                .current_dir(&dir)
                .env("HOME", &dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::from(stderr))
                .spawn()
                .unwrap();
            let mut server = Server {
                child,
                base: format!("http://127.0.0.1:{port}"),
                dir,
            };
            for _ in 0..100 {
                if !matches!(server.child.try_wait(), Ok(None)) {
                    break; // ours exited: the port was taken
                }
                let healthy = ureq::get(&format!("{}/health", server.base))
                    .timeout(Duration::from_secs(2))
                    .call()
                    .is_ok();
                if healthy && matches!(server.child.try_wait(), Ok(None)) {
                    return server;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        panic!("quipu-server did not start");
    }

    /// Run a SPARQL update on the server; the transaction it committed.
    ///
    /// The tx is read from `GET /transactions` (the newest id), never from
    /// the `/update` answer: released quipu-server 0.11.0 (CI's pin) answers
    /// `/update` with an empty body.
    fn update(remote: &RemoteBackend, sparql: &str) -> u64 {
        let before = latest_tx(remote);
        remote
            .post(
                "/update",
                "application/x-www-form-urlencoded",
                &format!("update={}", form_encode(sparql)),
                true,
            )
            .unwrap();
        let tx = latest_tx(remote);
        assert!(tx > before, "the update committed no transaction");
        tx
    }

    /// The store's newest transaction id.
    pub(super) fn latest_tx(remote: &RemoteBackend) -> u64 {
        let body = ureq::get(&format!("{}/transactions", remote.base))
            .call()
            .unwrap()
            .into_string()
            .unwrap();
        let v: Json = serde_json::from_str(&body).unwrap();
        v["transactions"]
            .as_array()
            .unwrap_or_else(|| panic!("no transactions in {body}"))
            .iter()
            .filter_map(|t| t["id"].as_u64())
            .max()
            .unwrap_or(0)
    }

    /// Facts with each subject's facts in one order, so two reads compare.
    fn sorted(mut f: Facts) -> Facts {
        for v in f.values_mut() {
            v.sort();
        }
        f
    }

    // aegis-aane52 S1: the batched read returns exactly the facts the old
    // whole-graph scan did, now and as of an earlier transaction, including
    // subjects seeds never types, and lists every seed and comment by class
    // (a fallback scan finds only the subjects of no listed class).
    #[test]
    fn the_batched_graph_read_equals_the_whole_graph_scan() {
        let Some(server) = quipu_server() else {
            eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
            return;
        };
        let graph = "https://seeds.local/project/equiv";
        let mut remote = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        // Pages of 7 subjects, so 250 seeds and their comments span many.
        remote.subject_page = 7;
        remote.register_graph(false).unwrap();

        let action = term::work_item();
        let comment = term::comment();
        let mut nt = String::new();
        let seeds = 250;
        let mut comments = 0;
        for i in 0..seeds {
            // Ids whose IRIs sort differently by byte and by number.
            let id = format!("eq-{i}{}", if i % 3 == 0 { "a.b" } else { "" });
            let s = vocab::item_iri(&id);
            nt.push_str(&format!(
                "<{s}> a <{action}> ; <{}> \"{id}\" ; <{}> \"title {i}\" ; \
                 <{}> {i} ; <{}> \"line one\\nline \\\"two\\\"\" .\n",
                term::identifier(),
                term::name(),
                term::priority(),
                term::description(),
            ));
            if i > 0 {
                nt.push_str(&format!(
                    "<{s}> <{}> <{}> .\n",
                    term::blocked_on(),
                    vocab::item_iri(&format!("eq-{}", i - 1))
                ));
            }
            for n in 1..=(i % 3) {
                let c = vocab::comment_iri(&id, n as u64);
                nt.push_str(&format!(
                    "<{c}> a <{comment}> ; <{}> <{s}> ; <{}> {n} ; <{}> \"c{n}\"@en .\n",
                    term::comment_on(),
                    term::comment_index(),
                    term::text(),
                ));
                comments += 1;
            }
        }
        // Subjects seeds never writes: one untyped (and not ASCII), one of
        // another class.
        nt.push_str("<urn:x:annotation-\u{e9}> <urn:x:note> \"from another writer\" ; <urn:x:on> <urn:x:thing> .\n");
        nt.push_str("<urn:x:event> a <https://schema.org/Event> ; <urn:x:when> \"2026-10-07\"^^<http://www.w3.org/2001/XMLSchema#date> .\n");
        let tx1 = update(
            &remote,
            &format!("INSERT DATA {{ GRAPH <{graph}> {{ {nt} }} }}"),
        );
        assert!(comments > 100, "enough comments to matter: {comments}");

        let (batched, unlisted) = remote
            .graph_facts_listing(graph, None, &listed_classes())
            .unwrap();
        let scanned = remote.graph_facts_scan(graph, None).unwrap();
        assert_eq!(scanned.len(), seeds + comments + 2);
        assert_eq!(sorted(batched.clone()), sorted(scanned));
        // Only the two foreign subjects needed the fallback: every seed and
        // every comment was listed by its class.
        assert_eq!(unlisted, 2, "subjects found only by the fallback scan");
        assert_eq!(
            remote.graph_facts(graph, None).unwrap().len(),
            batched.len()
        );

        // Change the graph, then read as of before the change.
        let first = vocab::item_iri("eq-1");
        update(
            &remote,
            &format!(
                "DELETE {{ GRAPH <{graph}> {{ <{first}> ?p ?o }} }} \
                 INSERT {{ GRAPH <{graph}> {{ <urn:x:late> <urn:x:p> \"late\" . }} }} \
                 WHERE {{ GRAPH <{graph}> {{ <{first}> ?p ?o }} }}"
            ),
        );
        let then = sorted(remote.graph_facts(graph, Some(tx1)).unwrap());
        assert_eq!(
            then,
            sorted(remote.graph_facts_scan(graph, Some(tx1)).unwrap())
        );
        assert_eq!(
            then,
            sorted(batched),
            "as of tx {tx1}, the graph as written"
        );
        let now = sorted(remote.graph_facts(graph, None).unwrap());
        assert_eq!(now, sorted(remote.graph_facts_scan(graph, None).unwrap()));
        assert!(!now.contains_key(&first) && now.contains_key("urn:x:late"));

        // The targeted read (writes' checks) answers the same facts.
        let some: BTreeSet<String> = now.keys().take(150).cloned().collect();
        let (main, eph) = remote.subjects_facts(&some).unwrap();
        assert!(eph.is_empty());
        let want: Facts = now.into_iter().filter(|(k, _)| some.contains(k)).collect();
        assert_eq!(sorted(main), want);

        // An empty graph reads as empty, not as an error.
        let empty = "https://seeds.local/project/empty";
        assert!(remote.graph_facts(empty, None).unwrap().is_empty());

        // quipu caps /query at 10,000 rows and, in the W3C JSON seeds reads,
        // says nothing about it: a subject with more facts than that must be
        // refused, never read as complete.
        let fat_graph = "https://seeds.local/project/fat";
        remote
            .post(
                "/graph/create",
                "application/json",
                &json!({ "graph": fat_graph }).to_string(),
                true,
            )
            .unwrap();
        let fat = vocab::item_iri("fat-1");
        let small = vocab::item_iri("fat-2");
        let mut nt = format!("<{small}> a <{action}> . <{fat}> a <{action}> .\n");
        for n in 0..ROW_CAP {
            nt.push_str(&format!("<{fat}> <urn:x:n> {n} .\n"));
        }
        update(
            &remote,
            &format!("INSERT DATA {{ GRAPH <{fat_graph}> {{ {nt} }} }}"),
        );
        let e = remote
            .read_subjects(fat_graph, &[&small, &fat], None, &mut Facts::new())
            .unwrap_err();
        assert!(e.message.contains("even read alone"), "{}", e.message);
        assert!(remote.graph_facts(fat_graph, None).is_err());
        let mut alone = Facts::new();
        remote
            .read_subjects(fat_graph, &[&small], None, &mut alone)
            .unwrap();
        assert_eq!(alone[&small].len(), 1);
    }

    // A snapshot pins one watermark: under steady concurrent writes that
    // change the graph's size, the read still answers the graph exactly as
    // of one transaction, in one pass (the same /query requests as a quiet
    // read) and one /watermark request, never a retry.
    #[test]
    fn a_snapshot_under_steady_writes_reads_one_watermark_without_retrying() {
        let Some(server) = quipu_server() else {
            eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
            return;
        };
        let graph = "https://seeds.local/project/pinned";
        let mut remote = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        remote.register_graph(false).unwrap();
        let action = term::work_item();
        let seed = |id: &str| {
            format!(
                "<{}> a <{action}> ; <{}> \"{id}\" ; <{}> \"title {id}\" .\n",
                vocab::item_iri(id),
                term::identifier(),
                term::name(),
            )
        };
        let nt: String = (0..20).map(|i| seed(&format!("pin-{i}"))).collect();
        update(
            &remote,
            &format!("INSERT DATA {{ GRAPH <{graph}> {{ {nt} }} }}"),
        );

        // Servers older than /watermark (the older releases in the CI matrix)
        // answer 404: there the snapshot takes the unpinned fallback, says so
        // once, and still reads the quiet graph without an error.
        let serves_watermark = ureq::get(&format!("{}/watermark", server.base))
            .call()
            .is_ok();
        if !serves_watermark {
            assert_eq!(remote.watermark().unwrap(), None);
            assert!(WATERMARK_FALLBACK_LOGGED.load(Ordering::Relaxed));
            assert_eq!(remote.graph_facts(graph, None).unwrap().len(), 20);
            assert!(remote.snapshot(None).unwrap().seeds.len() >= 20);
            eprintln!(
                "note: this quipu server does not serve /watermark; asserted the unpinned \
                 fallback, not the pinned read under steady writes"
            );
            return;
        }

        // A quiet read: how many /query requests one pass costs.
        let queries = seeds_queries(&server.base);
        let marks = seeds_requests(&server.base, "/watermark");
        let quiet = remote.graph_facts(graph, None).unwrap();
        assert_eq!(quiet.len(), 20);
        let pass = seeds_queries(&server.base) - queries;
        assert_eq!(seeds_requests(&server.base, "/watermark") - marks, 1);

        // A writer that adds or removes a seed in every transaction.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let (base, stop) = (server.base.clone(), stop.clone());
            let extra: Vec<String> = (0..25).map(|i| seed(&format!("extra-{i}"))).collect();
            std::thread::spawn(move || {
                let w = RemoteBackend::connect(&base, graph, None, None, &[]).unwrap();
                let mut writes = 0u64;
                for round in 0.. {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let k = round % extra.len();
                    let op = if (round / extra.len()).is_multiple_of(2) {
                        "INSERT"
                    } else {
                        "DELETE"
                    };
                    update(
                        &w,
                        &format!("{op} DATA {{ GRAPH <{graph}> {{ {} }} }}", extra[k]),
                    );
                    writes += 1;
                    std::thread::sleep(Duration::from_millis(5));
                }
                writes
            })
        };
        while latest_tx(&remote) < 5 {
            std::thread::sleep(Duration::from_millis(5));
        }

        for _ in 0..5 {
            let before = latest_tx(&remote);
            let queries = seeds_queries(&server.base);
            let marks = seeds_requests(&server.base, "/watermark");
            let read = sorted(remote.graph_facts(graph, None).unwrap());
            assert_eq!(
                seeds_queries(&server.base) - queries,
                pass,
                "one pass of /query requests: no retry"
            );
            assert_eq!(seeds_requests(&server.base, "/watermark") - marks, 1);
            let after = latest_tx(&remote);
            // The read is the graph exactly as of one transaction it could
            // have pinned.
            let consistent = (before..=after)
                .rev()
                .any(|tx| sorted(remote.graph_facts_scan(graph, Some(tx)).unwrap()) == read);
            assert!(
                consistent,
                "the read matches no transaction in {before}..={after}"
            );
        }
        stop.store(true, Ordering::Relaxed);
        let writes = writer.join().unwrap();
        assert!(writes >= 5, "the writer kept writing: {writes}");

        // The whole snapshot pins both graphs with one watermark read.
        let marks = seeds_requests(&server.base, "/watermark");
        let snap = remote.snapshot(None).unwrap();
        assert!(snap.seeds.len() >= 20);
        assert_eq!(seeds_requests(&server.base, "/watermark") - marks, 1);
    }

    // The watermark GET authenticates like the reads it pins: the read
    // bearer when configured, else a signed read, so a deployment that
    // requires signed reads does not silently fall back to unpinned reads.
    #[test]
    fn the_watermark_read_is_signed_without_a_read_bearer() {
        for configured in [false, true] {
            let (base, seen) = recording_server();
            let mut signer = super::super::attest::Signer::from_seed([7; 32], "s", "i").unwrap();
            signer.audience = super::super::attest::Audience::LegacyV1;
            let backend = RemoteBackend::connect(&base, "urn:g", None, Some(signer), &[])
                .unwrap()
                .with_read_token(configured.then(|| "FAKE_READ".into()), &[])
                .unwrap();
            assert_eq!(backend.watermark().unwrap(), None);
            let requests = seen.lock().unwrap();
            let marks: Vec<_> = requests
                .iter()
                .filter(|(line, _)| line.starts_with("GET /watermark "))
                .collect();
            assert_eq!(marks.len(), 1, "{requests:?}");
            let headers = &marks[0].1;
            let get = |key: &str| {
                headers
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, v)| v.as_str())
            };
            assert_eq!(
                get("authorization"),
                configured.then_some("Bearer FAKE_READ")
            );
            assert_eq!(
                get(super::super::attest::HEADER).is_some(),
                !configured,
                "{headers:?}"
            );
            assert!(get("x-quipu-source").is_some(), "{headers:?}");
            assert!(get("x-quipu-operation").is_some(), "{headers:?}");
        }
    }

    // Only a server without the endpoint falls back to unpinned reads; a
    // refused or failing /watermark is an error, not a silent "no pin".
    #[test]
    fn only_a_missing_watermark_endpoint_falls_back() {
        fn answering(status: &'static str, body: &'static str) -> String {
            use std::io::{BufRead, BufReader, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let mut reader = BufReader::new(stream);
                    let mut first = String::new();
                    let _ = reader.read_line(&mut first);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                        line.clear();
                    }
                    // Only the watermark answers `status`; the connect-time
                    // health check is answered healthy.
                    let (status, body) = if first.starts_with("GET /watermark ") {
                        (status, body)
                    } else {
                        ("200 OK", "{}")
                    };
                    let _ = write!(
                        reader.into_inner(),
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            base
        }
        let watermark = |status, body| {
            RemoteBackend::connect(&answering(status, body), "urn:g", None, None, &[])
                .unwrap()
                .watermark()
        };
        assert_eq!(
            watermark("200 OK", r#"{"watermark_tx":9}"#).unwrap(),
            Some(9)
        );
        assert_eq!(watermark("404 Not Found", "").unwrap(), None);
        assert!(WATERMARK_FALLBACK_LOGGED.load(Ordering::Relaxed));
        let mut missing =
            RemoteBackend::connect(&answering("404 Not Found", ""), "urn:g", None, None, &[])
                .unwrap();
        assert!(missing.pin_haul_reads(None).is_err());
        let mut pinned = RemoteBackend::connect(
            &answering("200 OK", r#"{"watermark_tx":9}"#),
            "urn:g",
            None,
            None,
            &[],
        )
        .unwrap();
        pinned.pin_haul_reads(None).unwrap();
        assert_eq!(pinned.read_pin.get(), Some(9));
        for refused in ["401 Unauthorized", "403 Forbidden"] {
            let err = watermark(refused, r#"{"error":"no"}"#).unwrap_err();
            assert!(err.to_string().contains("/watermark"), "{err}");
        }
    }

    #[test]
    fn a_watermark_names_only_a_committed_transaction() {
        assert_eq!(
            parse_watermark(r#"{"store_id":"s","watermark_tx":42}"#),
            Some(42)
        );
        // An empty store's 0 names no transaction a read could pin.
        assert_eq!(
            parse_watermark(r#"{"store_id":"s","watermark_tx":0}"#),
            None
        );
        assert_eq!(parse_watermark(r#"{"watermark_tx":-1}"#), None);
        assert_eq!(parse_watermark(r#"{"watermark_tx":"7"}"#), None);
        assert_eq!(parse_watermark("not json"), None);
        assert_eq!(
            parse_watermark(&format!(r#"{{"watermark_tx":{}}}"#, u64::MAX)),
            None
        );
    }

    /// `/query` requests this server has counted from seeds.
    pub(super) fn seeds_queries(base: &str) -> u64 {
        let text = ureq::get(&format!("{base}/metrics"))
            .call()
            .unwrap()
            .into_string()
            .unwrap();
        text.lines()
            .filter(|l| {
                l.starts_with("quipu_http_client_requests_total{")
                    && l.contains("client=\"seeds\"")
                    && l.contains("endpoint=\"/query\"")
            })
            .map(|l| l.rsplit_once(' ').unwrap().1.parse::<u64>().unwrap())
            .sum()
    }

    pub(super) fn seeds_requests(base: &str, endpoint: &str) -> u64 {
        let text = ureq::get(&format!("{base}/metrics"))
            .call()
            .unwrap()
            .into_string()
            .unwrap();
        text.lines()
            .filter(|l| {
                l.starts_with("quipu_http_client_requests_total{")
                    && l.contains("client=\"seeds\"")
                    && l.contains(&format!("endpoint=\"{endpoint}\""))
            })
            .map(|l| l.rsplit_once(' ').unwrap().1.parse::<u64>().unwrap())
            .sum()
    }

    fn ctx83l() -> Ctx {
        Ctx {
            now: "2026-10-22T13:00:00Z".into(),
            actor: "tester".into(),
            prefix: "f".into(),
            claims: Default::default(),
        }
    }

    /// A seed with `comments` comments, created through the engine so its
    /// facts are exactly what sd writes.
    fn seed_with_comments(b: &mut RemoteBackend, title: &str, comments: usize) -> String {
        let (s, _) = crate::engine::create(
            b,
            &ctx83l(),
            &crate::engine::CreateReq {
                title: title.into(),
                ..crate::engine::CreateReq::default()
            },
        )
        .unwrap();
        for n in 0..comments {
            crate::engine::comment_add(b, &ctx83l(), &s.id, &format!("note {n}"), None).unwrap();
        }
        s.id
    }

    // aegis-83l: one combined read of some seeds and all their comments, in
    // both graphs, answers exactly what the bounded long read does: more
    // comments than one facts read holds, a seed with none, an absent id, and
    // another seed's comments that must not leak in.
    #[test]
    fn an_item_family_read_equals_the_bounded_read() {
        let Some(server) = quipu_server() else {
            eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
            return;
        };
        let graph = "https://seeds.local/project/f83l";
        let mut remote = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        remote.register_graph(true).unwrap();
        let many = seed_with_comments(&mut remote, "many", 23);
        let none = seed_with_comments(&mut remote, "none", 0);
        let other = seed_with_comments(&mut remote, "other", 4);
        for ids in [
            vec![many.clone()],
            vec![none.clone()],
            vec![many.clone(), none.clone()],
            vec!["f-absent".to_string()],
        ] {
            let items: BTreeSet<String> = ids.iter().map(|id| vocab::item_iri(id)).collect();
            let read = remote.item_families(&items).unwrap().expect("one read");
            let bounded = remote.snapshot_items_bounded(&items).unwrap();
            let combined = Snapshot::from_graphs(&read.main, &read.eph);
            assert_eq!(
                format!("{:?}", (&combined.seeds, &combined.comments)),
                format!("{:?}", (&bounded.seeds, &bounded.comments)),
                "{ids:?}"
            );
            let mut subjects = items.clone();
            for g in remote.both_graphs() {
                subjects.extend(
                    remote
                        .subjects_pointing_at(&g, &[term::comment_on()], &items)
                        .unwrap(),
                );
            }
            let (main, eph) = remote.subjects_facts(&subjects).unwrap();
            assert_eq!(
                (sorted(read.main), sorted(read.eph)),
                (sorted(main), sorted(eph))
            );
            assert!(!read
                .subjects
                .iter()
                .any(|s| s.starts_with(&vocab::item_iri(&other))));
        }
        let many_snapshot = remote.snapshot_items(std::slice::from_ref(&many)).unwrap();
        assert_eq!(
            many_snapshot
                .comments
                .iter()
                .filter(|c| c.seed == many)
                .count(),
            23
        );
    }

    #[test]
    fn existing_comment_write_skips_graph_discovery_and_keeps_history() {
        let Some(server) = quipu_server() else {
            eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER for this wire control");
            return;
        };
        let graph = "urn:fixture:comment-registration";
        let mut setup = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let id = seed_with_comments(&mut setup, "target", 2);
        let mut fresh = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let before = seeds_requests(&server.base, "/graphs");
        crate::engine::comment_add(&mut fresh, &ctx83l(), &id, "new note", None).unwrap();
        let listings = seeds_requests(&server.base, "/graphs") - before;
        let comments = crate::engine::comment_list(&fresh, &id, None).unwrap();
        assert_eq!(comments.len(), 3);
        assert_eq!(comments[0].text, "note 0");
        assert_eq!(comments[1].text, "note 1");
        assert_eq!(comments[2].text, "new note");
        assert_eq!(
            listings, 0,
            "an existing-target comment must not enumerate the registry"
        );
    }

    #[test]
    fn comment_registration_keeps_create_and_ephemeral_paths() {
        let Some(server) = quipu_server() else {
            eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER for this wire control");
            return;
        };
        let graph = "urn:fixture:comment-registration-routing";
        let mut backend = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let before = seeds_requests(&server.base, "/graphs");
        seed_with_comments(&mut backend, "new seed", 0);
        assert!(seeds_requests(&server.base, "/graphs") > before);
        let (ephemeral, _) = crate::engine::create(
            &mut backend,
            &ctx83l(),
            &crate::engine::CreateReq {
                title: "ephemeral target".into(),
                ephemeral: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut fresh = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let before = seeds_requests(&server.base, "/graphs");
        crate::engine::comment_add(&mut fresh, &ctx83l(), &ephemeral.id, "ephemeral note", None)
            .unwrap();
        assert!(seeds_requests(&server.base, "/graphs") > before);
        assert_eq!(
            crate::engine::comment_list(&fresh, &ephemeral.id, None).unwrap()[0].text,
            "ephemeral note"
        );
    }

    #[test]
    fn comment_registration_skip_preserves_concurrent_index_guard() {
        let Some(server) = quipu_server() else {
            eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER for this wire control");
            return;
        };
        let graph = "urn:fixture:comment-registration-conflict";
        let mut setup = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let id = seed_with_comments(&mut setup, "target", 2);
        let mut first = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let mut second = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        first.snapshot_items(std::slice::from_ref(&id)).unwrap();
        second.snapshot_items(std::slice::from_ref(&id)).unwrap();
        let mut batch = WriteBatch {
            comments: vec![crate::model::Comment {
                seed: id.clone(),
                index: 3,
                author: "fixture".into(),
                text: "first".into(),
                created_at: ctx83l().now,
                extra: Default::default(),
            }],
            source: "seeds:comment".into(),
            ..Default::default()
        };
        first.commit(&batch, &ctx83l()).unwrap();
        batch.comments[0].text = "second".into();
        assert_eq!(
            second.commit(&batch, &ctx83l()).unwrap_err().kind,
            ErrorKind::Conflict
        );
        let comments = crate::engine::comment_list(&first, &id, None).unwrap();
        assert_eq!(comments.len(), 3);
        assert_eq!(comments[2].text, "first");
    }

    // aegis-83l: an update reads its seed once. The commit reuses that read
    // (no second facts read, no registry listing), yet the update's WHERE
    // guard still refuses a write that another writer overtook in between.
    #[test]
    fn an_update_reads_once_and_its_guard_still_holds() {
        let Some(server) = quipu_server() else {
            eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
            return;
        };
        let graph = "https://seeds.local/project/u83l";
        let mut remote = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let id = seed_with_comments(&mut remote, "target", 12);
        let add = |label: &str| crate::engine::UpdateReq {
            add_labels: vec![label.into()],
            ..crate::engine::UpdateReq::default()
        };

        let bare = seed_with_comments(&mut remote, "bare", 0);
        // The reads one update costs, from a backend that has read nothing.
        let cost = |id: &str| {
            let mut fresh = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
            let (q0, g0) = (
                seeds_queries(&server.base),
                seeds_requests(&server.base, "/graphs"),
            );
            crate::engine::update(&mut fresh, &ctx83l(), &[id.to_string()], &add("one")).unwrap();
            (
                seeds_queries(&server.base) - q0,
                seeds_requests(&server.base, "/graphs") - g0,
            )
        };
        let (with_comments, listed) = cost(&id);
        let (without, _) = cost(&bare);
        // One combined read before the write, on every server. A server older
        // than quipu#411 answers /update with no report, so seeds reads the
        // seed back to decide landed or lost (two more reads), then reads
        // this operation's provenance marker (one). That marker prevents a
        // foreign writer's identical post-state from confirming our write.
        assert_eq!(
            with_comments, without,
            "comments cost reads: {with_comments} with 12, {without} with none"
        );
        assert!(with_comments <= 4, "{with_comments} reads for one update");
        assert_eq!(listed, 0, "no registry listing for an existing seed");
        let mut fresh = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let after = fresh.snapshot_items(std::slice::from_ref(&id)).unwrap();
        let seed = after.get(&id).unwrap();
        assert!(seed.labels.contains("one"));
        assert_eq!(
            after.comments.iter().filter(|c| c.seed == id).count(),
            12,
            "the update kept every comment"
        );

        // A transition comment numbers itself after the 12 it read.
        let mut req = add("two");
        req.transition_comment = Some("why".into());
        crate::engine::update(&mut fresh, &ctx83l(), std::slice::from_ref(&id), &req).unwrap();
        let after = fresh.snapshot_items(std::slice::from_ref(&id)).unwrap();
        assert_eq!(after.comments.iter().filter(|c| c.seed == id).count(), 13);

        // Read, then another writer moves the seed on, then commit: refused.
        let mut slow = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let snap = slow.snapshot_items(std::slice::from_ref(&id)).unwrap();
        let mut stale = snap.get(&id).unwrap().clone();
        crate::engine::update(
            &mut remote,
            &ctx83l(),
            std::slice::from_ref(&id),
            &add("three"),
        )
        .unwrap();
        stale.labels.insert("lost".into());
        stale.revision += 1;
        let expected = Some(snap.get(&id).unwrap().revision);
        let err = slow
            .commit(
                &WriteBatch {
                    seeds: vec![crate::backend::SeedWrite {
                        seed: stale,
                        expected_revision: expected,
                    }],
                    source: "test".into(),
                    ..WriteBatch::default()
                },
                &ctx83l(),
            )
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Conflict, "{}", err.message);
        let last = remote.snapshot_items(std::slice::from_ref(&id)).unwrap();
        assert!(!last.get(&id).unwrap().labels.contains("lost"));
    }

    // aegis-r7k: a backend remembers that its ephemeral graph holds facts, and
    // stops asking; it never remembers that the graph is empty, so another
    // writer's new ephemeral work is still seen. A remembered "holds facts"
    // on a graph since emptied reads nothing, never a phantom seed.
    #[test]
    fn ephemeral_presence_is_remembered_and_absence_is_not() {
        let Some(server) = quipu_server() else {
            eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
            return;
        };
        let graph = "https://seeds.local/project/r7k";
        let eph = vocab::ephemeral_graph(graph);
        let mut reader = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        reader.register_graph(true).unwrap();
        let writer = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let (m, e) = (vocab::item_iri("r7k-main"), vocab::item_iri("r7k-eph"));
        update(
            &writer,
            &format!("INSERT DATA {{ GRAPH <{graph}> {{ <{m}> <urn:x:p> \"main\" . }} }}"),
        );
        let both: BTreeSet<String> = [m.clone(), e.clone()].into();

        // Empty: asked, and not remembered.
        let (main, got) = reader.subjects_facts(&both).unwrap();
        assert!(main.contains_key(&m) && got.is_empty());
        assert!(!reader.ephemeral_seen.get());

        // Another writer's ephemeral fact is seen by the next read.
        let insert_eph = format!("INSERT DATA {{ GRAPH <{eph}> {{ <{e}> <urn:x:p> \"eph\" . }} }}");
        update(&writer, &insert_eph);
        let (_, got) = reader.subjects_facts(&both).unwrap();
        assert!(
            got.contains_key(&e),
            "a stale empty answer hid new ephemeral work"
        );
        assert!(reader.ephemeral_seen.get());

        // Remembered: the same read costs one /query fewer than a backend
        // that has to ask, and answers the same facts.
        let fresh = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
        let q0 = seeds_queries(&server.base);
        let remembered = reader.subjects_facts(&both).unwrap();
        let q1 = seeds_queries(&server.base);
        let asked = fresh.subjects_facts(&both).unwrap();
        let q2 = seeds_queries(&server.base);
        assert_eq!(
            (sorted(remembered.0), sorted(remembered.1)),
            (sorted(asked.0), sorted(asked.1))
        );
        assert_eq!(
            q1 - q0 + 1,
            q2 - q1,
            "remembered {} vs asked {}",
            q1 - q0,
            q2 - q1
        );

        // Emptied after it was seen: an empty read, never a phantom seed.
        update(
            &writer,
            &format!("DELETE DATA {{ GRAPH <{eph}> {{ <{e}> <urn:x:p> \"eph\" . }} }}"),
        );
        let (main, got) = reader.subjects_facts(&both).unwrap();
        assert!(main.contains_key(&m) && got.is_empty());

        // Another graph is another backend: nothing carries over.
        let other = RemoteBackend::connect(
            &server.base,
            "https://seeds.local/project/r7k-other",
            None,
            None,
            &[],
        )
        .unwrap();
        assert!(!other.ephemeral_seen.get());
        update(&writer, &insert_eph);
        let (_, got) = other.subjects_facts(&both).unwrap();
        assert!(
            got.is_empty(),
            "another project's ephemeral graph leaked in"
        );
    }
}

// The acquisition contract is exercised only by an owned synthetic fixture.
// This does not enable remote export or change its historical-pin refusal.
#[cfg(all(test, target_os = "linux"))]
mod acquisition_fixture;
