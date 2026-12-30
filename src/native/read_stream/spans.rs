//! Metadata-only phase observations; no wire changes and no freshness decisions.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[cfg(test)]
thread_local! {
    static LAST_EMITTED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn emit(line: &str) {
    #[cfg(test)]
    LAST_EMITTED.with(|last| *last.borrow_mut() = Some(line.to_owned()));
    eprintln!("{line}");
}

#[cfg(test)]
pub(super) fn last_emitted() -> Option<String> {
    LAST_EMITTED.with(|last| last.borrow_mut().take())
}

const EVERY_MS: u64 = 60_000;
const SLOW_MS: u64 = 1_000;
const CATEGORIES: [&str; 6] = [
    "list",
    "ready",
    "show",
    "blocked",
    "read-stream-query",
    "other",
];

pub(super) fn category(command: &str) -> usize {
    CATEGORIES
        .iter()
        .position(|value| *value == command)
        .unwrap_or(5)
}

pub(super) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[derive(Default)]
pub(super) struct Reader {
    last: [Option<u64>; 6],
    suppressed: [u64; 6],
}

impl Reader {
    fn observe(
        &mut self,
        now: u64,
        category: usize,
        phases: [u64; 3],
        failed: bool,
    ) -> Option<String> {
        if !failed && phases.iter().copied().fold(0u64, u64::saturating_add) < SLOW_MS {
            return None;
        }
        if self.last[category].is_some_and(|last| now.saturating_sub(last) < EVERY_MS) {
            self.suppressed[category] = self.suppressed[category].saturating_add(1);
            return None;
        }
        self.last[category] = Some(now);
        let suppressed = std::mem::take(&mut self.suppressed[category]);
        Some(format!("sd read-stream: phase_span side=reader category={} accept_to_render_ms={} render_ms={} send_ms={} failed={} suppressed={}", CATEGORIES[category], phases[0], phases[1], phases[2], failed, suppressed))
    }

    #[cfg(test)]
    pub(super) fn emitted(&self, category: usize) -> bool {
        self.last[category].is_some()
    }

    pub(super) fn report(
        &mut self,
        now: u64,
        category: usize,
        accept: u64,
        render: u64,
        send: u64,
        failed: bool,
    ) {
        if let Some(line) = self.observe(now, category, [accept, render, send], failed) {
            emit(&line);
        }
    }
}

static CLIENT_LIMIT: Mutex<Reader> = Mutex::new(Reader {
    last: [None; 6],
    suppressed: [0; 6],
});
static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Drop also observes early connect/send/receive failures without logging their text.
pub(super) struct Client {
    started: Instant,
    category: usize,
    connected: Option<u64>,
    replied: Option<u64>,
    succeeded: bool,
}
impl Client {
    pub(super) fn new(command: &str, started: Instant) -> Self {
        Self {
            started,
            category: category(command),
            connected: None,
            replied: None,
            succeeded: false,
        }
    }
    pub(super) fn connected(&mut self) {
        self.connected = Some(millis(self.started.elapsed()));
    }
    pub(super) fn replied(&mut self) {
        self.replied = Some(millis(self.started.elapsed()));
    }
    pub(super) fn succeeded(&mut self) {
        self.succeeded = true;
    }
    fn line(&self, elapsed: u64) -> String {
        format!("sd read-stream: phase_span side=client category={} connect_ms={} connect_to_reply_ms={} observed_ms={} failed={}", CATEGORIES[self.category], self.connected.map_or_else(|| "unknown".into(), |v| v.to_string()), self.replied.map_or_else(|| "unknown".into(), |v| v.to_string()), elapsed, !self.succeeded)
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let elapsed = millis(self.started.elapsed());
        if self.succeeded && elapsed < SLOW_MS {
            return;
        }
        // At most one line per category/minute in this process. A one-shot CLI
        // emits at most one line. No shared file, new daemon or retry is needed.
        if let Ok(mut limiter) = CLIENT_LIMIT.try_lock() {
            let now = millis(ORIGIN.get_or_init(Instant::now).elapsed());
            if limiter
                .observe(now, self.category, [elapsed, 0, 0], !self.succeeded)
                .is_some()
            {
                emit(&self.line(elapsed));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reader_slow_and_refused_spans_are_bounded_and_metadata_only() {
        let mut reader = Reader::default();
        assert!(reader
            .observe(0, category("list"), [0, 1, 0], false)
            .is_none());
        let line = reader
            .observe(
                1,
                category("private-item\nBearer secret"),
                [7, 5001, 3],
                true,
            )
            .unwrap();
        assert!(line
            .contains("category=other accept_to_render_ms=7 render_ms=5001 send_ms=3 failed=true"));
        assert!(!line.contains("secret"));
        assert!(line.len() < 300);
        for now in 2..60_001 {
            assert!(reader.observe(now, 5, [0, 5001, 0], true).is_none());
        }
        assert!(reader
            .observe(60_001, 5, [0, 5001, 0], true)
            .unwrap()
            .contains("suppressed=59999"));
        assert!(reader
            .observe(2, category("show"), [1000, 0, 0], false)
            .is_some());
    }
    #[test]
    fn reader_compares_the_sum_of_split_phases_with_the_slow_threshold() {
        let ready = category("ready");
        // No single phase is slow; only the sum reaches the threshold.
        for (below, at) in [
            ([332, 333, 334], [333, 333, 334]),
            ([332, 333, 334], [332, 334, 334]),
            ([332, 333, 334], [332, 333, 335]),
        ] {
            assert_eq!(below.iter().sum::<u64>(), SLOW_MS - 1);
            assert_eq!(at.iter().sum::<u64>(), SLOW_MS);
            let mut reader = Reader::default();
            assert_eq!(reader.observe(0, ready, below, false), None);
            assert!(!reader.emitted(ready));
            // The prompt success neither starts the window nor counts as suppressed.
            assert_eq!(
                reader.observe(1, ready, at, false),
                Some(format!(
                    "sd read-stream: phase_span side=reader category=ready accept_to_render_ms={} render_ms={} send_ms={} failed=false suppressed=0",
                    at[0], at[1], at[2]
                ))
            );
        }
    }
    #[test]
    fn reader_reports_a_short_ready_failure_after_a_prompt_success() {
        let ready = category("ready");
        let mut reader = Reader::default();
        assert_eq!(reader.observe(0, ready, [332, 333, 334], false), None);
        // The whole line is pinned, so it can carry no field beyond this metadata.
        assert_eq!(
            reader.observe(1, ready, [1, 2, 3], true).as_deref(),
            Some("sd read-stream: phase_span side=reader category=ready accept_to_render_ms=1 render_ms=2 send_ms=3 failed=true suppressed=0")
        );
    }
    #[test]
    fn reader_list_span_does_not_suppress_a_simultaneous_ready_span() {
        let (list, ready) = (category("list"), category("ready"));
        let mut reader = Reader::default();
        assert_eq!(
            reader.observe(7, list, [400, 500, 600], false).as_deref(),
            Some("sd read-stream: phase_span side=reader category=list accept_to_render_ms=400 render_ms=500 send_ms=600 failed=false suppressed=0")
        );
        // A second list span is inside the list window; ready keeps its own.
        assert_eq!(reader.observe(7, list, [400, 500, 600], false), None);
        assert_eq!(
            reader.observe(7, ready, [333, 333, 334], false).as_deref(),
            Some("sd read-stream: phase_span side=reader category=ready accept_to_render_ms=333 render_ms=333 send_ms=334 failed=false suppressed=0")
        );
    }
    #[test]
    fn client_reports_complete_and_incomplete_round_trips_without_arguments() {
        let mut span = Client::new("read-stream-query", Instant::now());
        span.connected = Some(2);
        span.replied = Some(5886);
        let line = span.line(5887);
        assert!(line.contains("connect_ms=2 connect_to_reply_ms=5886 observed_ms=5887 failed=true"));
        assert!(line.len() < 300);
        span.succeeded();
        assert!(span.line(5887).contains("failed=false"));
        let mut early = Client::new("secret query", Instant::now());
        assert!(early
            .line(1)
            .contains("category=other connect_ms=unknown connect_to_reply_ms=unknown"));
        // Avoid emitting from these formatting-only fixtures.
        early.succeeded();
    }
}
