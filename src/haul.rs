//! Manual bound hauls. All token quantities in the plan are in thousands.
pub(crate) mod ready;
mod run;
use run::optional;
pub use run::{finish, start, Actuals, Finish, Reason, MAX_ACTUALS};
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::backend::{Backend, Ctx, SeedWrite, WriteBatch};
use crate::engine::{self, CreateReq};
use crate::error::{ErrorKind, Result, SdError};
use crate::model::{Obj, Seed};
use crate::vocab::seeds;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    Claude,
    Codex,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub leads: Vec<String>,
    pub harness: Harness,
    pub claude_window_k: u32,
    pub codex_window_k: u32,
    pub claude_start_k: u32,
    pub codex_start_k: u32,
    pub claude_ceiling: usize,
    pub codex_ceiling: usize,
    pub fraction_pct: u32,
    pub reserve_pct: u32,
    pub estimate_k: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            leads: Vec::new(),
            harness: Harness::Codex,
            claude_window_k: 300,
            codex_window_k: 258,
            claude_start_k: 113,
            codex_start_k: 58,
            claude_ceiling: 2,
            codex_ceiling: 3,
            fraction_pct: 70,
            reserve_pct: 5,
            estimate_k: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub harness: Harness,
    pub window_k: u32,
    pub start_k: u32,
    pub fraction_pct: u32,
    pub reserve_pct: u32,
    pub ceiling: usize,
    pub default_estimate_k: u32,
}

impl Config {
    pub fn plan(&self) -> Plan {
        let (window_k, start_k, ceiling) = match self.harness {
            Harness::Claude => (
                self.claude_window_k,
                self.claude_start_k,
                self.claude_ceiling,
            ),
            Harness::Codex => (self.codex_window_k, self.codex_start_k, self.codex_ceiling),
        };
        Plan {
            harness: self.harness,
            window_k,
            start_k,
            ceiling,
            fraction_pct: self.fraction_pct,
            reserve_pct: self.reserve_pct,
            default_estimate_k: self.estimate_k,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Forming,
    Ready,
    Running,
    Done,
    HandedOff,
}

fn field<'a>(seed: &'a Seed, name: &str) -> Result<&'a Obj> {
    let pred = seeds(name);
    let mut values = seed.extra.iter().filter(|(p, _)| *p == pred);
    match (values.next(), values.next()) {
        (Some((_, obj)), None) => Ok(obj),
        _ => Err(SdError::conflict(format!(
            "{}: missing or ambiguous {name}",
            seed.id
        ))),
    }
}

fn token<T: serde::de::DeserializeOwned>(seed: &Seed, name: &str) -> Result<T> {
    if let Obj::Str(s) = field(seed, name)? {
        if let Ok(v) = serde_json::from_value(serde_json::Value::String(s.clone())) {
            return Ok(v);
        }
    }
    Err(SdError::conflict(format!("{}: invalid {name}", seed.id)))
}

impl Plan {
    fn store(&self, seed: &mut Seed) {
        seed.extra
            .insert((seeds("haulState"), Obj::Str("ready".into())));
        seed.extra.insert((
            seeds("haulHarness"),
            Obj::Str(
                match self.harness {
                    Harness::Claude => "claude",
                    Harness::Codex => "codex",
                }
                .into(),
            ),
        ));
        for (name, value) in [
            ("haulWindowK", self.window_k),
            ("haulStartK", self.start_k),
            ("haulFractionPct", self.fraction_pct),
            ("haulReservePct", self.reserve_pct),
            ("haulCeiling", self.ceiling as u32),
            ("haulDefaultK", self.default_estimate_k),
        ] {
            seed.extra.insert((seeds(name), Obj::Int(value.into())));
        }
    }

