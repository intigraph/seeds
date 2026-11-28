//! Local qualification kernel only. No writer or consumer is enrolled.
//! Inputs must be effective logical items decoded at one admitted source cut.
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Bucket {
    Total,
    Tombstone,
    Ops,
    Status(String),
    Priority(u8),
    StatusPriority(String, u8),
}

#[derive(Clone, Debug)]
struct Item<'a> {
    id: &'a str,
    status: &'a str,
    priority: u8,
    kind: &'a str,
    icebox: bool,
}

fn contribution(item: Option<&Item<'_>>) -> BTreeSet<Bucket> {
    let Some(item) = item else {
        return BTreeSet::new();
    };
    if item.status == "tombstone" {
        return [Bucket::Tombstone].into();
    }
    if item.kind == "ops" {
        return [Bucket::Ops].into();
    }
    if item.kind == "ask" || item.icebox {
        return BTreeSet::new();
    }
    [
        Bucket::Total,
        Bucket::Status(item.status.into()),
        Bucket::Priority(item.priority),
        Bucket::StatusPriority(item.status.into(), item.priority),
    ]
    .into()
}

/// One effective before/after transition per ID; shadow resolution is upstream.
/// Coalesce the whole transaction before checking declarations or emitting events.
fn plan(
    changes: &[(Option<Item<'_>>, Option<Item<'_>>)],
    declared: &BTreeSet<Bucket>,
) -> Result<BTreeMap<Bucket, i64>, &'static str> {
    let mut ids = BTreeSet::new();
    let mut deltas = BTreeMap::<Bucket, i64>::new();
    for (before, after) in changes {
        let id = before
            .as_ref()
            .or(after.as_ref())
            .ok_or("empty transition")?
            .id;
        if after.as_ref().is_some_and(|item| item.id != id) || !ids.insert(id) {
            return Err("transition identity conflict");
        }
        for (items, sign) in [
            (contribution(before.as_ref()), -1i64),
            (contribution(after.as_ref()), 1),
        ] {
            for bucket in items {
                let entry = deltas.entry(bucket).or_default();
                *entry = entry.checked_add(sign).ok_or("delta overflow")?;
            }
        }
    }
    deltas.retain(|_, value| *value != 0);
    if deltas.keys().any(|bucket| !declared.contains(bucket)) {
        return Err("undeclared bucket");
    }
    Ok(deltas)
}

fn main() {
    // Exercise only a declared, empty no-op. This example never contacts a store.
    assert!(plan(&[], &BTreeSet::new()).is_ok());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states() -> Vec<Option<Item<'static>>> {
        let mut out = vec![None];
        for status in [
            "open",
            "closed",
            "blocked",
            "deferred",
            "tombstone",
            "custom",
        ] {
            for priority in [0, 2, 4, 255] {
                for kind in ["task", "ops", "ask"] {
                    for icebox in [false, true] {
                        out.push(Some(Item {
                            id: "one",
                            status,
                            priority,
                            kind,
                            icebox,
                        }));
                    }
                }
            }
        }
        out
    }

    // Independent recount: imperative classification, not contribution().
    fn recount(item: Option<&Item<'_>>) -> BTreeMap<Bucket, i64> {
        let mut counts = BTreeMap::new();
        if let Some(i) = item {
            if i.status == "tombstone" {
                counts.insert(Bucket::Tombstone, 1);
            } else if i.kind == "ops" {
                counts.insert(Bucket::Ops, 1);
            } else if i.kind != "ask" && !i.icebox {
                counts.insert(Bucket::Total, 1);
                counts.insert(Bucket::Status(i.status.into()), 1);
                counts.insert(Bucket::Priority(i.priority), 1);
                counts.insert(Bucket::StatusPriority(i.status.into(), i.priority), 1);
            }
        }
        counts
    }

    #[test]
    fn every_transition_matches_independent_recount() {
        let states = states();
        let declared = states
            .iter()
            .flat_map(|i| recount(i.as_ref()).into_keys())
            .collect();
        for before in &states {
            for after in &states {
                if before.is_none() && after.is_none() {
                    assert_eq!(plan(&[(None, None)], &declared), Err("empty transition"));
                    continue;
                }
                let mut actual = recount(before.as_ref());
                for (bucket, delta) in plan(&[(before.clone(), after.clone())], &declared).unwrap()
                {
                    *actual.entry(bucket).or_default() += delta;
                }
                actual.retain(|_, value| *value != 0);
                assert_eq!(actual, recount(after.as_ref()));
            }
        }
    }

    #[test]
    fn refuses_duplicate_logical_ids_and_undeclared_custom_status() {
        let item = Item {
            id: "one",
            status: "custom",
            priority: 2,
            kind: "task",
            icebox: false,
        };
        let declared = contribution(Some(&item));
        assert_eq!(
            plan(
                &[(None, Some(item.clone())), (None, Some(item.clone()))],
                &declared
            ),
            Err("transition identity conflict")
        );
        assert_eq!(
            plan(&[(None, Some(item))], &BTreeSet::new()),
            Err("undeclared bucket")
        );
    }

    #[test]
    fn transaction_coalesces_reversing_deltas_before_declaration_check() {
        let before = Item {
            id: "one",
            status: "custom",
            priority: 2,
            kind: "task",
            icebox: false,
        };
        let mut after = before.clone();
        after.id = "two";
        assert!(plan(
            &[(Some(before), None), (None, Some(after))],
            &BTreeSet::new()
        )
        .unwrap()
        .is_empty());
    }
}
