//! Bounded labels and journal volume, independent of refusal traffic/contents.
use super::refusal_reason;

const LOG_EVERY_MS: u64 = 60_000;
// Stable client reason codes and journal counter labels. Do not derive labels
// from free text; new producer messages use read_refused until classified.
const CODES: [&str; 9] = [
    "freshness_unknown",
    "proof_budget",
    "binding_mismatch",
    "transport_unavailable",
    "protocol_invalid",
    "replica_unavailable",
    "read_refused",
    "source_moved",
    "new_copy_needed",
];

/// Only the leading wire tag identifies a reason. Never relay diagnostic text.
pub(in crate::native) fn result_reason(message: &str) -> Option<&'static str> {
    let (tag, _) = message
        .strip_prefix("push read UNKNOWN [reason=")?
        .split_once("]:")?;
    Some(
        CODES
            .into_iter()
            .find(|&code| code == tag)
            .unwrap_or("other"),
    )
}

// Existing error producers return text. Keep classification here, before the
// bounded wire/journal rendering, rather than using variable text as labels.
fn classify(message: &str) -> usize {
    if message.contains("a new copy is needed") {
        8
    } else if message.contains("the board source moved") {
        7
    } else if message.contains("replica bounded freshness is UNKNOWN") {
        0
    } else if message.contains("proof budget") {
        1
    } else if message.contains("binding") || message.contains("source or epoch changed") {
        2
    } else if message.contains("local transport") {
        3
    } else if message.contains("protocol") || message.contains("IPC frame") {
        4
    } else if message.contains("replica") {
        5
    } else {
        6
    }
}

#[derive(Default)]
pub(super) struct Refusals {
    pub(super) spans: super::spans::Reader,
    pub(super) freshness: super::freshness_metrics::Metrics,
    totals: [u64; CODES.len()],
    suppressed: [u64; CODES.len()],
    last_log: [Option<u64>; CODES.len()],
}

impl Refusals {
    fn observe(&mut self, now: u64, message: &str) -> (String, Option<String>) {
        let i = classify(message);
        self.totals[i] = self.totals[i].saturating_add(1);
        // Prefix first: truncating a long underlying reason cannot erase code.
        // Retain the existing Result<Reply,String> IPC envelope for old clients.
        let wire = refusal_reason(&format!(
            "push read UNKNOWN [reason={}]: {message}",
            CODES[i]
        ));
        let log = if self.last_log[i].is_none_or(|last| now.saturating_sub(last) >= LOG_EVERY_MS) {
            self.last_log[i] = Some(now);
            let suppressed = std::mem::take(&mut self.suppressed[i]);
            Some(format!(
                "sd read-stream: refusal reason={} total={} suppressed={} detail={}",
                CODES[i], self.totals[i], suppressed, wire
            ))
        } else {
            self.suppressed[i] = self.suppressed[i].saturating_add(1);
            None
        };
        (wire, log)
    }

    pub(super) fn report(&mut self, now: u64, message: &str) -> String {
        let (wire, log) = self.observe(now, message);
        if let Some(log) = log {
            eprintln!("{log}");
        }
        wire
    }

