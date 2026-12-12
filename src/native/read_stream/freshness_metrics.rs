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

    /// Match the proof used by this read, never an unverified or older answer.
    /// Reads without a verified bound have no duration to attribute.
    pub(super) fn phases(&self, now: u64, bound: u64) -> Option<Phases> {
        let (sent, received) = self.proof?;
        if now.checked_sub(sent)? != bound || received > now {
            return None;
        }
        Some(Phases([received - sent, now - received]))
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
}
