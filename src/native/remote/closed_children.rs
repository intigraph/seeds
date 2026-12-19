use crate::vocab::{self, term};

/// Part of the same WHERE as the parent revision and comment-index checks.
/// Positive matches catch removals and missing status. The inverse edge scan
/// catches additions, including subjects absent from the caller's snapshot.
pub(super) fn closed_children_guard(
    [graph, ephemeral]: [&str; 2],
    parent: &str,
    revision: u64,
    children: &[String],
) -> String {
    let parent = vocab::item_iri(parent);
    let edge = term::child_of();
    let status = term::status();
    let rev = term::revision();
    let ids: Vec<_> = children
        .iter()
        .map(|id| format!("<{}>", vocab::item_iri(id)))
        .collect();
    let mut guard = format!(
        r#"GRAPH <{graph}> {{ <{parent}> <{status}> ?parentStatus }}
           FILTER(?parentStatus IN ("open", "in_progress", "in_review", "awaiting_acceptance",
                                    "blocked", "deferred", "hooked"))
           FILTER NOT EXISTS {{ GRAPH <{graph}> {{ <{parent}> <{status}> ?other .
               FILTER(!sameTerm(?other, ?parentStatus)) }} }}
           FILTER NOT EXISTS {{ GRAPH <{graph}> {{ <{parent}> <{rev}> ?otherRevision .
               FILTER(!sameTerm(?otherRevision, {revision})) }} }}
           FILTER NOT EXISTS {{ GRAPH <{ephemeral}> {{ ?child <{edge}> <{parent}> }} }} "#
    );
    let extra = if ids.is_empty() {
        String::new()
    } else {
        format!("FILTER(?child NOT IN ({}))", ids.join(", "))
    };
    guard.push_str(&format!(
        "FILTER NOT EXISTS {{ GRAPH <{graph}> {{ ?child <{edge}> <{parent}> . {extra} }} }} "
    ));
    for child in ids {
        guard.push_str(&format!(
            r#"GRAPH <{graph}> {{ {child} <{edge}> <{parent}> ; <{status}> "closed" }}
               FILTER NOT EXISTS {{ GRAPH <{graph}> {{ {child} <{status}> ?otherStatus .
                   FILTER(!sameTerm(?otherStatus, "closed")) }} }}
               FILTER NOT EXISTS {{ GRAPH <{graph}> {{ {child} <{edge}> ?otherParent .
                   FILTER(!sameTerm(?otherParent, <{parent}>)) }} }} "#
        ));
    }
    guard
}
