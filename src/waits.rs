//! Typed waits: what an in-flight seed is waiting for, as a graph edge.
//!
//! A wait is a detail of `in_review`, not another status: `in_review` already
//! keeps a seed out of ready, open and in-progress counts. The edge
//! (`seeds:waitsOn`) names the governed resource, so a consumer holding an
//! event for that resource finds its waiters without scanning seeds.
//!
//! Nothing here is inferred from text and nothing polls. [`start`] binds the
//! repository, pull request, head and run from facts the forge ingress wrote;
//! [`settle`] needs the run's own completed activity AND a signed workflow
//! transition. Where either is unreadable the seed keeps waiting.
use std::collections::BTreeMap;

use oxsdatatypes::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};

use crate::backend::{Backend, Ctx, SeedQuery, SeedWrite, WriteBatch};
use crate::blockers::condition::{bindings, validate_iri};
use crate::engine;
use crate::error::{Result, SdError};
use crate::model::{Obj, Seed};
use crate::vocab;

/// The status a wait belongs to. Leaving it withdraws every wait.
const WAITING: &str = "in_review";
/// Settled waits kept for telling a duplicate event from a stale one.
const SETTLED_KEPT: usize = 16;
/// The workflow steps that report a complete CI result.
const PASSED_STEP: &str = "ci-passed";
const FAILED_STEP: &str = "ci-failed";

/// Why a seed waits. Derived from the resource's governed class, never given
/// as text by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// A CI run on an open pull request's head.
    Ci,
}

/// One active wait, bound to an exact repository, pull request, head and run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wait {
    /// Why the seed waits.
    pub reason: Reason,
    /// The resource waited on: the CI run.
    pub resource: String,
    /// The graph that describes the resource.
    pub graph: String,
    /// The repository both the run and the pull request belong to.
    pub repository: String,
    /// The pull request.
    pub pull_request: String,
    /// The commit the run tests: the pull request's head.
    pub head: String,
    /// The workflow run whose signed transition settles this wait.
    pub workflow_run: String,
    /// When the wait began.
    pub since: String,
    /// Who recorded it.
    pub actor: String,
}

/// How a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    /// CI passed; the seed stays in review for its next step.
    Passed,
    /// CI failed; the seed is open again for a fix.
    Failed,
    /// Another head or another run's failure replaced it.
    Superseded,
    /// The seed left `in_review` by some other transition.
    Withdrawn,
}

/// A wait that ended, with the evidence that ended it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settled {
    /// The resource that was waited on.
    pub resource: String,
    /// The head it tested.
    pub head: String,
    /// How it ended.
    pub outcome: Ended,
    /// The signed transition, for a passed or failed wait.
    pub event: Option<String>,
    /// The workflow state that transition entered.
    pub next_state: Option<String>,
    /// When it ended.
    pub at: String,
}

/// A seed's waits as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Waits {
    /// Encoding version; an unknown one refuses.
    pub version: u8,
    /// Active waits by resource IRI.
    pub active: BTreeMap<String, Wait>,
    /// Recently ended waits, oldest first.
    pub settled: Vec<Settled>,
}

impl Default for Waits {
    fn default() -> Self {
        Waits {
            version: 1,
            active: BTreeMap::new(),
            settled: Vec::new(),
        }
    }
}

impl Waits {
    /// End the active waits `which` selects.
    fn end(
        &mut self,
        which: impl Fn(&Wait) -> bool,
        outcome: Ended,
        evidence: Option<&Transition>,
        now: &str,
    ) {
        let (ended, kept) = std::mem::take(&mut self.active)
            .into_iter()
            .partition(|(_, w)| which(w));
        self.active = kept;
        let ended: BTreeMap<String, Wait> = ended;
        self.settled.extend(ended.into_values().map(|w| Settled {
            resource: w.resource,
            head: w.head,
            outcome,
            event: evidence.map(|e| e.iri.clone()),
            next_state: evidence.map(|e| e.to.clone()),
            at: now.into(),
        }));
        let extra = self.settled.len().saturating_sub(SETTLED_KEPT);
        self.settled.drain(..extra);
    }
}

/// The edge from a seed to each resource it waits on.
pub fn edge_predicate() -> String {
    vocab::seeds("waitsOn")
}

