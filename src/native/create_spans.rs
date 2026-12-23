//! Create-only diagnostics: where a slow `sd create` spends its wall time.
//! Duplicate reads overlap within one wall span. Timing stays in the native
//! layer; the core is never handed a clock. No titles, descriptions, item ids
//! or query text enter the observation, only fixed phase names and millis.
//!
//! The line is printed to stderr when the create (finished or refused) took
//! at least [`SLOW`], except on a successful quiet create. `SEEDS_CREATE_SPANS=1`
//! prints it on every create.
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

/// A create at least this slow reports its phases.
pub(super) const SLOW: Duration = Duration::from_secs(1);

/// The fixed phases, in display order.
pub(super) const PHASES: [&str; 7] = [
    // The dry-run create that validates the request (parent, deps, keys).
    "validate",
    // Wall time from starting the reads through joining them.
    "dupes_group",
    // Duplicate gate: the active-seed snapshot.
    "dupes_active",
    // Duplicate hints: the recently closed snapshot (capped).
    "dupes_closed",
    // Duplicate gate: the resolver (embedding and name match) round trip.
    "dupes_resolve",
    // The create itself: the write, or the second dry run.
    "create",
    // Waiting for the nearest-directive lookup after the create.
    "directive_wait",
];

struct Active {
    started: Instant,
    spent: [Duration; PHASES.len()],
    calls: [u32; PHASES.len()],
    directive: &'static str,
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
    #[cfg(test)]
    static LAST_LINE: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn last_line() -> Option<String> {
    LAST_LINE.with(|slot| slot.take())
}

/// Time `call` as `phase` when a create span is open on this thread; run it
/// untimed otherwise (a bulk create, `sd q`, a re-hint after an edit).
pub(super) fn phase<T>(name: &'static str, call: impl FnOnce() -> T) -> T {
    let slot = PHASES.iter().position(|p| *p == name);
    let open = ACTIVE.with(|a| a.borrow().is_some());
    let (Some(slot), true) = (slot, open) else {
        return call();
    };
    let start = Instant::now();
    let out = call();
    record_slot(slot, start.elapsed());
    out
}

pub(super) fn record(name: &str, took: Duration) {
    if let Some(slot) = PHASES.iter().position(|p| *p == name) {
        record_slot(slot, took);
    }
}

fn record_slot(slot: usize, took: Duration) {
    ACTIVE.with(|a| {
        if let Some(active) = a.borrow_mut().as_mut() {
            active.spent[slot] = active.spent[slot].saturating_add(took);
            active.calls[slot] = active.calls[slot].saturating_add(1);
        }
    });
}

/// How the directive lookup ran: `skip`, `thread` or `inline`.
pub(super) fn directive_mode(mode: &'static str) {
    ACTIVE.with(|a| {
        if let Some(active) = a.borrow_mut().as_mut() {
            active.directive = mode;
        }
    });
}

/// One create's span. Dropping it without [`Span::finish`] reports a failure.
pub(super) struct Span {
    succeeded: bool,
    dry_run: bool,
    always: bool,
}

impl Span {
    pub(super) fn new(dry_run: bool, always: bool) -> Self {
        ACTIVE.with(|a| {
            a.replace(Some(Active {
                started: Instant::now(),
                spent: [Duration::ZERO; PHASES.len()],
                calls: [0; PHASES.len()],
                directive: "skip",
            }))
        });
        Self {
            succeeded: false,
            dry_run,
            always,
        }
    }

    pub(super) fn finish(mut self, quiet: bool) {
        self.succeeded = true;
        if quiet && !self.always {
            ACTIVE.with(|a| a.take());
        }
    }
}

fn line(active: &Active, dry_run: bool, failed: bool) -> (String, Duration) {
    let total = active.started.elapsed();
    let mut fields = String::new();
    let mut measured = Duration::ZERO;
    for (i, name) in PHASES.iter().enumerate() {
        // The group already includes each of its child reads.
        if !matches!(*name, "dupes_active" | "dupes_closed" | "dupes_resolve") {
            measured = measured.saturating_add(active.spent[i]);
        }
        fields.push_str(&format!(
            " {name}_ms={} {name}_calls={}",
            active.spent[i].as_millis(),
            active.calls[i]
        ));
    }
    (
        format!(
            "sd create: create_phase_span{fields} local_ms={} create_total_ms={} directive={} dry_run={dry_run} failed={failed}",
            total.saturating_sub(measured).as_millis(),
            total.as_millis(),
            active.directive,
        ),
        total,
    )
}

impl Drop for Span {
    fn drop(&mut self) {
        let Some(active) = ACTIVE.with(|a| a.take()) else {
            return;
        };
        let failed = !self.succeeded;
        let (line, total) = line(&active, self.dry_run, failed);
        #[cfg(test)]
        LAST_LINE.with(|slot| slot.replace(Some(line.clone())));
        if self.always || total >= SLOW {
            eprintln!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_success_suppresses_automatic_create_diagnostics() {
        Span::new(false, false).finish(true);
        assert!(last_line().is_none());
    }

    #[test]
    fn phases_are_summed_only_inside_a_span() {
        assert_eq!(phase("validate", || 7), 7);
        assert!(last_line().is_none());
        let span = Span::new(true, false);
        phase("dupes_resolve", || {
            std::thread::sleep(Duration::from_millis(5))
        });
        phase("dupes_resolve", || ());
        phase("not_a_phase", || ());
        directive_mode("thread");
        span.finish(false);
        let line = last_line().expect("a finished span records its line");
        assert!(line.starts_with("sd create: create_phase_span "), "{line}");
        assert!(line.contains(" dupes_resolve_calls=2 "), "{line}");
        assert!(line.contains(" validate_ms=0 validate_calls=0 "), "{line}");
        assert!(
            line.contains(" directive=thread dry_run=true failed=false"),
            "{line}"
        );
        let ms: u64 = line
            .split(" dupes_resolve_ms=")
            .nth(1)
            .and_then(|r| r.split(' ').next())
            .and_then(|n| n.parse().ok())
            .expect("dupes_resolve_ms is a number");
        assert!(ms >= 5, "{line}");
        // Closed: later phases are untimed again.
        phase("create", || ());
        assert!(last_line().is_none());
    }

    #[test]
    fn a_dropped_span_reports_failure() {
        {
            let _span = Span::new(false, false);
            phase("create", || ());
        }
        let line = last_line().expect("a dropped span records its line");
        assert!(line.contains(" create_calls=1 "), "{line}");
        assert!(line.ends_with(" dry_run=false failed=true"), "{line}");
    }
}
