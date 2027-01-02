//! Who may read the shared replica, so that its write-ahead log can be emptied,
//! and when the reader must end because something there does not.
//!
//! SQLite starts the log again only when no read uses it. Lanes whose reads
//! overlap never leave such a moment, so they make one when the loop wants it:
//! the long lane begins no other read, and once it has none the short lane does
//! not either. So a `show` never waits for a `ready`, and no read waits longer
//! than [`HOLD`]. Only the loop empties the log, on the thread that also writes
//! it, so the two never meet.
use super::{super::super::stream_projection::Log, held, LANES};
use crate::error::{Result, SdError};
use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

/// The longest that a read waits because the log is emptied.
pub(super) const HOLD: Duration = Duration::from_millis(500);
/// The lane of `ready`.
const LONG: usize = LANES.len() - 1;

#[derive(Default)]
pub(super) struct Turns {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// Since when each lane reads.
    reading: [Option<Instant>; LANES.len()],
    /// The log is to be emptied as soon as nobody reads.
    wanted: bool,
    /// Since when the applier waits for that.
    full: Option<Instant>,
    /// Why a lane cannot read the replica any more.
    lost: Option<String>,
    used: Used,
}

/// What the log took since the last report.
#[derive(Default)]
struct Used {
    most: u64,
    emptied: u64,
    max_full: Duration,
}

/// One read of a lane; its end is the end of the read, however it ends.
pub(super) struct Turn<'a> {
    turns: &'a Turns,
    lane: usize,
}

