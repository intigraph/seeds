//! List-only diagnostics. Backend time includes query transport/evaluation and
//! response materialization; local time is everything else, including output.
//! No query text, item identities, bodies or credentials enter the observation.
use crate::{
    backend::{Backend, Claims, Ctx, SeedQuery, WriteBatch},
    engine::{ListReq, Page},
    error::{Result, SdError},
    model::Snapshot,
};
use std::{
    cell::Cell,
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

static LAST: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) struct Span {
    started: Instant,
    backend: Cell<Duration>,
    succeeded: Cell<bool>,
}

impl Span {
    pub(super) fn new() -> Self {
        Self {
            started: Instant::now(),
            backend: Cell::new(Duration::ZERO),
            succeeded: Cell::new(false),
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

    fn line(&self) -> String {
        let total = self.started.elapsed();
        format!(
            "sd read-stream: list_phase_span backend_query_ms={} local_render_ms={} failed={}",
            self.backend.get().as_millis(),
            total.saturating_sub(self.backend.get()).as_millis(),
            !self.succeeded.get()
        )
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if self.succeeded.get() && self.started.elapsed() < Duration::from_secs(1) {
            return;
        }
        let now = Instant::now();
        // A poisoned diagnostic lock cannot fail or alter a read.
        if let Ok(mut last) = LAST.lock() {
            if last.is_some_and(|previous| now.duration_since(previous) < Duration::from_secs(60)) {
                return;
            }
            *last = Some(now);
            eprintln!("{}", self.line());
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
    fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        self.span.query(|| self.inner.snapshot(at))
    }
    fn list_page(&self, req: &ListReq) -> Result<Option<Page>> {
        self.span.query(|| self.inner.list_page(req))
    }
    fn snapshot_where(&self, req: &SeedQuery) -> Result<Snapshot> {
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
    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
        self.inner.ready_ids(at)
    }
    fn claims_of(&self, id: &str) -> Result<Vec<(u64, Claims)>> {
        self.inner.claims_of(id)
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
