use super::{describe, field, load, revise, validate, Entry, Haul, State};
use crate::backend::{Backend, Ctx, WriteBatch};
use crate::error::{Result, SdError};
use crate::model::{Obj, Seed};
use crate::vocab::{seeds, XSD_DATE_TIME};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_ACTUALS: usize = 65536;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "native", derive(clap::ValueEnum))]
pub enum Reason {
    Context,
    Oversize,
    Blocked,
    Failing,
    Yield,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Outcome {
    Done,
    Blocked,
    Failed,
    NotStarted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Measurement {
    id: String,
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_before: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_after: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Actuals {
    members: Vec<Measurement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wall_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pr_urls: Vec<String>,
}

impl Actuals {
    pub(super) fn parse(raw: &str, entries: &[Entry]) -> Result<Self> {
        if raw.len() > MAX_ACTUALS {
            return Err(SdError::usage("actuals exceed 64 KiB"));
        }
        let mut report: Self = serde_json::from_str(raw)
            .map_err(|e| SdError::usage(format!("invalid actuals: {e}")))?;
        let mut ids: BTreeSet<_> = entries.iter().map(|(s, _)| s.id.as_str()).collect();
        if report.members.len() != entries.len()
            || report.members.iter().any(|m| !ids.remove(m.id.as_str()))
        {
            return Err(SdError::usage(
                "actuals require each haul member exactly once",
            ));
        }
        if report.pr_urls.len() > 32
            || report.pr_urls.iter().any(|url| {
                url.len() > 2048
                    || !oxiri::Iri::parse(url.as_str()).is_ok_and(|iri| {
                        matches!(iri.scheme(), "http" | "https")
                            && iri.authority().is_some_and(|host| {
                                !host.is_empty() && !host.contains('@') && !host.starts_with(':')
                            })
                            && iri.path().len() > 1
                    })
            })
        {
            return Err(SdError::usage(
                "expected up to 32 HTTP(S) pull request URLs of at most 2048 bytes",
            ));
        }
        report
            .members
            .sort_by_key(|m| entries.iter().position(|(s, _)| s.id == m.id));
        Ok(report)
    }
}

pub(super) fn optional(seed: &Seed, name: &str) -> Result<Option<String>> {
    if !seed.extra.iter().any(|(p, _)| *p == seeds(name)) {
        return Ok(None);
    }
    match field(seed, name)? {
        Obj::Str(s) if name != "haulStartedAt" => Ok(Some(s.clone())),
        Obj::Typed { lexical, datatype }
            if name == "haulStartedAt" && datatype == XSD_DATE_TIME =>
        {
            Ok(Some(lexical.clone()))
        }
        _ => Err(SdError::conflict(format!("{}: invalid {name}", seed.id))),
    }
}

fn record(
    b: &mut dyn Backend,
    ctx: &Ctx,
    mut seed: Seed,
    entries: &[Entry],
    state: State,
) -> Result<Haul> {
    let pred = seeds("haulState");
    seed.extra.retain(|(p, _)| p != &pred);
    seed.extra.insert((
        pred,
        Obj::Str(serde_json::json!(state).as_str().unwrap().into()),
    ));
    let group = describe(&seed, entries)?;
    b.commit(
        &WriteBatch {
            seeds: vec![revise(seed, ctx)],
            read_revisions: if state == State::Running {
                entries
                    .iter()
                    .map(|(s, _)| (s.id.clone(), s.revision))
                    .collect()
            } else {
                Vec::new()
            },
            source: "seeds:haul".into(),
            ..Default::default()
        },
        ctx,
    )?;
    Ok(group)
}

fn valid_text(text: &str, limit: usize) -> bool {
    !text.trim().is_empty() && text.len() <= limit && !text.chars().any(char::is_control)
}

pub(super) fn can_start(group: &Haul) -> bool {
    group.state == State::Ready && group.job.is_none()
}

pub fn start(b: &mut dyn Backend, ctx: &Ctx, id: &str, job: &str) -> Result<Haul> {
    if !valid_text(job, 256) {
        return Err(SdError::usage("expected a job name of 1 to 256 bytes"));
    }
    let (mut seed, entries) = load(b, id)?;
    let group = describe(&seed, &entries)?;
    if seed.status != "open" {
        return Err(SdError::refused("haul is not open"));
    }
    if group.state == State::Running && group.job.as_deref() == Some(job) {
        return Ok(group);
    }
    if !can_start(&group) {
        return Err(SdError::refused("haul is not ready"));
    }
    validate(b, &group, &entries)?;
    seed.extra.insert((seeds("haulJob"), Obj::Str(job.into())));
    seed.extra.insert((
        seeds("haulStartedAt"),
        Obj::Typed {
            lexical: ctx.now.clone(),
            datatype: XSD_DATE_TIME.into(),
        },
    ));
    record(b, ctx, seed, &entries, State::Running)
}

#[derive(Clone, Copy)]
pub struct Finish<'a> {
    pub job: Option<&'a str>,
    pub state: State,
    pub reason: Option<Reason>,
    pub force: Option<&'a str>,
    pub actuals: Option<&'a str>,
}

pub fn finish(
    b: &mut dyn Backend,
    ctx: &Ctx,
    id: &str,
    req: Finish<'_>,
    leads: &[String],
) -> Result<Haul> {
    match (req.state, req.reason) {
        (State::Done, None) | (State::HandedOff, Some(_)) => (),
        _ => {
            return Err(SdError::usage(
                "done takes no reason, handed-off requires a reason",
            ))
        }
    }
    let (mut seed, entries) = load(b, id)?;
    let group = describe(&seed, &entries)?;
    let job = group
        .job
        .as_deref()
        .ok_or_else(|| SdError::refused("haul has not started"))?;
    if let Some(why) = req.force {
        if req.reason != Some(Reason::Failing)
            || !valid_text(why, 1024)
            || !leads.contains(&ctx.actor)
        {
            return Err(SdError::refused("--force requires a configured lead, failing handoff and explanation (1 to 1024 bytes)"));
        }
    }
    if req.job.is_some_and(|name| name != job) || (req.job.is_none() && req.force.is_none()) {
        return Err(SdError::refused(
            "only the starting job can finish this haul",
        ));
    }
    let actuals = req
        .actuals
        .map(|raw| Actuals::parse(raw, &entries))
        .transpose()?;
    let actor = req.force.map(|_| ctx.actor.as_str());
    if group.state == req.state
        && seed.status == "closed"
        && group.reason == req.reason
        && group.actuals == actuals
        && group.force.as_deref() == req.force
        && group.forced_by.as_deref() == actor
    {
        return Ok(group);
    }
    if group.state != State::Running || seed.status != "open" {
        return Err(SdError::refused(
            "haul is not running or already finished differently",
        ));
    }
    let reason = req
        .reason
        .map(|r| serde_json::json!(r).as_str().unwrap().to_owned());
    crate::engine::set_status(
        &mut seed,
        "closed",
        &ctx.now,
        Some(reason.as_deref().unwrap_or("done")),
    );
    for (name, value) in [
        ("haulReason", reason),
        (
            "haulActuals",
            actuals.map(|a| serde_json::json!(a).to_string()),
        ),
        ("haulForce", req.force.map(str::to_owned)),
        ("haulForcedBy", actor.map(str::to_owned)),
    ] {
        if let Some(value) = value {
            seed.extra.insert((seeds(name), Obj::Str(value)));
        }
    }
    record(b, ctx, seed, &entries, req.state)
}