/// The wait detail beside the edge.
pub fn state_predicate() -> String {
    vocab::seeds("waitState")
}

/// Decode a seed's waits. Edges and detail that disagree are unreadable.
pub fn load(seed: &Seed) -> Result<Waits> {
    let bad = |why: &str| SdError::refused(format!("{}: wait state {why}", seed.id));
    let (mut state, mut edges) = (None, Vec::new());
    for (predicate, value) in &seed.extra {
        if *predicate == state_predicate() {
            let Obj::Str(text) = value else {
                return Err(bad("is not text"));
            };
            if state.replace(text).is_some() {
                return Err(bad("is duplicated"));
            }
        } else if *predicate == edge_predicate() {
            let Obj::Iri(iri) = value else {
                return Err(bad("names a resource that is not an IRI"));
            };
            edges.push(iri);
        }
    }
    let waits = match state {
        None => Waits::default(),
        Some(text) => serde_json::from_str(text).map_err(|_| bad("is unreadable"))?,
    };
    edges.sort();
    if waits.version != 1
        || !waits.active.keys().eq(edges)
        || waits.active.iter().any(|(iri, w)| *iri != w.resource)
    {
        return Err(bad("disagrees with its edges or version"));
    }
    Ok(waits)
}

/// Replace a seed's waits, leaving every other fact alone.
fn save(seed: &mut Seed, waits: &Waits) -> Result<()> {
    let text =
        serde_json::to_string(waits).map_err(|_| SdError::failed("cannot encode wait state"))?;
    seed.extra
        .retain(|(p, _)| *p != state_predicate() && *p != edge_predicate());
    seed.extra.insert((state_predicate(), Obj::Str(text)));
    for iri in waits.active.keys() {
        seed.extra.insert((edge_predicate(), Obj::Iri(iri.clone())));
    }
    Ok(())
}

/// Withdraw every active wait because the seed is leaving `in_review`.
/// Unreadable state loses its edges: they would claim a wait that is over.
pub(crate) fn withdraw(seed: &mut Seed, now: &str) {
    let Ok(mut waits) = load(seed) else {
        seed.extra.retain(|(p, _)| *p != edge_predicate());
        return;
    };
    if waits.active.is_empty() {
        return;
    }
    waits.end(|_| true, Ended::Withdrawn, None, now);
    // Encoding plain strings cannot fail; losing the edges is still correct.
    if save(seed, &waits).is_err() {
        seed.extra.retain(|(p, _)| *p != edge_predicate());
    }
}

/// A seed's waits for display. `age_seconds` is null without a clock.
pub fn display(seed: &Seed, now: Option<&str>) -> Json {
    match load(seed) {
        Ok(waits) => json!({
            "status": "exact",
            "active": waits.active.values().map(|w| wait_json(w, now)).collect::<Vec<_>>(),
            "settled": waits.settled,
        }),
        Err(_) => json!({"status": "unknown", "active": [], "settled": []}),
    }
}

fn wait_json(wait: &Wait, now: Option<&str>) -> Json {
    let age = now
        .and_then(engine::parse_instant)
        .zip(engine::parse_instant(&wait.since))
        .map(|(now, since)| (now - since).max(0));
    let mut row = json!(wait);
    row["age_seconds"] = json!(age);
    row
}

/// Seeds waiting now, oldest wait first; with `resource`, only its waiters.
pub fn list(b: &dyn Backend, resource: Option<&str>, now: &str) -> Result<Vec<Json>> {
    let snap = b.snapshot_where(&SeedQuery {
        statuses: Some([WAITING.to_string()].into()),
        ..Default::default()
    })?;
    let mut rows = Vec::new();
    for seed in snap.seeds.values().filter(|s| s.status == WAITING) {
        for wait in load(seed)?.active.values() {
            if resource.is_some_and(|r| r != wait.resource) {
                continue;
            }
            let mut row = wait_json(wait, Some(now));
            row["issue_id"] = json!(seed.id);
            row["title"] = json!(seed.title);
            row["assignee"] = json!(seed.assignee);
            row["status"] = json!(seed.status);
            rows.push((wait.since.clone(), seed.id.clone(), row));
        }
    }
    rows.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    Ok(rows.into_iter().map(|(_, _, row)| row).collect())
}

