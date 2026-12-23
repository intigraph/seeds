//! Bind only complete, independently ready groups. Discovery starts at ready
//! members so neither history nor unrelated haul subjects need a board scan.
use super::{describe, ordered_entries, run, token, validate, State};
use crate::backend::Backend;
use crate::error::{ErrorKind, Result, SdError};
use crate::model::Seed;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn bind(
    b: &dyn Backend,
    candidates: &[Seed],
    eligible: impl Fn(&Seed) -> bool,
    bound: &mut BTreeMap<String, Vec<Seed>>,
) -> Result<Vec<Seed>> {
    let ids: BTreeSet<_> = candidates
        .iter()
        .flat_map(|s| s.in_haul.iter().cloned())
        .collect();
    if ids.is_empty() {
        return Ok(candidates.to_vec());
    }
    let groups = b.snapshot_seeds(&ids.iter().cloned().collect::<Vec<_>>())?;
    let mut active = BTreeSet::new();
    let mut ready = Vec::new();
    for id in ids {
        let seed = groups.get(&id)?;
        if seed.is_tombstone() {
            continue;
        }
        if seed.issue_type != "haul" || seed.ephemeral || seed.revision == 0 {
            return Err(SdError::conflict(format!("{id}: invalid haul reference")));
        }
        let state = token::<State>(seed, "haulState")?;
        if matches!(state, State::Done | State::HandedOff) && seed.status == "closed" {
            continue;
        }
        active.insert(id.clone());
        if state == State::Ready && seed.status == "open" && eligible(seed) {
            ready.push(id);
        }
    }
    let mut replacements = BTreeMap::new();
    if !ready.is_empty() {
        let by_id: BTreeMap<_, _> = candidates.iter().map(|s| (&s.id, s)).collect();
        let deps = b.snapshot_dependents(&ready)?;
        let mut members: BTreeMap<_, Vec<_>> = ready.iter().map(|id| (id, Vec::new())).collect();
        for seed in deps.seeds.values() {
            for id in &seed.in_haul {
                if let Some(group) = members.get_mut(id) {
                    group.push(seed.clone());
                }
            }
        }
        for s in candidates {
            for id in &s.in_haul {
                if members.contains_key(id) && deps.get(&s.id)? != s {
                    return Err(SdError::conflict(
                        "haul membership changed during ready read",
                    ));
                }
            }
        }
        for (id, seeds) in members {
            let entries = ordered_entries(id, seeds)?;
            if entries.len() < 2
                || entries.iter().any(|(s, _)| {
                    by_id.get(&s.id).copied() != Some(s) || s.revision == 0 || !eligible(s)
                })
            {
                continue;
            }
            let mut seed = groups.get(id)?.clone();
            let group = describe(&seed, &entries)?;
            if !run::can_start(&group)
                || group.started_at.is_some()
                || !crate::repo_label::is_well_formed(&format!("repo:{}", group.repository))
            {
                continue;
            }
            match validate(b, &group, &entries) {
                Ok(()) => (),
                Err(e) if e.kind == ErrorKind::Refused => continue,
                Err(e) => return Err(e),
            }
            let head = &entries[0].0;
            seed.priority = head.priority;
            seed.rank.clone_from(&head.rank);
            replacements.insert(head.id.clone(), seed);
            bound.insert(id.clone(), entries.into_iter().map(|(s, _)| s).collect());
        }
    }
    Ok(candidates
        .iter()
        .filter_map(|s| {
            if s.in_haul.is_disjoint(&active) {
                Some(s.clone())
            } else {
                replacements.remove(&s.id)
            }
        })
        .collect())
}