impl Turns {
    /// Begin a read, and say how long it had to wait if it had to. The limit is
    /// kept here, so it also holds while the loop is busy elsewhere.
    pub(super) fn enter(&self, lane: usize) -> (Turn<'_>, Option<Duration>) {
        let mut state = held(&self.state);
        let since = Instant::now();
        let mut waited = None;
        while state.wanted && (lane == LONG || state.reading[LONG].is_none()) {
            let left = HOLD.saturating_sub(since.elapsed());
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
        state.reading[lane] = Some(Instant::now());
        (Turn { turns: self, lane }, waited)
    }

    /// A lane found that it cannot read the replica: the reader ends.
    pub(super) fn lost(&self, why: String) {
        held(&self.state).lost.get_or_insert(why);
    }

    /// Once per pass of the loop: empty the log if it is large and nobody reads.
    /// An error ends the reader. It is the one rule for the whole replica: what
    /// is busy may be so for a limited time, and everything else may not be.
    pub(super) fn tend(&self, log: &Log) -> Result<()> {
        // No read begins while this is held.
        let mut state = held(&self.state);
        let over = |since: Instant| since.elapsed() >= log.patience;
        let limit = log.patience.as_secs();
        if let Some(why) = &state.lost {
            return Err(SdError::refused(why));
        }
        if state.reading.into_iter().flatten().any(over) {
            return Err(SdError::refused(format!(
                "a read of the replica did not end within {limit} s"
            )));
        }
        state.used.most = state.used.most.max(log.bytes()?);
        state.wanted = log.large()?;
        if state.wanted && state.reading == [None; LANES.len()] && log.empty()? {
            state.wanted = false;
            state.used.emptied += 1;
            self.changed.notify_all();
        }
        if log.full() {
            let since = *state.full.get_or_insert_with(|| {
                eprintln!("sd read-stream: the replica's log is full; the applier waits until it is emptied");
                Instant::now()
            });
            if over(since) {
                return Err(SdError::refused(format!(
                    "the replica's log was full for {limit} s, and something still used it"
                )));
            }
        } else if let Some(since) = state.full.take() {
            let took = since.elapsed();
            state.used.max_full = state.used.max_full.max(took);
            eprintln!(
                "sd read-stream: the replica's log is empty again after {} ms",
                took.as_millis()
            );
        }
        Ok(())
    }

    /// One line on the replica and its log since the last report.
    pub(super) fn report(&self, log: &Log) -> String {
        let used = std::mem::take(&mut held(&self.state).used);
        let text = |n: Option<u64>| n.map_or_else(|| "?".into(), |n| n.to_string());
        format!(
            "sd read-stream: shared_replica pages={} log_bytes={} max_log_bytes={} \
             log_emptied={} max_applier_wait_ms={}",
            text(log.pages()),
            text(log.bytes().ok()),
            used.most,
            used.emptied,
            used.max_full.as_millis()
        )
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        held(&self.turns.state).reading[self.lane] = None;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::super::super::stream_projection::bench_log;
    use super::*;
    use rusqlite::Connection;
    use std::thread;
    const SHORT: usize = 0;
    const ROOM: u64 = 1 << 20;

    /// A database in WAL mode, and its log.
    struct Made {
        _dir: tempfile::TempDir,
        db: Connection,
        log: Log,
    }
    fn made(patience: Duration) -> Made {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("made-up");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE made_up(x);",
        )
        .unwrap();
        let other = Connection::open(&path).unwrap();
        other
            .query_row("SELECT COUNT(*) FROM made_up", [], |_| Ok(()))
            .unwrap();
        bench_log(ROOM, patience);
        let log = Log::open(other, &path).unwrap();
        Made { _dir: dir, db, log }
    }
    impl Made {
        /// Write until the log holds more than `part` quarters of its room.
        fn fill(&self, part: u64) {
            while self.log.bytes().unwrap() <= ROOM / 4 * part {
                let write = "INSERT INTO made_up VALUES (zeroblob(65536))";
                self.db.execute(write, []).unwrap();
            }
        }
    }
    /// Tend until the log is emptied.
    fn emptied(turns: &Turns, log: &Log) {
        let since = Instant::now();
        while log.large().unwrap() {
            assert!(since.elapsed() < Duration::from_secs(20));
            turns.tend(log).unwrap();
            thread::sleep(Duration::from_millis(1));
        }
    }
    const LONG_TIME: Duration = Duration::from_secs(60);

    #[test]
    fn without_a_read_the_log_is_emptied_at_once_and_nobody_waits() {
        let (turns, made) = (Turns::default(), made(LONG_TIME));
        for part in [1, 2, 3] {
            made.fill(part);
            turns.tend(&made.log).unwrap();
            // A small log is left alone.
            assert_eq!(made.log.bytes().unwrap() == 0, part > 1);
            for lane in [SHORT, LONG] {
                assert!(turns.enter(lane).1.is_none());
            }
        }
    }

    #[test]
    fn a_slow_ready_makes_no_short_read_wait() {
        let (turns, made) = (Turns::default(), made(LONG_TIME));
        made.fill(2);
        let (slow, _) = turns.enter(LONG);
        for _ in 0..50 {
            turns.tend(&made.log).unwrap();
            assert!(turns.enter(SHORT).1.is_none());
        }
        assert!(made.log.large().unwrap());
        drop(slow);
        emptied(&turns, &made.log);
        assert!(turns.enter(LONG).1.is_none());
    }

    #[test]
    fn a_read_waits_for_the_other_lane_and_then_goes_on() {
        let (turns, made) = (Turns::default(), made(LONG_TIME));
        made.fill(2);
        let (running, _) = turns.enter(SHORT);
        turns.tend(&made.log).unwrap();
        thread::scope(|s| {
            let next = s.spawn(|| turns.enter(LONG).1.expect("no wait"));
            thread::sleep(Duration::from_millis(30));
            drop(running);
            emptied(&turns, &made.log);
            assert!(next.join().unwrap() < HOLD);
        });
    }

    /// A read that does not end, in either lane: the other lane waits no longer
    /// than the limit, also when nobody tends, and the reader ends.
    #[test]
    fn a_read_that_does_not_end_holds_up_the_other_lane_briefly_and_ends_the_reader() {
        for (stuck, other) in [(SHORT, LONG), (LONG, SHORT)] {
            let (turns, made) = (Turns::default(), made(Duration::from_secs(1)));
            made.fill(2);
            let (_stuck, _) = turns.enter(stuck);
            turns.tend(&made.log).unwrap();
            let since = Instant::now();
            let waited = turns.enter(other).1;
            assert_eq!(waited.is_some(), other == LONG);
            assert!(since.elapsed() < 2 * HOLD);
            thread::sleep(Duration::from_secs(1).saturating_sub(since.elapsed()));
            let e = turns.tend(&made.log).unwrap_err();
            assert!(e.message.contains("did not end within 1 s"), "{e}");
        }
    }

    /// Something that is not a read of a lane keeps the log, such as an image
    /// copy. Reads go on, each after a short wait, and the reader does not wait
    /// without end; when the log is free in time, everything goes on.
    #[test]
    fn a_full_log_that_something_keeps_ends_the_reader_or_is_emptied_in_time() {
        for free in [true, false] {
            let (turns, made) = (Turns::default(), made(Duration::from_secs(1)));
            made.fill(3);
            let path = made.db.path().unwrap();
            let copy = Connection::open(path).unwrap();
            let look = "BEGIN; SELECT COUNT(*) FROM made_up;";
            copy.execute_batch(look).unwrap();
            turns.tend(&made.log).unwrap();
            assert!(made.log.full());
            assert!(turns.enter(SHORT).1.expect("no wait") < 2 * HOLD);
            if free {
                copy.execute_batch("COMMIT").unwrap();
            }
            thread::sleep(Duration::from_secs(1));
            let tended = turns.tend(&made.log);
            assert_eq!(tended.is_ok(), free, "{tended:?}");
            assert_eq!(made.log.full(), !free);
            if let Err(e) = tended {
                assert!(e.message.contains("log was full for 1 s"), "{e}");
            }
        }
    }

    #[test]
    fn a_read_that_panics_gives_its_turn_back() {
        let (turns, made) = (Turns::default(), made(LONG_TIME));
        made.fill(2);
        let ended = thread::scope(|s| {
            s.spawn(|| {
                let _turn = turns.enter(LONG);
                panic!("made to fail");
            })
            .join()
        });
        assert!(ended.is_err());
        turns.tend(&made.log).unwrap();
        assert!(!made.log.large().unwrap());
    }
}