/// What `sd waits start` is given.
#[derive(Debug, Clone)]
pub struct StartReq {
    /// The CI run to wait on.
    pub resource: String,
    /// The graph the forge ingress writes.
    pub graph: String,
    /// The pull request the run belongs to.
    pub pull_request: String,
    /// The head both must be at.
    pub head: String,
    /// The workflow run that will report the result; default: the seed's own.
    pub workflow_run: Option<String>,
}

/// Record that a seed waits on a CI run, moving `open` or `in_progress` to
/// `in_review` in the same write. The run, pull request, repository and head
/// must agree in the graph and the run must still be pending. Waits on an
/// older head of the same pull request are superseded.
pub fn start(b: &mut dyn Backend, ctx: &Ctx, id: &str, req: &StartReq) -> Result<Option<u64>> {
    for iri in [&req.resource, &req.graph, &req.pull_request] {
        validate_iri(iri)?;
    }
    if req.head.len() != 40
        || !req
            .head
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(SdError::usage("--head must be a full 40-hex commit id"));
    }
    let snap = b.snapshot_seeds(&[id.into()])?;
    let before = snap.get(id)?;
    if !matches!(before.status.as_str(), "open" | "in_progress" | WAITING) {
        return Err(SdError::refused(format!(
            "{id}: a {} seed cannot start waiting on CI",
            before.status
        )));
    }
    if engine::is_ask(before) || !before.is_board_work() {
        return Err(SdError::refused(format!(
            "{id}: only board work waits on CI; a question must stay visible"
        )));
    }
    let workflow_run = req
        .workflow_run
        .as_deref()
        .map(|r| vocab::run_iri(r.trim()))
        .or_else(|| before.workflow_run.clone())
        .ok_or_else(|| {
            SdError::usage(format!(
                "{id}: no workflow run would report this result; give --workflow-run"
            ))
        })?;
    validate_iri(&workflow_run)?;
    let mut waits = load(before)?;
    if let Some(wait) = waits.active.get(&req.resource) {
        if wait.pull_request == req.pull_request
            && wait.head == req.head
            && wait.graph == req.graph
            && wait.workflow_run == workflow_run
        {
            return Ok(None);
        }
        return Err(SdError::conflict(format!(
            "{id}: already waits on {} with another binding",
            req.resource
        )));
    }
    let repository = bound_repository(b, req)?;
    if run_result(b, &req.resource, &req.graph, &req.head)?.is_some() {
        return Err(SdError::refused(format!(
            "{} already completed; there is nothing to wait for",
            req.resource
        )));
    }
    waits.end(
        |w| w.pull_request == req.pull_request && w.head != req.head,
        Ended::Superseded,
        None,
        &ctx.now,
    );
    waits.active.insert(
        req.resource.clone(),
        Wait {
            reason: Reason::Ci,
            resource: req.resource.clone(),
            graph: req.graph.clone(),
            repository,
            pull_request: req.pull_request.clone(),
            head: req.head.clone(),
            workflow_run,
            since: ctx.now.clone(),
            actor: ctx.actor.clone(),
        },
    );
    let mut after = before.clone();
    if after.status != WAITING {
        engine::set_status(&mut after, WAITING, &ctx.now, None);
        engine::clear_deferral(&mut after);
    }
    commit(b, ctx, before, after, &waits).map(Some)
}

/// Checks an Ed25519 signature: (public key hex, signature hex, message). The
/// core has no crypto, so the native adapter supplies it.
pub type Verify<'a> = &'a dyn Fn(&str, &str, &[u8]) -> bool;

/// What `sd waits settle` is given.
#[derive(Debug, Clone)]
pub struct SettleReq {
    /// The CI run that completed.
    pub resource: String,
    /// The signed workflow transition reporting it.
    pub event: String,
    /// The graph holding that transition.
    pub event_graph: String,
    /// The graph registering signer keys.
    pub identity_graph: String,
}

/// What a settle did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettleReport {
    /// The seed.
    pub issue_id: String,
    /// `passed`, `failed`, `duplicate` or `stale`; the last two wrote nothing.
    pub outcome: &'static str,
    /// The seed's status afterwards.
    pub status: String,
    /// The workflow state entered, when this call settled the wait.
    pub next_state: Option<String>,
    /// Waits the seed still has.
    pub remaining: usize,
    /// The transaction, when something was written.
    pub tx: Option<u64>,
}

