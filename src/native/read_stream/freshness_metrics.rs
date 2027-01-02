//! Observations only: the verified applier remains the freshness authority.
use std::fmt::Write;

const PHASES: [&str; 3] = ["send_to_receive", "receive_to_reply", "total"];
const BUCKETS: [u64; 8] = [10, 50, 100, 500, 1000, 2500, 5000, 10000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Phases([u64; 2]);
impl Phases {
    pub(super) fn dominant(self) -> &'static str {
        PHASES[usize::from(self.0[1] > self.0[0])]
    }
}

/// Match the proof used by this read, never an unverified or older answer.
/// Reads without a verified bound have no duration to attribute.
pub(super) fn phases(proof: Option<(u64, u64)>, now: u64, bound: u64) -> Option<Phases> {
    let (sent, received) = proof?;
    if now.checked_sub(sent)? != bound || received > now {
        return None;
    }
    Some(Phases([received - sent, now - received]))
}

#[derive(Default)]
struct Histogram {
    buckets: [u64; BUCKETS.len()],
    count: u64,
    sum: u64,
}
impl Histogram {
    fn observe(&mut self, ms: u64) {
        self.count = self.count.saturating_add(1);
        self.sum = self.sum.saturating_add(ms);
        for (limit, count) in BUCKETS.iter().zip(&mut self.buckets) {
            if ms <= *limit {
                *count = count.saturating_add(1);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Metrics {
    proof: Option<(u64, u64)>,
    histograms: [[Histogram; 3]; 2],
}
impl Metrics {
    pub(super) fn proof(&mut self, sent: u64, received: u64) {
        self.proof = (received >= sent).then_some((sent, received));
    }

    /// The latest verified proof: when it was sent and received.
    pub(super) fn latest(&self) -> Option<(u64, u64)> {
        self.proof
    }

    #[cfg(test)]
    pub(super) fn phases(&self, now: u64, bound: u64) -> Option<Phases> {
        phases(self.proof, now, bound)
    }

    pub(super) fn observe(&mut self, phases: Phases, refused: bool) {
        let values = [
            phases.0[0],
            phases.0[1],
            phases.0[0].saturating_add(phases.0[1]),
        ];
        for (histogram, ms) in self.histograms[usize::from(refused)].iter_mut().zip(values) {
            histogram.observe(ms);
        }
    }

    /// Prometheus text exposition on the reader's existing periodic metrics log.
    pub(super) fn histograms(&self) -> String {
        let mut text = String::from("# TYPE seeds_push_read_freshness_ms histogram\n");
        for (outcome, histograms) in ["ok", "refused"].iter().zip(&self.histograms) {
            for (phase, h) in PHASES.iter().zip(histograms) {
                let labels = format!("phase=\"{phase}\",outcome=\"{outcome}\"");
                for (limit, count) in BUCKETS.iter().zip(h.buckets) {
                    let _ = writeln!(
                        text,
                        "seeds_push_read_freshness_ms_bucket{{{labels},le=\"{limit}\"}} {count}"
                    );
                }
                let _ = writeln!(
                    text,
                    "seeds_push_read_freshness_ms_bucket{{{labels},le=\"+Inf\"}} {}",
                    h.count
                );
                let _ = writeln!(
                    text,
                    "seeds_push_read_freshness_ms_count{{{labels}}} {}",
                    h.count
                );
                let _ = writeln!(
                    text,
                    "seeds_push_read_freshness_ms_sum{{{labels}}} {}",
                    h.sum
                );
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phases_sum_to_the_verified_bound_and_histograms_keep_outcomes() {
        let mut metrics = Metrics::default();
        metrics.proof(100, 4600);
        let phases = metrics.phases(6700, 6600).unwrap();
        assert_eq!(phases.0.iter().sum::<u64>(), 6600);
        assert_eq!(phases.dominant(), "send_to_receive");
        metrics.observe(phases, true);
        metrics.proof(7000, 7010);
        let phases = metrics.phases(7100, 100).unwrap();
        assert_eq!(phases.dominant(), "receive_to_reply");
        metrics.observe(phases, false);
        let text = metrics.histograms();
        assert!(text.contains("_sum{phase=\"total\",outcome=\"refused\"} 6600"));
        assert!(text.contains("_sum{phase=\"send_to_receive\",outcome=\"refused\"} 4500"));
        assert!(text.contains("_sum{phase=\"receive_to_reply\",outcome=\"refused\"} 2100"));
        assert!(text.contains("_bucket{phase=\"total\",outcome=\"ok\",le=\"100\"} 1"));
        assert!(text.contains("_bucket{phase=\"total\",outcome=\"refused\",le=\"5000\"} 0"));
        assert!(text.contains("_count{phase=\"total\",outcome=\"ok\"} 1"));
    }

    #[test]
    fn missing_mismatched_or_discontinuous_proofs_are_not_attributed() {
        let mut metrics = Metrics::default();
        assert!(metrics.phases(10, 10).is_none());
        metrics.proof(100, 200);
        assert!(metrics.phases(300, 201).is_none());
        assert!(metrics.phases(150, 50).is_none());
        metrics.proof(200, 100);
        assert!(metrics.phases(300, 100).is_none());
    }

    #[test]
    fn mixed_reads_around_five_seconds_match_the_expected_histogram_table() {
        // (sent, received, replied, refused). The outcome is the caller's: a slow
        // read may be accepted and a fast one refused.
        let reads = [
            (1_000, 5_999, 5_999, false),    // 4999 + 0 = 4999
            (10_000, 10_000, 14_999, true),  // 0 + 4999 = 4999
            (20_000, 20_000, 25_000, false), // 0 + 5000 = 5000
            (30_000, 35_000, 35_000, true),  // 5000 + 0 = 5000
            (40_000, 40_001, 45_001, false), // 1 + 5000 = 5001
            (50_000, 55_001, 55_001, true),  // 5001 + 0 = 5001
            (60_000, 62_500, 65_001, true),  // 2500 + 2501 = 5001
            (70_000, 75_001, 80_000, false), // 5001 + 4999 = 10000
            (90_000, 95_000, 100_001, true), // 5000 + 5001 = 10001
        ];
        let mut metrics = Metrics::default();
        for (sent, received, replied, refused) in reads {
            metrics.proof(sent, received);
            let phases = metrics.phases(replied, replied - sent).unwrap();
            metrics.observe(phases, refused);

            // Received before it was sent: unusable, and it must not leave the
            // previous valid proof behind for this reply.
            metrics.proof(sent, sent - 1);
            assert!(metrics.phases(replied, replied - sent).is_none());
            // Received after the reply it would have to support.
            metrics.proof(sent, replied + 1);
            assert!(metrics.phases(replied, replied - sent).is_none());
        }

        // Worked out by hand from the comments above, not from BUCKETS or PHASES.
        let limits = [
            "10", "50", "100", "500", "1000", "2500", "5000", "10000", "+Inf",
        ];
        let table = [
            ("send_to_receive", "ok", [2, 2, 2, 2, 2, 2, 3, 4, 4], 10_001),
            (
                "receive_to_reply",
                "ok",
                [1, 1, 1, 1, 1, 1, 4, 4, 4],
                14_999,
            ),
            ("total", "ok", [0, 0, 0, 0, 0, 0, 2, 4, 4], 25_000),
            (
                "send_to_receive",
                "refused",
                [1, 1, 1, 1, 1, 2, 4, 5, 5],
                17_501,
            ),
            (
                "receive_to_reply",
                "refused",
                [2, 2, 2, 2, 2, 2, 4, 5, 5],
                12_501,
            ),
            ("total", "refused", [0, 0, 0, 0, 0, 0, 2, 4, 5], 30_002),
        ];
        let name = "seeds_push_read_freshness_ms";
        let mut expected = vec![format!("# TYPE {name} histogram")];
        for (phase, outcome, cumulative, sum) in table {
            let labels = format!("phase=\"{phase}\",outcome=\"{outcome}\"");
            for (limit, count) in limits.iter().zip(cumulative) {
                expected.push(format!("{name}_bucket{{{labels},le=\"{limit}\"}} {count}"));
            }
            expected.push(format!("{name}_count{{{labels}}} {}", cumulative[8]));
            expected.push(format!("{name}_sum{{{labels}}} {sum}"));
        }
        let text = metrics.histograms();
        assert_eq!(text.lines().collect::<Vec<_>>(), expected);
    }
}
