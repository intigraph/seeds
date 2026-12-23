//! Bind only complete, independently ready groups. Discovery starts at ready
//! members so neither history nor unrelated haul subjects need a board scan.
use super::{describe, ordered_entries, run, token, validate_edges, validate_members, State};
use crate::backend::Backend;
use crate::error::{ErrorKind, Result, SdError};
use crate::model::Seed;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn bind(
    b: &dyn Backend,
    candidates: Vec<Seed>,
    eligible: impl Fn(&Seed) -> bool,
    bound: &mut BTreeMap<String, Vec<Seed>>,
) -> Result<Vec<Seed>> {
    let ids: BTreeSet<_> = candidates
        .iter()
        .flat_map(|s| s.in_haul.iter().cloned())
        .collect();
    if ids.is_empty() {
        return Ok(candidates);
    }
    let mut groups = b.snapshot_seeds(&ids.iter().cloned().collect::<Vec<_>>())?;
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
        // Ordinary close leaves the last haul state in place.
        if seed.status == "closed" {
            continue;
        }
        let state = token::<State>(seed, "haulState")?;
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
        // Readiness cannot vouch for members it excludes, and a short list can
        // still be a valid prefix: compare with the stored edges themselves.
        let hydrated: BTreeSet<_> = members
            .iter()
            .flat_map(|(id, group)| {
                group
                    .iter()
                    .map(|s| (crate::vocab::item_iri(&s.id), (*id).clone()))
            })
            .collect();
        if hydrated != b.haul_member_edges(&ready)? {
            return Err(SdError::conflict(
                "haul membership is incomplete or changed during ready read",
            ));
        }
        for s in &candidates {
            for id in &s.in_haul {
                if members.contains_key(id) && deps.get(&s.id)? != s {
                    return Err(SdError::conflict(
                        "haul membership changed during ready read",
                    ));
                }
            }
        }
        // All eligible members are candidates, so their other haul links
        // are already in groups. Resolve blocker targets once for the batch.
        let blockers: BTreeSet<_> = candidates
            .iter()
            .filter(|s| !s.in_haul.is_disjoint(&active))
            .chain(ready.iter().filter_map(|id| groups.seeds.get(id)))
            .flat_map(|s| s.blocked_on.iter().cloned())
            .collect();
        if !blockers.is_empty() {
            let targets = b.snapshot_seeds(&blockers.iter().cloned().collect::<Vec<_>>())?;
            for id in blockers {
                groups.seeds.insert(id.clone(), targets.get(&id)?.clone());
            }
        }
        for (id, seeds) in members {
            let entries = ordered_entries(id, seeds)?;
            if entries.len() < 2
                || entries.iter().any(|(s, _)| {
                    by_id.get(&s.id).copied() != Some(s)
                        || s.revision == 0
                        || !eligible(s)
                        || s.in_haul.intersection(&active).count() != 1
                })
            {
                continue;
            }
            let mut seed = groups.get(id)?.clone();
            let group = match describe(&seed, &entries) {
                Ok(group) => group,
                Err(e) if e.kind == ErrorKind::Refused => continue,
                Err(e) => return Err(e),
            };
            if !groups.open_blockers(&seed).is_empty()
                || !run::can_start(&group)
                || group.started_at.is_some()
                || !crate::repo_label::is_well_formed(&format!("repo:{}", group.repository))
            {
                continue;
            }
            match validate_members(&group, &entries)
                .and_then(|()| validate_edges(&groups, &group, &entries))
            {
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
        .into_iter()
        .filter_map(|s| {
            if s.in_haul.is_disjoint(&active) {
                Some(s)
            } else {
                replacements.remove(&s.id)
            }
        })
        .collect())
}