/// Settle one seed's wait from matching evidence: the run's completed activity
/// at the bound head, and a transition of the bound workflow run that is
/// signed by a registered key and reports the same result no earlier than the
/// run completed. Passed keeps the seed `in_review`; failed reopens it. A
/// repeated event is a `duplicate`, and one for a wait that is not active, or
/// that predates this result, is `stale`; neither writes.
pub fn settle(
    b: &mut dyn Backend,
    ctx: &Ctx,
    id: &str,
    req: &SettleReq,
    verify: Verify,
) -> Result<SettleReport> {
    for iri in [
        &req.resource,
        &req.event,
        &req.event_graph,
        &req.identity_graph,
    ] {
        validate_iri(iri)?;
    }
    let snap = b.snapshot_seeds(&[id.into()])?;
    let before = snap.get(id)?;
    let mut waits = load(before)?;
    let report = |outcome, status: &str, waits: &Waits| SettleReport {
        issue_id: id.into(),
        outcome,
        status: status.into(),
        next_state: None,
        remaining: waits.active.len(),
        tx: None,
    };
    if waits
        .settled
        .iter()
        .any(|s| s.resource == req.resource && s.event.as_ref() == Some(&req.event))
    {
        return Ok(report("duplicate", &before.status, &waits));
    }
    let Some(wait) = waits.active.get(&req.resource).cloned() else {
        return Ok(report("stale", &before.status, &waits));
    };
    let (conclusion, completed) = run_result(b, &wait.resource, &wait.graph, &wait.head)?
        .ok_or_else(|| {
            SdError::refused(format!(
                "{} has no completed result; {id} still waits",
                wait.resource
            ))
        })?;
    let (outcome, step) = match conclusion.as_str() {
        "success" => (Ended::Passed, PASSED_STEP),
        "failure" | "timed_out" | "startup_failure" | "action_required" => {
            (Ended::Failed, FAILED_STEP)
        }
        // Cancelled, skipped and the like say nothing about the change.
        other => {
            return Err(SdError::refused(format!(
                "{} concluded {other:?}, which is neither a pass nor a failure; {id} still waits",
                wait.resource
            )))
        }
    };
    let event = signed_transition(b, req, verify)?;
    if event.run != wait.workflow_run || event.step != step {
        return Err(SdError::refused(format!(
            "{} reports step {:?} of {}, not {step:?} of {}; {id} still waits",
            event.iri, event.step, event.run, wait.workflow_run
        )));
    }
    if event.at < completed {
        return Ok(report("stale", &before.status, &waits));
    }
    waits.end(
        |w| w.resource == req.resource,
        outcome,
        Some(&event),
        &ctx.now,
    );
    let mut after = before.clone();
    if outcome == Ended::Failed {
        // One failure needs a fix, and a fix is a new head.
        waits.end(|_| true, Ended::Superseded, None, &ctx.now);
        engine::set_status(&mut after, "open", &ctx.now, None);
    }
    let mut done = report(
        if outcome == Ended::Failed {
            "failed"
        } else {
            "passed"
        },
        &after.status,
        &waits,
    );
    done.next_state = Some(event.to);
    done.tx = Some(commit(b, ctx, before, after, &waits)?);
    Ok(done)
}

fn commit(
    b: &mut dyn Backend,
    ctx: &Ctx,
    before: &Seed,
    mut after: Seed,
    waits: &Waits,
) -> Result<u64> {
    save(&mut after, waits)?;
    after.updated_at = ctx.now.clone();
    after.revision = before.revision + 1;
    b.commit(
        &WriteBatch {
            seeds: vec![SeedWrite {
                seed: after,
                expected_revision: Some(before.revision),
            }],
            source: "seeds:waits".into(),
            ..WriteBatch::default()
        },
        ctx,
    )
}

// ---- governed evidence -----------------------------------------------------

/// camayoc's forge vocabulary: the ingress's CI run and pull request classes.
/// Another forge's classes join these lists; nothing else here names a forge.
const RUN_CLASSES: [&str; 1] = ["GitHubWorkflowRun"];
const PULL_REQUEST_CLASSES: [&str; 1] = ["GitHubPullRequest"];

fn aegis(name: &str) -> String {
    format!("<{}{name}>", vocab::AEGIS)
}

