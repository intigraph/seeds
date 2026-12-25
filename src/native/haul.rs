use super::{cli::HaulCommand, ok, Outcome, Resolved};
use crate::backend::{Backend, Ctx};
use crate::error::{Result, SdError};
use crate::haul::{self, Edit, Harness};
use serde_json::json;
use std::io::Read;

fn read_actuals(path: &std::path::Path) -> Result<String> {
    let mut raw = String::new();
    std::fs::File::open(path)
        .and_then(|f| {
            f.take(haul::MAX_ACTUALS as u64 + 1)
                .read_to_string(&mut raw)
        })
        .map_err(|e| SdError::usage(format!("cannot read {}: {e}", path.display())))?;
    Ok(raw)
}

pub(super) fn run(
    command: &HaulCommand,
    cfg: &Resolved,
    ctx: &Ctx,
    b: &mut dyn Backend,
    json: bool,
    at: Option<u64>,
) -> Result<Outcome> {
    if at.is_some() {
        return Err(SdError::usage("sd haul reads current membership only"));
    }
    let mut lost = Vec::new();
    let group = match command {
        HaulCommand::Create {
            title,
            members,
            for_harness,
            window_k,
            estimate_k,
        } => {
            let mut config = cfg.haul.clone();
            if let Some(name) = for_harness {
                config.harness = match name.as_str() {
                    "claude" => Harness::Claude,
                    "codex" => Harness::Codex,
                    _ => return Err(SdError::usage("expected claude or codex")),
                };
            }
            let mut plan = config.plan();
            if let Some(k) = window_k {
                plan.window_k = *k;
            }
            haul::create_noting(b, ctx, title, members, estimate_k, plan, &mut lost)?
        }
        HaulCommand::Start { id, job } => haul::start(b, ctx, id, job)?,
        HaulCommand::Finish {
            id,
            job,
            state,
            reason,
            force,
            actuals_file,
        } => {
            if job.is_none() && force.is_none() {
                return Err(SdError::usage("haul finish requires --job or --force"));
            }
            let raw = actuals_file.as_deref().map(read_actuals).transpose()?;
            let state = match state.as_str() {
                "done" => haul::State::Done,
                "handed-off" => haul::State::HandedOff,
                _ => return Err(SdError::usage("expected done or handed-off")),
            };
            haul::finish(
                b,
                ctx,
                id,
                haul::Finish {
                    job: job.as_deref(),
                    state,
                    reason: *reason,
                    force: force.as_deref(),
                    actuals: raw.as_deref(),
                },
                &cfg.haul.leads,
            )?
        }
        HaulCommand::Show { id } => haul::show(b, id)?,
        HaulCommand::Add {
            id,
            member,
            estimate_k,
        } => haul::edit(b, ctx, id, Edit::Add(member, *estimate_k))?,
        HaulCommand::Remove { id, member } => haul::edit(b, ctx, id, Edit::Remove(member))?,
    };
    let p = &group.plan;
    let mut text = format!(
        "{}  {}  {}  {}\n{:?}  {}k window, {}% plan, {}% reserve, {}k start  {}/{} tokens",
        group.id,
        group.title,
        group.repository,
        json!(group.state).as_str().unwrap_or_default(),
        p.harness,
        p.window_k,
        p.fraction_pct,
        p.reserve_pct,
        p.start_k,
        group.planned_tokens,
        group.limit_tokens
    );
    if let Some(job) = &group.job {
        text.push_str(&format!(
            "
Job {job} started {}",
            group.started_at.as_deref().unwrap_or_default()
        ));
    }
    if let Some(reason) = group.reason {
        text.push_str(&format!(
            "
Reason {}",
            json!(reason).as_str().unwrap_or_default()
        ));
    }
    if let (Some(actor), Some(why)) = (&group.forced_by, &group.force) {
        text.push_str(&format!(
            "
Forced by {actor}: {why}"
        ));
    }
    if let Some(report) = &group.actuals {
        text.push_str(&format!(
            "
Actuals {}",
            json!(report)
        ));
    }
    for m in &group.members {
        text.push_str(&format!(
            "\n{}. {}  {}k{}{}",
            m.position,
            m.id,
            m.estimate_k,
            if m.defaulted { " (default)" } else { "" },
            if m.rider { " [rider]" } else { "" }
        ));
    }
    let notes = super::lost_ids_note(&lost, &group.id);
    Ok(ok(json, json!(group), text, notes.into_iter().collect()))
}
