//! List-only diagnostics. Backend time includes query transport/evaluation and
//! response materialization; local time is everything else, including output.
//! No query text, item identities, bodies or credentials enter the observation.
use crate::{
    backend::{Backend, Claims, Ctx, SeedQuery, WriteBatch},
    engine::{ListReq, Page},
    error::{Result, SdError},
    model::Snapshot,
};
mod backend_phases;

pub(super) use backend_phases::observe as observe_backend;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
    time::{Duration, Instant},
};

static LAST: Mutex<[Option<Instant>; 3]> = Mutex::new([None; 3]);

pub(super) struct Span {
    started: Instant,
    backend: Cell<Duration>,
    succeeded: Cell<bool>,
    selection_shapes: Cell<u16>,
    selection_shape_calls: Cell<u64>,
    phases: backend_phases::Capture,
}

impl Span {
    pub(super) fn new() -> Self {
        Self {
            started: Instant::now(),
            backend: Cell::new(Duration::ZERO),
            succeeded: Cell::new(false),
            selection_shapes: Cell::new(0),
            selection_shape_calls: Cell::new(0),
            phases: backend_phases::Capture::new(),
        }
    }

    pub(super) fn backend<'a>(&'a self, inner: &'a dyn Backend) -> Measured<'a> {
        Measured { inner, span: self }
    }

    fn query<T>(&self, call: impl FnOnce() -> Result<T>) -> Result<T> {
        let start = Instant::now();
        let result = call();
        self.backend
            .set(self.backend.get().saturating_add(start.elapsed()));
        result
    }

    pub(super) fn finish(&self) {
        self.succeeded.set(true);
    }

    fn selection_shape(&self, req: &SeedQuery) {
        // Presence bits only: never retain filter values, names or counts.
        let flags = [
            req.statuses.is_some(),
            req.statuses.as_ref().is_some_and(|s| s.contains("open")),
            req.other_statuses,
            req.issue_type.is_some(),
            req.issue_type.as_deref() == Some("task"),
            req.assignee.is_some(),
            !req.labels.is_empty(),
            req.priority.is_some(),
            req.parent.is_some(),
            req.lane.is_some(),
            !req.other_statuses
                && req.statuses.as_ref().is_some_and(|statuses| {
                    !statuses.is_empty()
                        && statuses
                            .iter()
                            .all(|status| crate::vocab::open_family_status(status))
                }),
            req.statuses
                .as_ref()
                .is_some_and(|statuses| statuses.contains("closed")),
        ];
        let mask = flags
            .into_iter()
            .enumerate()
            .fold(0, |mask, (bit, set)| mask | (u16::from(set) << bit));
        self.selection_shapes
            .set(self.selection_shapes.get() | mask);
        self.selection_shape_calls
            .set(self.selection_shape_calls.get().saturating_add(1));
    }

    #[cfg(test)]
    pub(super) fn line(&self) -> String {
        self.line_with(&self.phases.sample())
    }

    fn line_with(&self, sample: &backend_phases::Sample) -> String {
        let total = self.started.elapsed();
        format!(
            "sd read-stream: list_phase_span backend_query_ms={} local_render_ms={} list_total_ms={}{} selection_shape_mask={} selection_shape_calls={} failed={}",
            self.backend.get().as_millis(),
            total.saturating_sub(self.backend.get()).as_millis(),
            total.as_millis(),
            sample.fields(self.backend.get()),
            self.selection_shapes.get(),
            self.selection_shape_calls.get(),
            !self.succeeded.get()
        )
    }
}