/// `body` once per namespace the workflow terms are read in: their published
/// owner, and the older one that most registered keys still use. Each branch is
/// complete, so a record never mixes the two.
fn workflow_terms(body: impl Fn(&dyn Fn(&str) -> String) -> String) -> String {
    ["https://w3id.org/intigraph/camayoc/core/ns#", vocab::AEGIS]
        .map(|ns| format!("{{ {} }}", body(&|name| format!("<{ns}{name}>"))))
        .join(" UNION ")
}

fn classes(names: &[&str]) -> String {
    names.iter().map(|n| aegis(n)).collect::<Vec<_>>().join(" ")
}

fn select(b: &dyn Backend, query: &str, graph: &str) -> Result<Vec<Json>> {
    let response = b.blocker_query(query, Some(graph), None)?;
    bindings(&response).map(<[Json]>::to_vec)
}

fn text(row: &Json, name: &str) -> Option<String> {
    row[name]["value"].as_str().map(str::to_string)
}

fn required(row: &Json, name: &str) -> Result<String> {
    text(row, name).ok_or_else(|| SdError::refused(format!("evidence has no readable {name}")))
}

fn instant(value: &str) -> Result<DateTime> {
    value
        .parse()
        .map_err(|_| SdError::refused(format!("evidence time {value:?} is not an instant")))
}

/// The repository the run and pull request share, when the run tests `head`
/// and `head` is the pull request's latest observed head and it is still open.
fn bound_repository(b: &dyn Backend, req: &StartReq) -> Result<String> {
    let (repo, sha, about) = (
        aegis("inGitHubRepository"),
        aegis("commitSha"),
        aegis("aboutGitHubEntity"),
    );
    let rows = select(
        b,
        &format!(
            "SELECT DISTINCT ?repo WHERE {{ \
             VALUES ?runType {{ {} }} VALUES ?prType {{ {} }} \
             <{run}> a ?runType ; {sha} \"{head}\" ; {repo} ?repo . \
             <{pr}> a ?prType ; {repo} ?repo }} LIMIT 2",
            classes(&RUN_CLASSES),
            classes(&PULL_REQUEST_CLASSES),
            run = req.resource,
            pr = req.pull_request,
            head = req.head,
        ),
        &req.graph,
    )?;
    let [row] = rows.as_slice() else {
        return Err(SdError::refused(format!(
            "{} is not a known CI run at {} in the repository of {}",
            req.resource, req.head, req.pull_request
        )));
    };
    let repository = required(row, "repo")?;
    let rows = select(
        b,
        &format!(
            "SELECT ?at ?head ?state WHERE {{ ?a {about} <{}> ; {sha} ?head ; {} ?at . \
             OPTIONAL {{ ?a {} ?state }} }}",
            req.pull_request,
            aegis("occurredAt"),
            aegis("githubState"),
        ),
        &req.graph,
    )?;
    let mut latest: Option<DateTime> = None;
    let mut current = Vec::new();
    for row in &rows {
        let at = instant(&required(row, "at")?)?;
        if latest.is_none_or(|l| at > l) {
            latest = Some(at);
            current.clear();
        }
        if latest == Some(at) {
            current.push((required(row, "head")?, text(row, "state")));
        }
    }
    if current.is_empty() || current.iter().any(|(head, _)| *head != req.head) {
        return Err(SdError::refused(format!(
            "{} is not the latest observed head of {}",
            req.head, req.pull_request
        )));
    }
    if current
        .iter()
        .any(|(_, state)| state.as_deref() == Some("closed"))
    {
        return Err(SdError::refused(format!(
            "{} is closed; nothing waits on its CI",
            req.pull_request
        )));
    }
    Ok(repository)
}