    fn read(seed: &Seed) -> Result<Self> {
        let number = |name| match field(seed, name)? {
            Obj::Int(n) if u32::try_from(*n).is_ok() => Ok(*n as u32),
            _ => Err(SdError::conflict(format!("{}: invalid {name}", seed.id))),
        };
        Ok(Self {
            harness: token(seed, "haulHarness")?,
            window_k: number("haulWindowK")?,
            start_k: number("haulStartK")?,
            fraction_pct: number("haulFractionPct")?,
            reserve_pct: number("haulReservePct")?,
            ceiling: number("haulCeiling")? as usize,
            default_estimate_k: number("haulDefaultK")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Member {
    pub id: String,
    pub position: usize,
    pub estimate_k: u32,
    pub defaulted: bool,
    pub rider: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Haul {
    pub id: String,
    pub title: String,
    pub repository: String,
    pub state: State,
    pub job: Option<String>,
    pub started_at: Option<String>,
    pub reason: Option<Reason>,
    pub actuals: Option<Actuals>,
    pub force: Option<String>,
    pub forced_by: Option<String>,
    pub plan: Plan,
    pub members: Vec<Member>,
    pub planned_tokens: u64,
    pub limit_tokens: u64,
}

// One qualifier per edge, keyed by haul so a later job preserves the old order.
#[derive(Serialize, Deserialize)]
struct Slot(String, usize, u32, bool);

fn slot(seed: &Seed, haul: &str) -> Result<Slot> {
    let predicate = seeds("haulSlot");
    let mut found = None;
    for (_, obj) in seed.extra.iter().filter(|(p, _)| *p == predicate) {
        let bad = || SdError::conflict(format!("{}: invalid haul slot", seed.id));
        let Obj::Str(raw) = obj else {
            return Err(bad());
        };
        let slot: Slot = serde_json::from_str(raw).map_err(|_| bad())?;
        if slot.0 == haul && found.replace(slot).is_some() {
            return Err(bad());
        }
    }
    found.ok_or_else(|| SdError::conflict(format!("{}: missing position in {haul}", seed.id)))
}

fn repository(seed: &Seed) -> Result<&str> {
    let mut repos = seed
        .labels
        .iter()
        .filter_map(|l| l.strip_prefix(crate::repo_label::PREFIX));
    let repo = repos
        .next()
        .filter(|r| !r.is_empty())
        .ok_or_else(|| SdError::refused(format!("{}: no repository (repo:owner/name)", seed.id)))?;
    if repos.next().is_some() {
        return Err(SdError::refused(format!(
            "{} names multiple repositories",
            seed.id
        )));
    }
    Ok(repo)
}

fn load(b: &dyn Backend, id: &str) -> Result<(Seed, Vec<Entry>)> {
    let seed = b.snapshot_seeds(&[id.into()])?.get(id)?.clone();
    if seed.issue_type != "haul" {
        return Err(SdError::refused(format!("{id} is not a haul")));
    }
    let deps = b.snapshot_dependents(&[id.into()])?;
    Ok((
        seed,
        ordered_entries(
            id,
            deps.seeds.into_values().filter(|s| s.in_haul.contains(id)),
        )?,
    ))
}

fn ordered_entries(id: &str, members: impl IntoIterator<Item = Seed>) -> Result<Vec<Entry>> {
    let mut ordered = Vec::new();
    for member in members {
        let Slot(_, position, k, defaulted) = slot(&member, id)?;
        ordered.push((position, (member, (!defaulted).then_some(k))));
    }
    ordered.sort_by_key(|(pos, _)| *pos);
    if ordered
        .iter()
        .enumerate()
        .any(|(i, (pos, _))| i + 1 != *pos)
    {
        return Err(SdError::conflict("missing or duplicate haul position"));
    }
    Ok(ordered.into_iter().map(|(_, m)| m).collect())
}

type Entry = (Seed, Option<u32>);

fn describe(seed: &Seed, entries: &[Entry]) -> Result<Haul> {
    let plan = Plan::read(seed)?;
    let members: Vec<_> = entries
        .iter()
        .enumerate()
        .map(|(i, (s, k))| Member {
            id: s.id.clone(),
            position: i + 1,
            estimate_k: k.unwrap_or(plan.default_estimate_k),
            defaulted: k.is_none(),
            rider: s.priority > entries[0].0.priority,
        })
        .collect();
    let window = u64::from(plan.window_k) * 1000;
    let planned_tokens = (u64::from(plan.start_k)
        + members.iter().map(|m| u64::from(m.estimate_k)).sum::<u64>())
        * 1000
        + window * u64::from(plan.reserve_pct) / 100;
    Ok(Haul {
        id: seed.id.clone(),
        title: seed.title.clone(),
        repository: repository(seed)?.into(),
        state: token(seed, "haulState")?,
        job: optional(seed, "haulJob")?,
        started_at: optional(seed, "haulStartedAt")?,
        reason: optional(seed, "haulReason")?
            .map(|_| token(seed, "haulReason"))
            .transpose()?,
        actuals: optional(seed, "haulActuals")?
            .map(|raw| Actuals::parse(&raw, entries).map_err(|e| SdError::conflict(e.to_string())))
            .transpose()?,
        force: optional(seed, "haulForce")?,
        forced_by: optional(seed, "haulForcedBy")?,
        members,
        planned_tokens,
        limit_tokens: window * u64::from(plan.fraction_pct) / 100,
        plan,
    })
}

pub fn show(b: &dyn Backend, id: &str) -> Result<Haul> {
    let (seed, entries) = load(b, id)?;
    describe(&seed, &entries)
}

fn validate(b: &dyn Backend, group: &Haul, entries: &[Entry]) -> Result<()> {
    validate_members(group, entries)?;
    let mut refs = BTreeSet::new();
    for (s, _) in entries {
        refs.extend(s.in_haul.iter().filter(|h| *h != &group.id).cloned());
        refs.extend(s.blocked_on.iter().cloned());
    }
    let context = b.snapshot_seeds(&refs.into_iter().collect::<Vec<_>>())?;
    validate_edges(&context, group, entries)
}

fn validate_members(group: &Haul, entries: &[Entry]) -> Result<()> {
    let plan = &group.plan;
    if entries.len() < 2 {
        return Err(SdError::refused("a haul needs at least two members"));
    }
    if entries.len() > plan.ceiling {
        return Err(SdError::refused(format!(
            "{:?} haul exceeds ceiling of {} members",
            plan.harness, plan.ceiling
        )));
    }
    let mut ids = BTreeSet::new();
    for (s, k) in entries {
        if !ids.insert(&s.id) {
            return Err(SdError::refused(format!("duplicate member {}", s.id)));
        }
        if s.status == "closed" || s.is_tombstone() {
            return Err(SdError::refused(format!("{} is closed or deleted", s.id)));
        }
        if s.issue_type == "haul" || s.ephemeral {
            return Err(SdError::refused(format!(
                "{} must be an ordinary shared seed",
                s.id
            )));
        }
        if *k == Some(0) {
            return Err(SdError::usage("member estimates must be positive"));
        }
        if repository(s)? != group.repository {
            return Err(SdError::refused(format!(
                "multiple repositories: {} is outside {}",
                s.id, group.repository
            )));
        }
    }
    Ok(())
}

fn validate_edges(context: &crate::model::Snapshot, group: &Haul, entries: &[Entry]) -> Result<()> {
    for (index, (s, _)) in entries.iter().enumerate() {
        for other in s.in_haul.iter().filter(|h| *h != &group.id) {
            let h = context.get(other)?;
            if h.status != "closed"
                && !h.is_tombstone()
                && !matches!(
                    token::<State>(h, "haulState")?,
                    State::Done | State::HandedOff
                )
            {
                return Err(SdError::refused(format!(
                    "{} already belongs to open haul {other}",
                    s.id
                )));
            }
        }
        for blocker in context.open_blockers(s) {
            match entries.iter().position(|(m, _)| m.id == blocker) {
                Some(i) if i < index => (),
                Some(_) => {
                    return Err(SdError::refused(format!(
                        "member order: {blocker} must precede {}",
                        s.id
                    )))
                }
                None => {
                    return Err(SdError::refused(format!(
                        "{} blocked by open seed outside the haul: {blocker}",
                        s.id
                    )))
                }
            }
        }
    }
    if group.planned_tokens > group.limit_tokens {
        return Err(SdError::refused(format!(
            "plan exceeds window budget by {} tokens",
            group.planned_tokens - group.limit_tokens
        )));
    }
    Ok(())
}

fn revise(mut seed: Seed, ctx: &Ctx) -> SeedWrite {
    let expected_revision = Some(seed.revision);
    seed.revision += 1;
    seed.updated_at = ctx.now.clone();
    SeedWrite {
        seed,
        expected_revision,
    }
}

fn save(
    b: &mut dyn Backend,
    ctx: &Ctx,
    seed: SeedWrite,
    entries: Vec<Entry>,
    removed: Option<Seed>,
) -> Result<Haul> {
    let group = describe(&seed.seed, &entries)?;
    validate(b, &group, &entries)?;
    let mut batch = WriteBatch {
        seeds: vec![seed],
        source: "seeds:haul".into(),
        ..Default::default()
    };
    let id = &group.id;
    let fact = |slot: Slot| {
        (
            seeds("haulSlot"),
            Obj::Str(serde_json::json!(slot).to_string()),
        )
    };
    for ((mut member, _), m) in entries.into_iter().zip(&group.members) {
        if member.add_dep(id, "in-haul") {
            member.set_dependency_origin(id, "in-haul", &ctx.now, &ctx.actor)?;
        } else {
            member.extra.remove(&fact(slot(&member, id)?));
        }
        member.extra.insert(fact(Slot(
            id.clone(),
            m.position,
            m.estimate_k,
            m.defaulted,
        )));
        batch.seeds.push(revise(member, ctx));
    }
    if let Some(mut member) = removed {
        member.remove_dep(id, "in-haul");
        member.extra.remove(&fact(slot(&member, id)?));
        batch.seeds.push(revise(member, ctx));
    }
    b.commit(&batch, ctx)?;
    Ok(group)
}

pub fn create(
    b: &mut dyn Backend,
    ctx: &Ctx,
    title: &str,
    ids: &[String],
    estimates: &[u32],
    plan: Plan,
) -> Result<Haul> {
    create_noting(b, ctx, title, ids, estimates, plan, &mut Vec::new())
}

/// [`create`], adding to `lost` every id another create took first.
pub(crate) fn create_noting(
    b: &mut dyn Backend,
    ctx: &Ctx,
    title: &str,
    ids: &[String],
    estimates: &[u32],
    plan: Plan,
    lost: &mut Vec<String>,
) -> Result<Haul> {
    if ids.len() < 2 {
        return Err(SdError::refused("a haul needs at least two members"));
    }
    if estimates.len() > ids.len() {
        return Err(SdError::usage("more estimates than members"));
    }
    if plan.window_k == 0
        || plan.fraction_pct > 100
        || plan.reserve_pct >= plan.fraction_pct
        || plan.default_estimate_k == 0
        || plan.ceiling > u32::MAX as usize
    {
        return Err(SdError::usage(
            "invalid haul plan: positive window and estimate required, reserve < fraction <= 100",
        ));
    }
    loop {
        let snap = b.snapshot_seeds(ids)?;
        let entries = ids
            .iter()
            .enumerate()
            .map(|(i, id)| Ok((snap.get(id)?.clone(), estimates.get(i).copied())))
            .collect::<Result<Vec<_>>>()?;
        let repo = repository(&entries[0].0)?;
        // Use normal ID allocation, including the archive check, without committing.
        let req = CreateReq {
            title: title.into(),
            labels: vec![format!("repo:{repo}")],
            dry_run: true,
            ..Default::default()
        };
        let mut seed = engine::create_outcome_noting(b, ctx, &req, lost)?.seed;
        seed.issue_type = "haul".into();
        plan.store(&mut seed);
        let id = seed.id.clone();
        let write = SeedWrite {
            seed,
            expected_revision: None,
        };
        match save(b, ctx, write, entries, None) {
            // A haul also guards its members' revisions, so only an id that is
            // now seen to be taken means "choose another".
            Err(e)
                if e.kind == ErrorKind::Conflict
                    && lost.len() < engine::CREATE_ID_ATTEMPTS
                    && b.occupied_child_ids(std::slice::from_ref(&id))?
                        .contains(&id) =>
            {
                lost.push(id);
            }
            saved => return saved,
        }
    }
}

pub enum Edit<'a> {
    Add(&'a str, Option<u32>),
    Remove(&'a str),
}

pub fn edit(b: &mut dyn Backend, ctx: &Ctx, id: &str, edit: Edit<'_>) -> Result<Haul> {
    let (seed, mut entries) = load(b, id)?;
    let state: State = token(&seed, "haulState")?;
    if !matches!(state, State::Forming | State::Ready) || seed.status != "open" {
        return Err(SdError::refused(format!(
            "{id}: cannot change a running or finished haul"
        )));
    }
    let removed = match edit {
        Edit::Add(member, k) => {
            entries.push((b.snapshot_seeds(&[member.into()])?.get(member)?.clone(), k));
            None
        }
        Edit::Remove(member) => {
            let index = entries
                .iter()
                .position(|(s, _)| s.id == member)
                .ok_or_else(|| SdError::refused(format!("{member} is not in {id}")))?;
            Some(entries.remove(index).0)
        }
    };
    save(b, ctx, revise(seed, ctx), entries, removed)
}
