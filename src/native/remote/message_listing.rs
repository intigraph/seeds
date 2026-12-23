//! Page subjects first: a server's implicit fact-row cap must never split a
//! message and turn an ordinary mailbox into an apparently corrupt record.
use super::*;

type Rows = Vec<BTreeMap<String, Obj>>;

/// How a listing pages its reads. Every page and fact read stays under the
/// server's 10,000-row cap, and an answer that reaches its own `LIMIT` is
/// treated as possibly cut short: subjects page on, facts split in half.
///
/// The engine evaluates the whole recipient pattern before `ORDER BY` and
/// `LIMIT`, so every subject page costs a full scan of the recipient's
/// messages in the window. Pages are therefore large: a backlog of a thousand
/// unread messages is one subject read and a few fact reads, not one read per
/// hundred messages, each rescanning the mailbox.
#[derive(Clone, Copy)]
struct Limits {
    /// Subjects per page (the subject query's `LIMIT`).
    subject_page: usize,
    /// Subjects hydrated per fact read.
    fact_subjects: usize,
    /// The fact read's `LIMIT`; a read that reaches it is split.
    fact_limit: usize,
}

const LIMITS: Limits = Limits {
    subject_page: 4096,
    fact_subjects: 512,
    fact_limit: 8192,
};
const MAX_PAGES: usize = 1024;
/// The most windows an unread recipient read queries directly, one exact
/// window per subject query. A seven-day TTL selects at most two windows
/// (`message::windows_since`); a longer scope keeps the presence probe so the
/// fan-out stays bounded by the probe chunks, not by the window history.
const DIRECT_UNREAD_WINDOWS: usize = 2;

// Historical windows usually contain no live mail for this recipient. Prove
// that in bounded groups instead of spending one empty subject query per week.
// This is a fresh scoped read, never a recent-window shortcut or receipt cache.
fn populated_windows(
    windows: &[String],
    recipient: &str,
    sent_filter: &str,
    select: &mut impl FnMut(&str) -> Result<(Rows, bool)>,
) -> Result<Vec<String>> {
    if windows.len() <= 1 {
        return Ok(windows.to_vec());
    }
    let mut populated = BTreeSet::new();
    for chunk in windows.chunks(64) {
        let values = chunk
            .iter()
            .map(|w| format!("<{w}>"))
            .collect::<Vec<_>>()
            .join(" ");
        let dataset = chunk
            .iter()
            .map(|w| format!("FROM NAMED <{w}>"))
            .collect::<Vec<_>>()
            .join(" ");
        let query = format!("SELECT DISTINCT ?window {dataset} WHERE {{ VALUES ?window {{ {values} }} GRAPH ?window {{ {} . }} }} LIMIT {}", subject_pattern(recipient, sent_filter), chunk.len() + 1);
        let (rows, truncated) = select(&query)?;
        if truncated || rows.len() > chunk.len() {
            return Err(SdError::failed(
                "incomplete message window presence coverage",
            ));
        }
        for row in rows {
            let Some(Obj::Iri(window)) = row.get("window") else {
                return Err(SdError::failed("invalid message window presence row"));
            };
            if !chunk.contains(window) || !populated.insert(window.clone()) {
                return Err(SdError::failed(
                    "message window presence escaped scope or repeated",
                ));
            }
        }
    }
    Ok(windows
        .iter()
        .filter(|w| populated.contains(*w))
        .cloned()
        .collect())
}

/// The message subject pattern. A bound recipient leads, so the remote engine
/// seeks the recipient index and only then checks type, instead of expanding
/// every message in the window first (the inbox read uses the same order).
fn subject_pattern(recipient: &str, sent_filter: &str) -> String {
    let s = vocab::SCHEMA;
    if recipient.is_empty() {
        format!("?m a <{s}Message>{sent_filter}")
    } else {
        format!("?m{recipient} ; a <{s}Message>{sent_filter}")
    }
}