/// The conclusion and completion time of the run's latest attempt, or `None`
/// while it is pending. Conflicting or foreign-head evidence is refused.
fn run_result(
    b: &dyn Backend,
    run: &str,
    graph: &str,
    head: &str,
) -> Result<Option<(String, DateTime)>> {
    let rows = select(
        b,
        &format!(
            "SELECT ?head ?at ?status ?attempt ?conclusion WHERE {{ \
             ?a {} <{run}> ; {} ?head ; {} ?at ; {} ?status . \
             OPTIONAL {{ ?a {} ?attempt }} OPTIONAL {{ ?a {} ?conclusion }} }}",
            aegis("aboutGitHubEntity"),
            aegis("commitSha"),
            aegis("occurredAt"),
            aegis("githubStatus"),
            aegis("githubRunAttempt"),
            aegis("githubConclusion"),
        ),
        graph,
    )?;
    let mut latest = 0;
    let mut results: Vec<(String, DateTime)> = Vec::new();
    for row in &rows {
        if required(row, "head")? != head {
            return Err(SdError::refused(format!(
                "{run} has activity at another head"
            )));
        }
        let attempt: u64 = match text(row, "attempt") {
            None => 1,
            Some(n) => n
                .parse()
                .map_err(|_| SdError::refused(format!("{run} has an unreadable attempt")))?,
        };
        if attempt > latest {
            latest = attempt;
            results.clear();
        }
        if attempt == latest && required(row, "status")? == "completed" {
            results.push((
                required(row, "conclusion")?,
                instant(&required(row, "at")?)?,
            ));
        }
    }
    let Some((conclusion, mut at)) = results.first().cloned() else {
        return Ok(None);
    };
    for (other, when) in &results {
        if *other != conclusion {
            return Err(SdError::refused(format!(
                "{run} has conflicting conclusions for attempt {latest}"
            )));
        }
        if *when < at {
            at = *when;
        }
    }
    Ok(Some((conclusion, at)))
}

struct Transition {
    iri: String,
    run: String,
    step: String,
    to: String,
    at: DateTime,
}

/// Read one exported workflow transition and verify its signature over the
/// canonical `shuttle-transition-v1` message with the performer's single
/// registered key.
fn signed_transition(b: &dyn Backend, req: &SettleReq, verify: Verify) -> Result<Transition> {
    let iri = &req.event;
    let event = workflow_terms(|term| {
        format!(
            "<{iri}> {} ?run ; {} ?step ; {} ?from ; {} ?to ; {} ?agent ; {} ?signature ; \
             <http://www.w3.org/ns/prov#endedAtTime> ?at",
            term("inRun"),
            term("atStep"),
            term("fromState"),
            term("toState"),
            term("performedBy"),
            term("signature"),
        )
    });
    let rows = select(
        b,
        &format!("SELECT ?run ?step ?from ?to ?at ?agent ?signature WHERE {{ {event} }} LIMIT 2"),
        &req.event_graph,
    )?;
    let [row] = rows.as_slice() else {
        return Err(SdError::refused(format!(
            "{iri} is not one complete signed transition"
        )));
    };
    let step_iri = required(row, "step")?;
    let performer = required(row, "agent")?;
    let (Some((_, step)), Some((_, agent))) =
        (step_iri.rsplit_once('/'), performer.rsplit_once(":agent:"))
    else {
        return Err(SdError::refused(format!(
            "{iri} names no readable step or performer"
        )));
    };
    let (run, from, to, at) = (
        required(row, "run")?,
        required(row, "from")?,
        required(row, "to")?,
        required(row, "at")?,
    );
    let fields = [run.as_str(), step, &from, &to, &at, agent];
    if fields.iter().any(|f| f.contains('|')) {
        return Err(SdError::refused(format!("{iri} is ambiguous to verify")));
    }
    let message = format!("shuttle-transition-v1|{}", fields.join("|"));
    let name = crate::validate::escape_literal(agent);
    let registration = workflow_terms(|term| {
        format!(
            "?r {} \"{name}\" ; {} ?key",
            term("verifier"),
            term("publicKey")
        )
    });
    let keys = select(
        b,
        &format!("SELECT DISTINCT ?key WHERE {{ {registration} }} LIMIT 2"),
        &req.identity_graph,
    )?;
    let [key] = keys.as_slice() else {
        return Err(SdError::refused(format!(
            "{iri}: {agent:?} has no single registered key; the signature is unverified"
        )));
    };
    if !verify(
        &required(key, "key")?,
        &required(row, "signature")?,
        message.as_bytes(),
    ) {
        return Err(SdError::refused(format!(
            "{iri}: the signature does not verify"
        )));
    }
    Ok(Transition {
        iri: iri.clone(),
        step: step.into(),
        at: instant(&at)?,
        run,
        to,
    })
}