struct Observation {
    line: String,
    elapsed: Duration,
    failed: bool,
}
thread_local! {
    static DEFER: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<Option<Observation>> = const { RefCell::new(None) };
    #[cfg(test)]
    static LAST_LINE: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn last_line() -> Option<String> {
    LAST_LINE.with(|slot| slot.take())
}

/// Freshness is decided by the existing outer proof gate, never inner success.
#[derive(Clone, Copy)]
pub(super) enum Freshness {
    NotEvaluated,
    Accepted,
    Refused,
}
impl Freshness {
    fn slot(self) -> usize {
        match self {
            Self::NotEvaluated => 0,
            Self::Accepted => 1,
            Self::Refused => 2,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::NotEvaluated => "not_evaluated",
            Self::Accepted => "accepted",
            Self::Refused => "refused",
        }
    }
}

fn publish(observation: Observation, freshness: Freshness) {
    if !observation.failed
        && !matches!(freshness, Freshness::Refused)
        && observation.elapsed < Duration::from_secs(1)
    {
        return;
    }
    let line = format!(
        "{} freshness_outcome={}",
        observation.line,
        freshness.label()
    );
    #[cfg(test)]
    LAST_LINE.with(|slot| slot.replace(Some(line.clone())));
    let now = Instant::now();
    // One line per fixed outer outcome/minute, nonblocking and diagnostic
    // only. A preceding accepted slow read must not hide a refused query shape.
    if let Ok(mut last) = LAST.try_lock() {
        if admitted(&mut last[freshness.slot()], now) {
            eprintln!("{line}");
        }
    }
}

fn admitted(last: &mut Option<Instant>, now: Instant) -> bool {
    if last
        .is_some_and(|previous| now.saturating_duration_since(previous) < Duration::from_secs(60))
    {
        return false;
    }
    *last = Some(now);
    true
}

/// Holds the inner observation until the SAME request's outer proof is decided.
/// An early exit cannot leave a stale sample for another request/thread.
pub(super) struct ReaderCapture {
    previous: bool,
    pending: Option<Observation>,
}
impl ReaderCapture {
    pub(super) fn new() -> Self {
        Self {
            previous: DEFER.with(|value| value.replace(true)),
            pending: PENDING.with(|slot| slot.replace(None)),
        }
    }
    #[cfg(test)]
    pub(super) fn line(&self) -> Option<String> {
        PENDING.with(|slot| slot.borrow().as_ref().map(|o| o.line.clone()))
    }

    pub(super) fn finish(self, freshness: Freshness, wait_ms: u64, render_ms: u64) {
        if let Some(mut observation) = PENDING.with(|slot| slot.take()) {
            observation.line.push_str(&format!(
                " reader_wait_ms={wait_ms} reader_render_ms={render_ms} reader_remainder_ms={}",
                u128::from(render_ms).saturating_sub(observation.elapsed.as_millis())
            ));
            publish(observation, freshness);
        }
    }
}
impl Drop for ReaderCapture {
    fn drop(&mut self) {
        DEFER.with(|value| value.set(self.previous));
        PENDING.with(|slot| {
            slot.replace(self.pending.take());
        });
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        let sample = self.phases.finish();
        let observation = Observation {
            line: self.line_with(&sample),
            elapsed: self.started.elapsed(),
            failed: !self.succeeded.get(),
        };
        if DEFER.with(Cell::get) {
            PENDING.with(|slot| {
                slot.replace(Some(observation));
            });
        } else {
            publish(observation, Freshness::NotEvaluated);
        }
    }
}

/// Private to the list branch. Forward the exact indexed and historical paths;
/// never replace an override with a trait default or repeat a backend read.
pub(super) struct Measured<'a> {
    inner: &'a dyn Backend,
    span: &'a Span,
}
impl Backend for Measured<'_> {
    fn scoped_reads(&self) -> bool {
        self.inner.scoped_reads()
    }
    fn read_pin(&self) -> Option<u64> {
        self.inner.read_pin()
    }
    fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        self.span.query(|| self.inner.snapshot(at))
    }
    fn list_page(&self, req: &ListReq) -> Result<Option<Page>> {
        self.span.query(|| self.inner.list_page(req))
    }
    fn snapshot_where(&self, req: &SeedQuery) -> Result<Snapshot> {
        self.span.selection_shape(req);
        self.span.query(|| self.inner.snapshot_where(req))
    }
    fn snapshot_seeds(&self, ids: &[String]) -> Result<Snapshot> {
        self.span.query(|| self.inner.snapshot_seeds(ids))
    }
    fn dependent_counts(&self, ids: &[String]) -> Result<Option<BTreeMap<String, usize>>> {
        self.span.query(|| self.inner.dependent_counts(ids))
    }
    fn snapshot_dependents(&self, ids: &[String]) -> Result<Snapshot> {
        self.span.query(|| self.inner.snapshot_dependents(ids))
    }
    fn haul_member_edges(&self, hauls: &[String]) -> Result<BTreeSet<(String, String)>> {
        self.span.query(|| self.inner.haul_member_edges(hauls))
    }
    fn hidden_kind_count(&self, req: &crate::engine::HiddenKindReq) -> Result<Option<usize>> {
        self.span.query(|| self.inner.hidden_kind_count(req))
    }
    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
        self.span.query(|| self.inner.ready_ids(at))
    }
    fn claims_of(&self, id: &str) -> Result<Vec<(u64, Claims)>> {
        self.span.query(|| self.inner.claims_of(id))
    }
    fn commit(&mut self, _: &WriteBatch, _: &Ctx) -> Result<u64> {
        Err(SdError::refused("list diagnostics cannot write"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture;
    impl Backend for Fixture {
        fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
            std::thread::sleep(Duration::from_millis(25));
            Ok(Snapshot {
                tx: at.unwrap_or(7),
                ..Snapshot::default()
            })
        }
        fn ready_ids(&self, _: Option<u64>) -> Result<Vec<String>> {
            Ok(vec![])
        }
        fn claims_of(&self, _: &str) -> Result<Vec<(u64, Claims)>> {
            Ok(vec![])
        }
        fn commit(&mut self, _: &WriteBatch, _: &Ctx) -> Result<u64> {
            unreachable!()
        }
    }

    #[test]
    fn adapter_preserves_pinned_read_and_separates_output_delay() {
        let span = Span::new();
        let measured = span.backend(&Fixture);
        assert_eq!(measured.snapshot(Some(42)).unwrap().tx, 42);
        let backend = span.backend.get();
        std::thread::sleep(Duration::from_millis(25));
        span.finish();
        assert_eq!(span.backend.get(), backend);
        let line = span.line();
        assert!(field(&line, "backend_query_ms=") >= 25);
        assert!(field(&line, "local_render_ms=") >= 25);
        assert!(line.ends_with("failed=false"));
        assert!(!measured.scoped_reads());
    }

    #[test]
    fn accepted_slow_read_cannot_mask_first_refused_shape() {
        let now = Instant::now();
        let mut last = [None; 3];
        assert!(admitted(&mut last[Freshness::Accepted.slot()], now));
        assert!(admitted(&mut last[Freshness::Refused.slot()], now));
        assert!(admitted(&mut last[Freshness::NotEvaluated.slot()], now));
        for outcome in [
            Freshness::Accepted,
            Freshness::Refused,
            Freshness::NotEvaluated,
        ] {
            assert!(!admitted(
                &mut last[outcome.slot()],
                now + Duration::from_secs(59)
            ));
            assert!(admitted(
                &mut last[outcome.slot()],
                now + Duration::from_secs(60)
            ));
        }
    }

    fn field(line: &str, key: &str) -> u128 {
        line.split_whitespace()
            .find_map(|part| part.strip_prefix(key))
            .unwrap()
            .parse()
            .unwrap()
    }

    #[test]
    fn backend_delay_is_not_local_render_time() {
        let span = Span::new();
        let result = span.query(|| {
            std::thread::sleep(Duration::from_millis(25));
            Ok(17)
        });
        assert_eq!(result.unwrap(), 17);
        span.finish();
        let line = span.line();
        assert!(field(&line, "backend_query_ms=") >= 25);
        assert!(field(&line, "local_render_ms=") < field(&line, "backend_query_ms="));
    }

    #[test]
    fn local_delay_is_not_backend_time_and_errors_are_preserved() {
        let span = Span::new();
        std::thread::sleep(Duration::from_millis(25));
        let result: Result<()> = span.query(|| Err(SdError::refused("fixture")));
        assert!(result.is_err());
        let line = span.line();
        assert!(field(&line, "local_render_ms=") >= 25);
        assert!(field(&line, "backend_query_ms=") < 25);
        assert!(line.ends_with("failed=true"));
        assert!(!line.contains("fixture"));
    }
}

#[cfg(test)]
mod phase_tests {
    use super::*;
    use crate::{
        backend::Ctx,
        engine,
        quipu_backend::{QuipuBackend, ReadPhase},
    };

    #[test]
    fn selection_shapes_preserve_results_without_logging_filter_values() {
        let backend = QuipuBackend::in_memory("urn:test:shape-board").unwrap();
        let span = Span::new();
        for owner in ["private-owner-one", "private-owner-two"] {
            let query = SeedQuery {
                assignee: Some(owner.into()),
                statuses: Some(["closed".into()].into()),
                labels: ["private-label".into()].into(),
                ..Default::default()
            };
            let expected = backend.snapshot_where(&query).unwrap();
            let actual = span.backend(&backend).snapshot_where(&query).unwrap();
            assert_eq!(expected.seeds, actual.seeds);
        }
        let line = span.line();
        assert_eq!(
            field(&line, "selection_shape_mask="),
            1 | 32 | 64 | (1 << 11)
        );
        assert_eq!(field(&line, "selection_shape_calls="), 2);
        assert!(!line.contains("private-"));
        assert!(!line.contains("closed"));
        let other = Span::new();
        assert_eq!(field(&other.line(), "selection_shape_mask="), 0);
        assert_eq!(field(&other.line(), "selection_shape_calls="), 0);
    }

    #[test]
    fn status_shape_categories_distinguish_active_closed_and_other_without_values() {
        for (statuses, other_statuses, active, closed) in [
            (vec![], false, false, false),
            (vec!["in_progress", "blocked"], false, true, false),
            (vec!["open", "closed"], false, false, true),
            (vec!["deferred"], true, false, false),
            (vec!["private-status"], false, false, false),
        ] {
            let span = Span::new();
            span.selection_shape(&SeedQuery {
                statuses: Some(statuses.into_iter().map(String::from).collect()),
                other_statuses,
                ..Default::default()
            });
            let line = span.line();
            let mask = field(&line, "selection_shape_mask=");
            assert_eq!(mask & (1 << 10) != 0, active);
            assert_eq!(mask & (1 << 11) != 0, closed);
            assert!(!line.contains("private-"));
        }
    }

    #[test]
    fn actual_embedded_seams_preserve_synthetic_results() {
        let mut backend = QuipuBackend::in_memory("urn:test:phase-board").unwrap();
        let ctx = Ctx {
            now: "2026-01-01T00:00:00Z".into(),
            actor: "fixture".into(),
            prefix: "sd".into(),
            claims: Claims::default(),
        };
        engine::create(
            &mut backend,
            &ctx,
            &engine::CreateReq {
                title: "synthetic".into(),
                ..Default::default()
            },
        )
        .unwrap();
        // A hidden kind, so the list footer's count reads facts.
        engine::create(
            &mut backend,
            &ctx,
            &engine::CreateReq {
                title: "synthetic".into(),
                issue_type: Some("ops".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let req = ListReq::default();
        let plain = engine::list(&backend, &req, None).unwrap();
        let hidden = engine::HiddenKindReq::List(req.clone());
        let plain_hidden = engine::hidden_kind_count(&backend, &hidden, None).unwrap();
        assert_eq!(plain_hidden, 1);
        backend.set_read_observer(Some(observe_backend));
        let span = Span::new();
        let measured = span.backend(&backend);
        let observed = engine::list(&measured, &req, None).unwrap();
        assert_eq!(
            crate::output::list_json(&plain),
            crate::output::list_json(&observed)
        );
        // Two status selections and two dependent reads precede the footer.
        assert_eq!(field(&span.line(), "selection_query_calls="), 4);
        // The footer count is backend time of the same span: its fact reads
        // must not exceed the backend window (phase_accounting_valid=false).
        assert_eq!(
            engine::hidden_kind_count(&measured, &hidden, None).unwrap(),
            plain_hidden
        );
        let line = span.line();
        // One combined kind selection per graph adds two measured reads.
        assert_eq!(field(&line, "selection_query_calls="), 6);
        assert!(field(&line, "facts_read_calls=") > 0);
        assert!(field(&line, "facts_decode_calls=") > 0);
        assert!(field(&line, "snapshot_build_calls=") > 0);
        assert!(line.contains("phase_accounting_valid=true"));
        assert!(!line.contains("synthetic"));
    }

    #[test]
    fn error_and_uncovered_time_are_not_misattributed_to_known_phases() {
        let span = Span::new();
        let error: Result<()> = span.query(|| {
            observe_backend(ReadPhase::SelectionQuery, true);
            std::thread::sleep(Duration::from_millis(15));
            observe_backend(ReadPhase::SelectionQuery, false);
            // No known phase covers this synthetic delay: it MUST be remainder.
            std::thread::sleep(Duration::from_millis(15));
            Err(SdError::refused("synthetic-private-error"))
        });
        assert!(error
            .unwrap_err()
            .message
            .contains("synthetic-private-error"));
        let line = span.line();
        assert!(field(&line, "selection_query_ms=") >= 15);
        assert!(field(&line, "backend_remainder_ms=") >= 15);
        assert!(line.ends_with("failed=true"));
        assert!(!line.contains("synthetic-private-error"));
    }

    #[test]
    fn outcomes_are_request_local_and_early_exit_clears_pending_sample() {
        {
            let _capture = ReaderCapture::new();
            let span = Span::new();
            span.finish();
            drop(span);
            // Dropping without a decision must discard this inner success.
        }
        assert!(PENDING.with(|slot| slot.borrow().is_none()));
        let capture = ReaderCapture::new();
        let span = Span::new();
        std::thread::sleep(Duration::from_millis(2));
        // Inner failure; outer freshness was not evaluated.
        drop(span);
        capture.finish(Freshness::NotEvaluated, 7, 10);
        let line = last_line().unwrap();
        assert!(line.contains("failed=true"));
        assert!(line.contains("freshness_outcome=not_evaluated"));
        assert!(line.contains("reader_wait_ms=7"));
        assert!(PENDING.with(|slot| slot.borrow().is_none()));
    }

    #[test]
    fn synthetic_success_reports_accepted_only_after_outer_decision() {
        let capture = ReaderCapture::new();
        let span = Span::new();
        span.finish();
        drop(span);
        // Synthetic elapsed input exercises the slow-success emission arm
        // without a real one-second wait or production request.
        PENDING.with(|slot| slot.borrow_mut().as_mut().unwrap().elapsed = Duration::from_secs(1));
        capture.finish(Freshness::Accepted, 20, 1005);
        let line = last_line().unwrap();
        assert!(line.contains("failed=false"));
        assert!(line.contains("freshness_outcome=accepted"));
        assert!(line.contains("reader_wait_ms=20"));
    }

    #[test]
    fn process_limiter_does_not_emit_more_than_once_per_minute() {
        let now = Instant::now();
        let mut last = None;
        assert!(admitted(&mut last, now));
        assert!(!admitted(&mut last, now + Duration::from_secs(59)));
        assert!(admitted(&mut last, now + Duration::from_secs(60)));
        assert!(!admitted(&mut last, now + Duration::from_secs(61)));
    }

    #[test]
    fn accepted_slow_read_cannot_mask_first_refused_shape() {
        let now = Instant::now();
        let mut last = [None; 3];
        assert!(admitted(&mut last[Freshness::Accepted.slot()], now));
        assert!(admitted(&mut last[Freshness::Refused.slot()], now));
        assert!(admitted(&mut last[Freshness::NotEvaluated.slot()], now));
        for outcome in [
            Freshness::Accepted,
            Freshness::Refused,
            Freshness::NotEvaluated,
        ] {
            assert!(!admitted(
                &mut last[outcome.slot()],
                now + Duration::from_secs(59)
            ));
            assert!(admitted(
                &mut last[outcome.slot()],
                now + Duration::from_secs(60)
            ));
        }
    }

    fn field(line: &str, key: &str) -> u128 {
        line.split_whitespace()
            .find_map(|part| part.strip_prefix(key))
            .unwrap()
            .parse()
            .unwrap()
    }
}
