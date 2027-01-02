//! How long one pass of the serving loop holds up the next, with and without
//! an image write running. A gap is how long an arriving read or proof can wait
//! for the loop. Renders are part of it only without a shared replica, when the
//! loop's thread also renders (see lanes.rs). Metadata only.
use std::time::{Duration, Instant};

#[derive(Default)]
struct Window {
    longest: Duration,
    /// Time spent rendering and sending replies inside the longest gap.
    longest_answering: Duration,
    answers: u64,
    answering: Duration,
}

impl Window {
    fn line(&self, write: bool) -> String {
        format!(
            "sd read-stream: loop_gap image_write={write} max_us={} max_answering_us={} answers={} answering_us={}",
            self.longest.as_micros(),
            self.longest_answering.as_micros(),
            self.answers,
            self.answering.as_micros()
        )
    }
}

pub(super) struct Pauses {
    previous: Instant,
    answers: u64,
    answering: Duration,
    /// Without and with an image write running, since the last report.
    windows: [Window; 2],
}

impl Pauses {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            previous: now,
            answers: 0,
            answering: Duration::ZERO,
            windows: Default::default(),
        }
    }

    /// Render and send (or refuse) one reply in the current pass.
    pub(super) fn answering(&mut self, answer: impl FnOnce()) {
        let started = Instant::now();
        answer();
        self.answered(started.elapsed());
    }

    fn answered(&mut self, took: Duration) {
        self.answers += 1;
        self.answering += took;
    }

    /// Once per pass, before the image writer is started or reaped, so
    /// `writing` is its state throughout the gap that ends here.
    pub(super) fn pass(&mut self, now: Instant, writing: bool) {
        let gap = now.duration_since(self.previous);
        self.previous = now;
        let answers = std::mem::take(&mut self.answers);
        let answering = std::mem::take(&mut self.answering);
        let window = &mut self.windows[usize::from(writing)];
        if gap > window.longest {
            window.longest = gap;
            window.longest_answering = answering;
        }
        window.answers += answers;
        window.answering += answering;
    }

    /// Both figures since the last report, then start again.
    pub(super) fn report(&mut self) -> [String; 2] {
        let [idle, write] = std::mem::take(&mut self.windows);
        [idle.line(false), write.line(true)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_and_answers_are_split_by_image_write_and_reset_by_a_report() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut p = Pauses::new(start);
        p.pass(at(10), false);
        p.answered(Duration::from_millis(30));
        p.pass(at(50), false);
        p.answered(Duration::from_millis(60));
        p.answered(Duration::from_millis(20));
        p.pass(at(150), true);
        p.pass(at(160), true);
        assert_eq!(
            p.report(),
            [
                "sd read-stream: loop_gap image_write=false max_us=40000 max_answering_us=30000 answers=1 answering_us=30000",
                "sd read-stream: loop_gap image_write=true max_us=100000 max_answering_us=80000 answers=2 answering_us=80000",
            ]
        );
        // A gap still open at the report belongs to the next one, in full.
        p.pass(at(400), false);
        let [idle, write] = p.report();
        assert!(idle.contains("max_us=240000 max_answering_us=0 answers=0"));
        assert!(write.contains("max_us=0 "));
    }
}