fn facts(
    window: &str,
    subjects: &[String],
    fact_limit: usize,
    select: &mut impl FnMut(&str) -> Result<(Rows, bool)>,
) -> Result<Rows> {
    let values = subjects
        .iter()
        .map(|s| format!("<{s}>"))
        .collect::<Vec<_>>()
        .join(" ");
    let query = format!("SELECT ?m ?p ?o WHERE {{ VALUES ?m {{ {values} }} GRAPH <{window}> {{ ?m ?p ?o }} }} LIMIT {fact_limit}");
    let (rows, truncated) = select(&query)?;
    if truncated || rows.len() >= fact_limit {
        if subjects.len() <= 1 {
            return Err(SdError::failed(format!(
                "message fact coverage exceeded for {} in {window}",
                subjects[0]
            )));
        }
        let mid = subjects.len() / 2;
        let mut left = facts(window, &subjects[..mid], fact_limit, select)?;
        left.extend(facts(window, &subjects[mid..], fact_limit, select)?);
        return Ok(left);
    }
    Ok(rows)
}

pub(super) fn collect(
    windows: &[String],
    recipient: Option<&str>,
    since: Option<&str>,
    select: impl FnMut(&str) -> Result<(Rows, bool)>,
) -> Result<crate::message::Listing> {
    collect_selected(windows, recipient, since, false, LIMITS, select)
}

/// Only messages without a literal `schema:dateRead` in their window, which is
/// exactly what `Message::from_facts` leaves with `read_at: None` (aegis-jve).
/// The read predicate runs in every selecting query (the presence probe when
/// one runs, and the subject queries), so marked mail is never paged or
/// hydrated just to be discarded by the caller. Every selected
/// subject is still hydrated and validated; a malformed unread record still
/// surfaces as a warning.
pub(super) fn collect_unread(
    windows: &[String],
    recipient: Option<&str>,
    since: Option<&str>,
    select: impl FnMut(&str) -> Result<(Rows, bool)>,
) -> Result<crate::message::Listing> {
    collect_selected(windows, recipient, since, true, LIMITS, select)
}