    // All fixed labels, including zeros; every refused read is counted even
    // when its individual journal entry is rate-limited or its client left.
    pub(super) fn counters(&self) -> String {
        CODES
            .iter()
            .enumerate()
            .map(|(i, code)| {
                format!(
                    "refusals_total{{reason={code}}}={} refusals_suppressed_pending{{reason={code}}}={}",
                    self.totals[i], self.suppressed[i]
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_finite_and_distinguish_refusal_classes() {
        for (message, code) in [
            ("replica bounded freshness is UNKNOWN", "freshness_unknown"),
            ("read exceeded proof budget (bound 9000 ms)", "proof_budget"),
            (
                "read request differs from admitted binding",
                "binding_mismatch",
            ),
            (
                "local transport or pinned input unavailable",
                "transport_unavailable",
            ),
            (
                "push read UNKNOWN: local transport or pinned input unavailable: snapshot parent",
                "transport_unavailable",
            ),
            ("invalid bounded protocol input", "protocol_invalid"),
            ("replica bootstrap is incomplete", "replica_unavailable"),
            ("unclassified engine error", "read_refused"),
            (
                "the board source moved: the admitted source no longer owns these graphs",
                "source_moved",
            ),
            (
                crate::native::stream_projection::Moved::Boundary.message(),
                "new_copy_needed",
            ),
        ] {
            assert_eq!(CODES[classify(message)], code);
        }
    }

    #[test]
    fn flood_is_counted_but_journal_is_bounded_and_other_reasons_still_log() {
        let mut state = Refusals::default();
        let message = "replica bounded freshness is UNKNOWN after waiting 5006 ms (bound 8695 ms, last frame 7741 ms)";
        let (wire, first) = state.observe(0, message);
        assert!(wire.contains("[reason=freshness_unknown]"));
        assert!(wire.contains("bound 8695 ms"));
        assert!(first.unwrap().contains("last frame 7741 ms"));
        for now in 1..60_000 {
            assert!(state.observe(now, message).1.is_none());
        }
        assert!(state
            .observe(59_999, "read exceeded proof budget")
            .1
            .is_some());
        let (_, next) = state.observe(60_000, message);
        let next = next.unwrap();
        assert!(next.contains("total=60001 suppressed=59999"));
        assert!(state
            .counters()
            .contains("refusals_total{reason=freshness_unknown}=60001"));
        assert!(state
            .counters()
            .contains("refusals_total{reason=proof_budget}=1"));
    }

    #[test]
    fn proof_and_transport_log_windows_reset_independently() {
        let mut state = Refusals::default();
        let proof = ("read exceeded proof budget", "proof_budget");
        let transport = ("local transport unavailable", "transport_unavailable");
        let offset = LOG_EVERY_MS / 2;
        let proof_due = LOG_EVERY_MS;
        let transport_due = offset + LOG_EVERY_MS;

        // Each counter pair is (total, pending) after this observation.
        for (now, (message, code), journal, proof_counts, transport_counts) in [
            (0, proof, Some((1, 0)), (1, 0), (0, 0)),
            (offset, transport, Some((1, 0)), (1, 0), (1, 0)),
            (offset + 1, transport, None, (1, 0), (2, 1)),
            (proof_due - 1, proof, None, (2, 1), (2, 1)),
            (proof_due, proof, Some((3, 1)), (3, 0), (2, 1)),
            (proof_due + 1, proof, None, (4, 1), (2, 1)),
            (transport_due - 1, transport, None, (4, 1), (3, 2)),
            (transport_due, transport, Some((4, 2)), (4, 1), (4, 0)),
        ] {
            let (wire, log) = state.observe(now, message);
            assert_eq!(result_reason(&wire), Some(code), "at {now} ms");
            let expected = journal.map(|(total, suppressed)| {
                format!(
                    "sd read-stream: refusal reason={code} total={total} suppressed={suppressed} detail={wire}"
                )
            });
            assert_eq!(log, expected, "at {now} ms");

            let counters = state.counters();
            for (reason, (total, pending)) in
                [(proof.1, proof_counts), (transport.1, transport_counts)]
            {
                let expected = format!(
                    "refusals_total{{reason={reason}}}={total} refusals_suppressed_pending{{reason={reason}}}={pending}"
                );
                assert!(counters.contains(&expected), "at {now} ms: {counters}");
            }
        }
    }

    #[test]
    fn unknown_text_never_becomes_a_label_and_wire_is_bounded_single_line() {
        let mut state = Refusals::default();
        for text in ["one arbitrary error", "another arbitrary error"] {
            let (wire, _) = state.observe(1, text);
            assert!(wire.contains("[reason=read_refused]"));
            assert!(super::super::relayed_refusal(&wire)
                .message
                .contains("[reason=read_refused]"));
        }
        let (wire, log) = state.observe(60_001, &format!("{}\n\r\t\u{1b}", "x".repeat(1000)));
        assert!(wire.chars().count() <= super::super::MAX_REASON + 1);
        assert!(!wire.chars().any(char::is_control));
        assert!(!log.unwrap().chars().any(char::is_control));
        assert!(state
            .counters()
            .contains("refusals_total{reason=read_refused}=3"));
    }
}
