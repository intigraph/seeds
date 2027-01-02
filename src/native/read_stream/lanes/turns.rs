//! Who may read the shared replica, so that its write-ahead log can be emptied.
//!
//! SQLite starts the log again only when no read uses it. Lanes whose reads
//! overlap never leave such a moment, so the loop makes one. It closes one lane
//! first, whose next reads wait behind its running one anyway, while the other
//! lane goes on. When that read is done it closes the other lane too, and empties
//! the log once nobody reads. So a read waits for the running read of the OTHER
//! lane, and never longer than [`HOLD`]. If that one takes longer, the lanes
//! change places: the lane that waited goes on, and the slow one stays closed.
use super::{held, LANES};
use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

/// The longest that a read waits because the log is emptied.
pub(super) const HOLD: Duration = Duration::from_millis(500);
/// The lane of `ready`: closed first, so that `show` and `list` never wait for
/// a slow one.
const LONG: usize = LANES.len() - 1;

pub(super) struct Turns {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    reading: [bool; LANES.len()],
    closed: [bool; LANES.len()],
    /// The lane that is closed before the others.
    first: usize,
    /// Since when every lane is closed.
    all: Option<Instant>,
}

/// One read of a lane; its end is the end of the read, however it ends.
pub(super) struct Turn<'a> {
    turns: &'a Turns,
    lane: usize,
}

impl Turns {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(State {
                reading: [false; LANES.len()],
                closed: [false; LANES.len()],
                first: LONG,
                all: None,
            }),
            changed: Condvar::new(),
        }
    }

    /// Begin a read, and say how long it had to wait if it had to. The limit is
    /// kept here, so it also holds while the loop is busy elsewhere; to empty the
    /// log beside a read does nothing.
    pub(super) fn enter(&self, lane: usize) -> (Turn<'_>, Option<Duration>) {
        let mut state = held(&self.state);
        let since = Instant::now();
        let mut waited = None;
        while state.closed[lane] {
            let left = HOLD.saturating_sub(since.elapsed());
            waited = Some(since.elapsed());
            if left.is_zero() {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
            waited = Some(since.elapsed());
        }
        state.reading[lane] = true;
        (Turn { turns: self, lane }, waited)
    }

    /// One step towards a log that nobody reads, and `empty` at that moment.
    /// Called once per pass while the log is too large; never waits for a read.
    /// `empty` says whether it did it.
    pub(super) fn shorten(&self, empty: impl FnOnce() -> bool) -> bool {
        // No read begins while this is held.
        let mut state = held(&self.state);
        if !state.reading.contains(&true) && empty() {
            (state.closed, state.first, state.all) = ([false; LANES.len()], LONG, None);
            self.changed.notify_all();
            return true;
        }
        let first = state.first;
        if let Some(since) = state.all {
            if since.elapsed() >= HOLD {
                state.closed[first] = false;
                state.first = (first + 1) % LANES.len();
                state.all = None;
                self.changed.notify_all();
            }
        } else {
            state.closed[first] = true;
            if !state.reading[first] {
                state.closed = [true; LANES.len()];
                state.all = Some(Instant::now());
            }
        }
        false
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        held(&self.turns.state).reading[self.lane] = false;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::thread;
    const SHORT: usize = 0;

    /// Step until the log is emptied.
    fn emptied(turns: &Turns) -> Duration {
        let since = Instant::now();
        while !turns.shorten(|| true) {
            assert!(since.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(1));
        }
        since.elapsed()
    }

    #[test]
    fn without_a_read_the_log_is_emptied_at_once_and_nobody_waits() {
        let turns = Turns::new();
        assert!(turns.shorten(|| true));
        for lane in [SHORT, LONG] {
            assert!(turns.enter(lane).1.is_none());
        }
    }

    #[test]
    fn a_slow_ready_makes_no_short_read_wait() {
        let turns = Turns::new();
        let (slow, _) = turns.enter(LONG);
        for _ in 0..50 {
            assert!(!turns.shorten(|| unreachable!("a read runs")));
            let (_read, waited) = turns.enter(SHORT);
            assert!(waited.is_none());
        }
        drop(slow);
        emptied(&turns);
        assert!(turns.enter(LONG).1.is_none());
    }

    #[test]
    fn a_read_waits_for_the_other_lane_and_then_goes_on() {
        let turns = Turns::new();
        let (running, _) = turns.enter(SHORT);
        assert!(!turns.shorten(|| unreachable!("a read runs")));
        thread::scope(|s| {
            let next = s.spawn(|| turns.enter(LONG).1.expect("no wait"));
            thread::sleep(Duration::from_millis(30));
            drop(running);
            emptied(&turns);
            assert!(next.join().unwrap() < HOLD);
        });
    }

    /// A read that does not end, in either lane: the other lane waits no longer
    /// than the limit, goes on, and the slow lane stays closed until the log is
    /// emptied after all.
    #[test]
    fn a_read_that_does_not_end_holds_up_the_other_lane_once_and_briefly() {
        let turns = Turns::new();
        let (stuck, _) = turns.enter(SHORT);
        let since = Instant::now();
        while turns.enter(LONG).1.is_none() {
            assert!(!turns.shorten(|| unreachable!("a read runs")));
        }
        // Nobody stepped while it waited: it went on by itself.
        assert!(since.elapsed() >= HOLD && since.elapsed() < 4 * HOLD);
        assert!(!turns.shorten(|| unreachable!("a read runs")));
        for _ in 0..50 {
            assert!(!turns.shorten(|| unreachable!("a read runs")));
            assert!(turns.enter(LONG).1.is_none(), "held up again");
        }
        drop(stuck);
        emptied(&turns);
        assert!(turns.enter(SHORT).1.is_none());
    }

    #[test]
    fn a_log_that_could_not_be_emptied_is_tried_again_and_holds_nobody_for_long() {
        let turns = Turns::new();
        assert!(!turns.shorten(|| false));
        assert!(turns.enter(SHORT).1.expect("no wait") < 4 * HOLD);
        assert!(turns.shorten(|| true));
        assert!(turns.enter(SHORT).1.is_none());
    }

    #[test]
    fn a_read_that_panics_gives_its_turn_back() {
        let turns = Turns::new();
        let ended = thread::scope(|s| {
            s.spawn(|| {
                let _turn = turns.enter(LONG);
                panic!("made to fail");
            })
            .join()
        });
        assert!(ended.is_err());
        assert!(turns.shorten(|| true));
    }
}