fn collect_selected(
    windows: &[String],
    recipient: Option<&str>,
    since: Option<&str>,
    unread: bool,
    limits: Limits,
    mut select: impl FnMut(&str) -> Result<(Rows, bool)>,
) -> Result<crate::message::Listing> {
    let mut out = crate::message::Listing::default();
    // aegis-9qx: the TTL cutoff runs in the subject query, so an expired
    // message is never paged out of the server. Only the cutoff instant (an
    // xsd:dateTime the client computed) enters the query.
    let sent_filter = since
        .map(|cutoff| {
            format!(
                " ; <{}dateSent> ?sent . FILTER(?sent >= \"{}\"^^<{}>)",
                vocab::SCHEMA,
                escape_literal(cutoff),
                vocab::XSD_DATE_TIME
            )
        })
        .unwrap_or_default();
    let recipient = recipient
        .map(|r| {
            format!(
                " <{}recipient> <{}>",
                vocab::SCHEMA,
                vocab::principal_iri(r)
            )
        })
        .unwrap_or_default();
    let sent_filter = if unread {
        format!(
            "{sent_filter} . FILTER NOT EXISTS {{ ?m <{}dateRead> ?read . FILTER(isLiteral(?read)) }}",
            vocab::SCHEMA
        )
    } else {
        sent_filter
    };
    // An unread mailbox read over a live scope (at most DIRECT_UNREAD_WINDOWS
    // windows) is bounded to the exact recipient, the unread predicate and one
    // exact window per query, with no window union probe: with the read
    // predicate that scan is what outran the server's read deadline. A wider
    // scope (--include-expired, no TTL, a long TTL) keeps the recipient-first
    // probe, so the query count never grows with the window history.
    let windows = if unread && !recipient.is_empty() && windows.len() <= DIRECT_UNREAD_WINDOWS {
        windows.to_vec()
    } else {
        populated_windows(windows, &recipient, &sent_filter, &mut select)?
    };
    for window in &windows {
        let mut after = String::new();
        let mut complete = false;
        for _ in 0..MAX_PAGES {
            let cursor = if after.is_empty() {
                String::new()
            } else {
                format!("FILTER(STR(?m) > \"{}\")", escape_literal(&after))
            };
            let query = format!("SELECT DISTINCT ?m WHERE {{ GRAPH <{window}> {{ {} . {cursor} }} }} ORDER BY STR(?m) LIMIT {}", subject_pattern(&recipient, &sent_filter), limits.subject_page);
            let (rows, truncated) = select(&query)?;
            if truncated || rows.len() > limits.subject_page {
                return Err(SdError::failed(format!(
                    "incomplete message subject page in {window}"
                )));
            }
            let mut subjects = Vec::new();
            for row in &rows {
                let Some(Obj::Iri(m)) = row.get("m") else {
                    return Err(SdError::failed(format!(
                        "invalid message subject in {window}"
                    )));
                };
                if !m.starts_with(&format!("{}message/", vocab::SEEDS_BASE)) || m <= &after {
                    return Err(SdError::failed(format!(
                        "non-progressing message subject page in {window}"
                    )));
                }
                after = m.clone();
                subjects.push(m.clone());
            }
            if !subjects.is_empty() {
                let mut by: BTreeMap<String, Vec<Fact>> =
                    subjects.iter().map(|s| (s.clone(), Vec::new())).collect();
                let mut fact_rows = Vec::new();
                for batch in subjects.chunks(limits.fact_subjects) {
                    fact_rows.extend(facts(window, batch, limits.fact_limit, &mut select)?);
                }
                for row in fact_rows {
                    let (Some(Obj::Iri(m)), Some(Obj::Iri(p)), Some(o)) =
                        (row.get("m"), row.get("p"), row.get("o"))
                    else {
                        return Err(SdError::failed(format!(
                            "invalid message fact row in {window}"
                        )));
                    };
                    let entry = by
                        .get_mut(m)
                        .ok_or_else(|| SdError::failed("message fact escaped selected subjects"))?;
                    entry.push((p.clone(), o.clone()));
                }
                for (subject, facts) in by {
                    match crate::message::Message::from_facts(&facts) {
                        Some(m) if crate::message::message_iri(&m.id) == subject => {
                            if !since.is_some_and(|c| crate::message::is_expired(&m, c))
                                && !(unread && m.read_at.is_some())
                            {
                                out.messages.push(m)
                            }
                        }
                        _ => out.warnings.push(format!(
                            "message listing incomplete: {subject} in {window} is malformed; omitted from this listing"
                        )),
                    }
                }
            }
            if rows.len() < limits.subject_page {
                complete = true;
                break;
            }
        }
        if !complete {
            return Err(SdError::failed(format!(
                "message subject page budget reached in {window}"
            )));
        }
    }
    out.messages
        .sort_by(|a, b| (&a.sent_at, &a.id).cmp(&(&b.sent_at, &b.id)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_history_is_one_scoped_probe_not_one_query_per_window() {
        let windows: Vec<_> = (1..=20)
            .map(|n| format!("https://example.org/mail/{n}"))
            .collect();
        let mut calls = 0;
        let listing = collect(
            &windows,
            Some("reader"),
            Some("2026-11-13T06:00:00Z"),
            |q| {
                calls += 1;
                assert!(q.starts_with("SELECT DISTINCT ?window"), "{q}");
                for w in &windows {
                    assert!(q.contains(&format!("FROM NAMED <{w}>")));
                }
                assert!(q.contains(&vocab::principal_iri("reader")));
                assert!(q.contains("FILTER(?sent >="));
                Ok((vec![], false))
            },
        )
        .unwrap();
        assert_eq!(calls, 1);
        assert!(listing.messages.is_empty() && listing.warnings.is_empty());
    }

    #[test]
    fn unread_recipient_reads_are_exact_window_recipient_first_and_bounded() {
        let windows: Vec<String> = vec![
            "https://example.org/mail/a".into(),
            "https://example.org/mail/b".into(),
        ];
        let not_read = format!(
            "FILTER NOT EXISTS {{ ?m <{}dateRead> ?read . FILTER(isLiteral(?read)) }}",
            vocab::SCHEMA
        );
        let lead = format!(
            "?m <{}recipient> <{}> ; a <{}Message>",
            vocab::SCHEMA,
            vocab::principal_iri("reader"),
            vocab::SCHEMA
        );
        let mut seen = Vec::new();
        let listing = collect_unread(
            &windows,
            Some("reader"),
            Some("2026-11-13T06:00:00Z"),
            |q| {
                seen.push(q.to_string());
                Ok((vec![], false))
            },
        )
        .unwrap();
        assert!(listing.messages.is_empty() && listing.warnings.is_empty());
        // One bounded subject query per exact window; no window union probe.
        assert_eq!(seen.len(), windows.len());
        for (q, w) in seen.iter().zip(&windows) {
            assert!(q.starts_with("SELECT DISTINCT ?m"), "{q}");
            assert!(q.contains(&format!("GRAPH <{w}>")), "{q}");
            assert!(!q.contains("?window"), "{q}");
            assert!(q.contains(&lead), "{q}");
            assert!(q.contains(&not_read), "{q}");
            assert!(q.contains("FILTER(?sent >="), "{q}");
            assert!(q.contains(&format!("LIMIT {}", LIMITS.subject_page)), "{q}");
        }
    }

    #[test]
    fn unread_recipient_over_many_windows_keeps_the_bounded_presence_probe() {
        // --include-expired / no TTL with --all-windows: twenty historical
        // weeks, no cutoff. The direct path would send twenty subject queries.
        let windows: Vec<_> = (1..=20)
            .map(|n| format!("https://example.org/mail/{n}"))
            .collect();
        let lead = format!(
            "?m <{}recipient> <{}> ; a <{}Message>",
            vocab::SCHEMA,
            vocab::principal_iri("reader"),
            vocab::SCHEMA
        );
        let mut seen = Vec::new();
        let listing = collect_unread(&windows, Some("reader"), None, |q| {
            seen.push(q.to_string());
            Ok((vec![], false))
        })
        .unwrap();
        assert!(listing.messages.is_empty() && listing.warnings.is_empty());
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(
            seen[0].starts_with("SELECT DISTINCT ?window"),
            "{}",
            seen[0]
        );
        assert!(seen[0].contains(&lead), "{}", seen[0]);
        assert!(seen[0].contains("dateRead"), "{}", seen[0]);
        for w in &windows {
            assert!(seen[0].contains(&format!("<{w}>")), "{}", seen[0]);
        }

        // Three windows is already past the direct bound: still one probe.
        let mut calls = 0;
        collect_unread(
            &windows[..3],
            Some("reader"),
            Some("2026-11-13T06:00:00Z"),
            |q| {
                calls += 1;
                assert!(q.starts_with("SELECT DISTINCT ?window"), "{q}");
                Ok((vec![], false))
            },
        )
        .unwrap();
        assert_eq!(calls, 1);
    }

    #[test]
    fn unread_without_a_recipient_keeps_the_presence_probe() {
        let windows: Vec<String> = vec![
            "https://example.org/mail/a".into(),
            "https://example.org/mail/b".into(),
        ];
        let mut seen = Vec::new();
        collect_unread(&windows, None, None, |q| {
            seen.push(q.to_string());
            assert!(q.contains("dateRead"), "{q}");
            assert!(
                q.contains(&format!("?m a <{}Message>", vocab::SCHEMA)),
                "{q}"
            );
            Ok((vec![], false))
        })
        .unwrap();
        assert_eq!(seen.len(), 1);
        assert!(
            seen[0].starts_with("SELECT DISTINCT ?window"),
            "{}",
            seen[0]
        );
        // The ordinary listing keeps read mail: no read predicate.
        collect(&windows, Some("reader"), None, |q| {
            assert!(!q.contains("dateRead"), "{q}");
            Ok((vec![], false))
        })
        .unwrap();
    }

    #[test]
    fn presence_refuses_unknown_duplicate_truncated_and_malformed_rows() {
        let windows: Vec<String> = vec![
            "https://example.org/a".into(),
            "https://example.org/b".into(),
        ];
        let row = |w: &str| BTreeMap::from([("window".into(), Obj::Iri(w.into()))]);
        for (rows, truncated) in [
            (vec![], true),
            (vec![BTreeMap::new()], false),
            (vec![row("https://example.org/outside")], false),
            (vec![row(&windows[0]), row(&windows[0])], false),
        ] {
            assert!(collect(&windows, None, None, |_| Ok((rows.clone(), truncated))).is_err());
        }
    }

    #[test]
    fn presence_is_bounded_and_keeps_nonempty_windows_in_caller_order() {
        let windows: Vec<_> = (0..130)
            .map(|n| format!("https://example.org/mail/{n}"))
            .collect();
        let mut probes = 0;
        let got = populated_windows(&windows, "", "", &mut |q| {
            let chunk = &windows[probes * 64..((probes + 1) * 64).min(windows.len())];
            probes += 1;
            assert!(q.contains(&format!("LIMIT {}", chunk.len() + 1)));
            Ok((
                chunk
                    .iter()
                    .rev()
                    .map(|w| BTreeMap::from([("window".into(), Obj::Iri(w.clone()))]))
                    .collect(),
                false,
            ))
        })
        .unwrap();
        assert_eq!(probes, 3);
        assert_eq!(got, windows);
    }

    fn message(n: usize) -> crate::message::Message {
        crate::message::Message {
            id: format!("msg-{n:020}"),
            recipient: "reader".into(),
            sender: Some("sender".into()),
            sent_at: "2026-11-02T00:00:00Z".into(),
            text: "message".into(),
            kind: "note".into(),
            delivery_key: Some(format!("key-{n}")),
            about: Vec::new(),
            read_at: None,
        }
    }

    #[test]
    fn silent_fact_cap_never_splits_a_message_or_hides_later_mail() {
        let window = "https://example.org/project/mail/messages/2026-W45".to_string();
        let expected: Vec<_> = (0..1300).map(message).collect();
        let subjects: Vec<_> = expected
            .iter()
            .map(|m| crate::message::message_iri(&m.id))
            .collect();
        // Small limits force subject paging, several fact batches per page and
        // fact splits, against a server that silently caps at the fact limit.
        let limits = Limits {
            subject_page: 128,
            fact_subjects: 128,
            fact_limit: 1000,
        };
        let mut page = 0;
        let mut fact_splits = 0;
        let listing = collect_selected(&[window], None, None, false, limits, |query| {
            if query.starts_with("SELECT DISTINCT") {
                assert!(query.contains(&format!("LIMIT {}", limits.subject_page)));
                if page > 0 {
                    assert!(query.contains(&subjects[page - 1]));
                }
                let end = (page + limits.subject_page).min(subjects.len());
                let rows = subjects[page..end]
                    .iter()
                    .map(|s| BTreeMap::from([("m".into(), Obj::Iri(s.clone()))]))
                    .collect();
                page = end;
                return Ok((rows, false));
            }
            let mut rows = Vec::new();
            for (m, subject) in expected.iter().zip(&subjects) {
                if query.contains(&format!("<{subject}>")) {
                    for (p, o) in m.facts() {
                        rows.push(BTreeMap::from([
                            ("m".into(), Obj::Iri(subject.clone())),
                            ("p".into(), Obj::Iri(p)),
                            ("o".into(), o),
                        ]));
                    }
                }
            }
            if rows.len() >= limits.fact_limit {
                fact_splits += 1;
            }
            rows.truncate(limits.fact_limit); // A silent server cap at the fact limit.
            Ok((rows, false))
        })
        .unwrap();
        assert!(fact_splits > 0);
        assert_eq!(listing.messages, expected);
        assert!(listing.warnings.is_empty());
    }

    #[test]
    fn an_unread_backlog_is_one_subject_read_and_few_fact_reads() {
        // A lead with ~950 unread messages in a window: the subject scan runs
        // once, not once per small page, and facts hydrate in a few batches.
        let window = "https://example.org/project/mail/messages/2026-W45".to_string();
        let expected: Vec<_> = (0..950).map(message).collect();
        let subjects: Vec<_> = expected
            .iter()
            .map(|m| crate::message::message_iri(&m.id))
            .collect();
        let (mut subject_reads, mut fact_reads) = (0, 0);
        let listing = collect_unread(&[window], Some("reader"), None, |query| {
            if query.starts_with("SELECT DISTINCT") {
                subject_reads += 1;
                assert!(query.contains(&format!("LIMIT {}", LIMITS.subject_page)));
                let rows = subjects
                    .iter()
                    .map(|s| BTreeMap::from([("m".into(), Obj::Iri(s.clone()))]))
                    .collect();
                return Ok((rows, false));
            }
            fact_reads += 1;
            assert!(query.contains(&format!("LIMIT {}", LIMITS.fact_limit)));
            let mut rows = Vec::new();
            for (m, subject) in expected.iter().zip(&subjects) {
                if query.contains(&format!("<{subject}>")) {
                    for (p, o) in m.facts() {
                        rows.push(BTreeMap::from([
                            ("m".into(), Obj::Iri(subject.clone())),
                            ("p".into(), Obj::Iri(p)),
                            ("o".into(), o),
                        ]));
                    }
                }
            }
            assert!(rows.len() < LIMITS.fact_limit);
            Ok((rows, false))
        })
        .unwrap();
        assert_eq!(listing.messages, expected);
        assert_eq!(subject_reads, 1);
        assert_eq!(fact_reads, 2);
    }

    #[test]
    fn a_real_malformed_record_is_named_while_good_messages_survive() {
        let good = message(1);
        let bad = message(2);
        let ids = [
            crate::message::message_iri(&good.id),
            crate::message::message_iri(&bad.id),
        ];
        let listing = collect(
            &["https://example.org/project/mail/messages/2026-W45".into()],
            None,
            None,
            |query| {
                if query.starts_with("SELECT DISTINCT") {
                    return Ok((
                        ids.iter()
                            .map(|s| BTreeMap::from([("m".into(), Obj::Iri(s.clone()))]))
                            .collect(),
                        false,
                    ));
                }
                let mut rows = Vec::new();
                for (n, m) in [&good, &bad].iter().enumerate() {
                    for (p, o) in m.facts() {
                        if n == 1 && p == format!("{}recipient", vocab::SCHEMA) {
                            continue;
                        }
                        rows.push(BTreeMap::from([
                            ("m".into(), Obj::Iri(ids[n].clone())),
                            ("p".into(), Obj::Iri(p)),
                            ("o".into(), o),
                        ]));
                    }
                }
                Ok((rows, false))
            },
        )
        .unwrap();
        assert_eq!(listing.messages, vec![good]);
        assert_eq!(listing.warnings.len(), 1);
        assert!(listing.warnings[0].contains(&bad.id));
        assert!(listing.warnings[0].starts_with("message listing incomplete:"));
    }

    #[test]
    fn a_ttl_cutoff_filters_in_the_subject_query_and_again_on_the_client() {
        // aegis-9qx: the server is asked only for messages sent at or after the
        // cutoff. A server that ignored the filter still cannot leak an expired
        // message into the listing.
        let mut fresh = message(1);
        fresh.sent_at = "2026-11-19T00:00:00Z".into();
        let mut old = message(2);
        old.sent_at = "2026-11-12T00:00:00Z".into();
        let ids = [
            crate::message::message_iri(&fresh.id),
            crate::message::message_iri(&old.id),
        ];
        let mut subject_queries = Vec::new();
        let listing = collect(
            &["https://example.org/project/mail/messages/2026-W47".into()],
            Some("reader"),
            Some("2026-11-13T06:00:00Z"),
            |query| {
                if query.starts_with("SELECT DISTINCT") {
                    subject_queries.push(query.to_string());
                    return Ok((
                        ids.iter()
                            .map(|s| BTreeMap::from([("m".into(), Obj::Iri(s.clone()))]))
                            .collect(),
                        false,
                    ));
                }
                let mut rows = Vec::new();
                for (n, m) in [&fresh, &old].iter().enumerate() {
                    for (p, o) in m.facts() {
                        rows.push(BTreeMap::from([
                            ("m".into(), Obj::Iri(ids[n].clone())),
                            ("p".into(), Obj::Iri(p)),
                            ("o".into(), o),
                        ]));
                    }
                }
                Ok((rows, false))
            },
        )
        .unwrap();
        assert_eq!(listing.messages, vec![fresh]);
        assert!(listing.warnings.is_empty());
        let q = &subject_queries[0];
        assert!(
            q.contains(&format!("<{}dateSent> ?sent", vocab::SCHEMA)),
            "{q}"
        );
        assert!(
            q.contains(&format!(
                "FILTER(?sent >= \"2026-11-13T06:00:00Z\"^^<{}>)",
                vocab::XSD_DATE_TIME
            )),
            "{q}"
        );
        // Without a cutoff the subject query is unchanged.
        let mut plain = Vec::new();
        collect(
            &["https://example.org/project/mail/messages/2026-W47".into()],
            None,
            None,
            |query| {
                plain.push(query.to_string());
                Ok((Vec::new(), false))
            },
        )
        .unwrap();
        assert!(!plain[0].contains("dateSent"), "{}", plain[0]);
    }

    #[test]
    fn truncated_subjects_and_nonprogressing_pages_are_errors() {
        let window = ["https://example.org/project/mail/messages/2026-W45".into()];
        assert!(collect(&window, None, None, |_| Ok((Vec::new(), true))).is_err());
        let row = BTreeMap::from([(
            "m".into(),
            Obj::Iri(crate::message::message_iri("msg-repeat")),
        )]);
        assert!(collect(&window, None, None, |_| Ok((
            vec![row.clone(), row.clone()],
            false
        )))
        .is_err());
    }
}
