use super::{cli::HaulCommand, ok, Outcome, Resolved};
use crate::backend::{Backend, Ctx};
use crate::error::{Result, SdError};
use crate::haul::{self, Edit, Harness};
use serde_json::json;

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
            haul::create(b, ctx, title, members, estimate_k, plan)?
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
    Ok(ok(json, json!(group), text, vec![]))
}
