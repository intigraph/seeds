//! Threads that render reads, so that no render holds up the loop that applies
//! frames, and a slow `ready` holds up neither `show` nor `list`.
//!
//! Each lane owns one [`BoardView`]: a read-only connection of its own to the
//! shared replica. The loop keeps the only writer, the applier and the clock
//! of every proof. After each pass it posts what the applier has proven; a
//! lane takes that proof first and opens its committed state after. So the
//! state holds everything the proof covers, and the bound of the proof, plus
//! the time since, bounds the age of the answer. The view itself proves that
//! the answer is one state and names it (`stream_projection/view.rs`).
//!
//! Short reads (`show`, `list`) have one lane. `ready`, `blocked` and the
//! projection queries have the other and wait for one another, as before.
//!
//! When the replica's write-ahead log gets too large, the lanes stop reading for
//! a moment so that it can be emptied (`turns.rs`). A read takes its proof before
//! that wait, and its state after: the wait counts as part of the answer.
//!
//! What fails ends the reader, and [`Lanes::tend`] is where it finds out.
use super::super::stream_projection::{database_failed, BoardView, Log, Standing};
use super::*;
use crate::{projection::AppliedProgress, quipu_backend::QuipuBackend};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
};

mod turns;

/// Reads one lane holds at most; past this a read is refused at once.
const MAX_WAITING: usize = 64;
/// A wait up to this long is the hand-over to the lane and not reported as
/// one: such a reply keeps the shape that older clients decode.
const HANDOFF_MS: u64 = 20;
const LANES: [&str; super::super::stream_projection::VIEWS] = ["short", "long"];

fn lane_of(command: &str) -> usize {
    usize::from(!matches!(command, "show" | "list"))
}

/// What the loop last knew, for every lane.
#[derive(Clone)]
struct Posted {
    standing: Standing,
    /// The loop's last look at both clocks: a lane that starts on this proof
    /// sees a suspend or a clock change since then.
    sampled: (Duration, SystemTime),
    /// The sent and received times of the latest proof, for the histograms.
    proof: Option<(u64, u64)>,
    connected: bool,
    /// Counts what withdraws a proof from a render that already runs.
    voids: u64,
}

struct Shared {
    posted: Mutex<Posted>,
    changed: Condvar,
    turns: turns::Turns,
    /// The reader ends: no lane renders another read.
    ending: AtomicBool,
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    /// The newest proof, as soon as it leaves a read its headroom. At the
    /// deadline, or when no proof can come, whatever there is: the read is
    /// then answered or refused under the freshness limit as it stands.
    fn proof_for(&self, origin: Instant, deadline: u64) -> Posted {
        let mut posted = held(&self.posted);
        loop {
            let now = spans::millis(origin.elapsed());
            let fresh = posted
                .standing
                .proven
                .as_ref()
                .is_ok_and(|sent| now.saturating_sub(*sent) + READ_HEADROOM_MS <= MAX_FRESH_MS);
            let ending = self.ending.load(Ordering::Acquire);
            if fresh || ending || !posted.connected || now >= deadline {
                return posted.clone();
            }
            let wait = Duration::from_millis((deadline - now).min(100));
            posted = self
                .changed
                .wait_timeout(posted, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// One accepted read on its way to a lane.
pub(super) struct Job {
    pub stream: UnixStream,
    pub request: Request,
    /// When it was accepted.
    pub since: u64,
    /// How long it may wait for a fresh proof.
    pub park_ms: u64,
    /// It already waited for one.
    pub parked: bool,
}

#[derive(Default)]
struct Stats {
    answers: u64,
    max_wait_ms: u64,
    max_answer_ms: u64,
    /// How long reads waited, in ms, because the log was emptied.
    log_waits: Vec<u64>,
}

struct Lane {
    jobs: Option<mpsc::SyncSender<Job>>,
    worker: Option<thread::JoinHandle<()>>,
    stats: Arc<Mutex<Stats>>,
}

pub(super) struct Lanes {
    shared: Arc<Shared>,
    lanes: Vec<Lane>,
    ended: bool,
    voids: u64,
}

impl Lanes {
    /// Start one lane for each view, or none when the replica is not shared.
    pub(super) fn start(
        views: Vec<BoardView>,
        c: &Config,
        cfg: &Resolved,
        clock: &Clock,
        refusals: &Arc<Mutex<refusals::Refusals>>,
    ) -> Result<Option<Self>> {
        if views.len() != LANES.len() {
            return Ok(None);
        }
        let shared = Arc::new(Shared {
            posted: Mutex::new(Posted {
                standing: Standing {
                    proven: Err("replica bounded freshness is UNKNOWN".into()),
                    source_tx: None,
                    last_frame: None,
                },
                sampled: clock.last,
                proof: None,
                connected: true,
                voids: 0,
            }),
            changed: Condvar::new(),
            turns: turns::Turns::default(),
            ending: AtomicBool::new(false),
        });
        let mut lanes = Vec::new();
        for (lane, (name, view)) in LANES.into_iter().zip(views).enumerate() {
            let (jobs, work) = mpsc::sync_channel::<Job>(MAX_WAITING);
            let stats = Arc::new(Mutex::new(Stats::default()));
            let worker = Worker {
                lane,
                view,
                shared: shared.clone(),
                c: c.clone(),
                cfg: cfg.clone(),
                origin: clock.origin,
                refusals: refusals.clone(),
                stats: stats.clone(),
            };
            let worker = thread::Builder::new()
                .name(format!("render-{name}"))
                .spawn(move || {
                    let mut worker = worker;
                    while let Ok(job) = work.recv() {
                        if worker.shared.ending.load(Ordering::Acquire) {
                            worker.turn_away(job);
                        } else {
                            worker.answer(job);
                        }
                    }
                })
                .map_err(|e| unknown(&format!("a render thread did not start: {e}")))?;
            lanes.push(Lane {
                jobs: Some(jobs),
                worker: Some(worker),
                stats,
            });
        }
        Ok(Some(Self {
            shared,
            lanes,
            ended: false,
            voids: 0,
        }))
    }

    /// A clock discontinuity: no render that runs now may still answer.
    pub(super) fn void(&mut self) {
        self.voids += 1;
        let mut posted = held(&self.shared.posted);
        posted.voids = self.voids;
        posted.standing.proven = Err("replica bounded freshness is UNKNOWN".into());
    }

    /// Tell the lanes what the applier has proven. Once per pass, after the
    /// pass applied its frames: a state opened later holds all of them.
    pub(super) fn post(
        &mut self,
        board: &StreamBoard,
        clock: &Clock,
        now: u64,
        connected: bool,
        proof: Option<(u64, u64)>,
    ) {
        // The source moved, or ended this replica's log: that also counts for
        // a render that started before the loop knew.
        // A replica that lost a write answers nothing either.
        let ended = board.moved().is_some()
            || board.lineage_ended()
            || board.needs_restart()
            || board.broken().is_some();
        self.voids += u64::from(ended && !self.ended);
        self.ended = ended;
        *held(&self.shared.posted) = Posted {
            standing: board.standing(now),
            sampled: clock.last,
            proof,
            connected: connected && !ended,
            voids: self.voids,
        };
        self.shared.changed.notify_all();
    }

    /// Hand a read to its lane. A full lane refuses it at once, and so does one
    /// whose thread died: the next [`Self::tend`] finds that.
    pub(super) fn give(&self, job: Job, now: u64, refusals: &Mutex<refusals::Refusals>) {
        let lane = &self.lanes[lane_of(&job.request.command)];
        let Some(jobs) = &lane.jobs else {
            return;
        };
        let (job, message) = match jobs.try_send(job) {
            Ok(()) => return,
            Err(mpsc::TrySendError::Full(job)) => {
                let message = format!("{MAX_WAITING} reads wait in front of this one");
                (job, message)
            }
            Err(mpsc::TrySendError::Disconnected(job)) => {
                (job, "the replica's render thread stopped".into())
            }
        };
        let reason = held(refusals).report(now, &message);
        refuse(job.stream, &job.request, reason);
    }

    /// Once per pass: empty the log if it is large, and find what must end the
    /// reader. A lane without its thread would leave its reads waiting for nothing.
    pub(super) fn tend(&self, log: &Log) -> Result<()> {
        if self
            .lanes
            .iter()
            .any(|l| l.worker.as_ref().is_none_or(|w| w.is_finished()))
        {
            return Err(SdError::refused("the replica's render thread stopped"));
        }
        self.shared.turns.tend(log)
    }

    /// One line for each lane and one for the replica since the last report, then
    /// start again.
    pub(super) fn report(&self, log: &Log) -> Vec<String> {
        let replica = self.shared.turns.report(log);
        LANES
            .iter()
            .zip(&self.lanes)
            .map(|(name, lane)| {
                let mut s = std::mem::take(&mut *held(&lane.stats));
                s.log_waits.sort_unstable();
                let waits = &s.log_waits;
                format!(
                    "sd read-stream: render_lane={name} answers={} max_wait_ms={} \
                     max_answer_ms={} log_waits={} median_log_wait_ms={} max_log_wait_ms={}",
                    s.answers,
                    s.max_wait_ms,
                    s.max_answer_ms,
                    waits.len(),
                    waits.get(waits.len() / 2).unwrap_or(&0),
                    waits.last().unwrap_or(&0)
                )
            })
            .chain([replica])
            .collect()
    }
}

/// Ends every lane after the read it has, so that no answer comes from a
/// reader that gave up its socket. The reads behind that one are refused at once
/// and not rendered. A read that still runs after [`MAX_FRESH_MS`] is not waited
/// for: its proof is too old by then, so nothing but a refusal can come from it.
impl Drop for Lanes {
    fn drop(&mut self) {
        self.shared.ending.store(true, Ordering::Release);
        self.shared.changed.notify_all();
        for lane in &mut self.lanes {
            lane.jobs = None;
        }
        let (since, limit) = (Instant::now(), Duration::from_millis(MAX_FRESH_MS));
        for lane in &mut self.lanes {
            if let Some(worker) = lane.worker.take() {
                while !worker.is_finished() && since.elapsed() <= limit {
                    thread::sleep(Duration::from_millis(1));
                }
                if worker.is_finished() {
                    let _ = worker.join();
                }
            }
        }
    }
}

/// Send `reason` in place of an answer, in the form this client reads.
pub(super) fn refuse(mut stream: UnixStream, request: &Request, reason: String) {
    let result = Err::<Reply, _>(reason);
    let _ = if request.diagnostic.is_some() {
        let phases = debug_phases::Phases::default();
        send(&mut stream, &(), MAX_REPLY).and_then(|()| {
            send(
                &mut stream,
                &debug_phases::Packet { result, phases },
                MAX_REPLY,
            )
        })
    } else {
        send(&mut stream, &result, MAX_REPLY)
    };
}

struct Worker {
    lane: usize,
    view: BoardView,
    shared: Arc<Shared>,
    c: Config,
    cfg: Resolved,
    origin: Instant,
    refusals: Arc<Mutex<refusals::Refusals>>,
    stats: Arc<Mutex<Stats>>,
}

impl Worker {
    /// Refuse a read that the ending reader does not render any more.
    fn turn_away(&self, job: Job) {
        let now = spans::millis(self.origin.elapsed());
        let why = match &held(&self.shared.posted).standing.proven {
            Err(why) => why.clone(),
            Ok(_) => "the replica's reader ended before this read".into(),
        };
        let reason = held(&self.refusals).report(now, &why);
        refuse(job.stream, &job.request, reason);
    }

    fn answer(&mut self, mut job: Job) {
        let deadline = job.since.saturating_add(job.park_ms);
        let posted = self.shared.proof_for(self.origin, deadline);
        let mut clock = Clock {
            origin: self.origin,
            last: posted.sampled,
        };
        let now = clock.elapsed_ms();
        let waited = now.saturating_sub(job.since);
        // Its client stopped waiting: rendering for nobody would only make
        // the next read late too.
        if waited >= spans::millis(reply_timeout(job.park_ms)) {
            let message = format!("the read waited {waited} ms, past its client's own limit");
            let reason = held(&self.refusals).report(now, &message);
            return refuse(job.stream, &job.request, reason);
        }
        let shown = if job.parked || waited > HANDOFF_MS {
            waited.max(1)
        } else {
            0
        };
        let mut board = LaneBoard {
            lane: self.lane,
            view: &mut self.view,
            shared: &self.shared,
            posted,
            log_wait: None,
        };
        answer(
            &mut job.stream,
            job.request,
            &mut board,
            &self.c,
            &self.cfg,
            &mut clock,
            job.since,
            shown,
            &self.refusals,
        );
        let log_wait = board.log_wait;
        #[cfg(test)]
        super::hold::waited(&self.c, log_wait);
        let mut stats = held(&self.stats);
        stats.answers += 1;
        stats.max_wait_ms = stats.max_wait_ms.max(waited);
        stats.max_answer_ms = stats
            .max_answer_ms
            .max(clock.elapsed_ms().saturating_sub(now));
        stats.log_waits.extend(log_wait.map(spans::millis));
    }
}

/// A lane's board for one read: its view, under the proof it took before.
struct LaneBoard<'a> {
    lane: usize,
    view: &'a mut BoardView,
    shared: &'a Shared,
    posted: Posted,
    /// How long this read waited because the log was emptied, if it did.
    log_wait: Option<Duration>,
}

impl Board for LaneBoard<'_> {
    fn render<T>(
        &mut self,
        now: u64,
        max_ms: u64,
        typed: Option<(BTreeSet<String>, u64)>,
        render: impl FnOnce(&QuipuBackend, u64) -> Result<T>,
    ) -> Result<(T, AppliedProgress, u64)> {
        let sent = self
            .posted
            .standing
            .proven
            .as_ref()
            .map_err(SdError::refused)?;
        let bound = now.saturating_sub(*sent);
        if max_ms == 0 || bound > max_ms {
            return Err(SdError::refused("replica bounded freshness is UNKNOWN"));
        }
        // `now` is from before this wait, so the caller counts the wait as part
        // of the render: it is charged to the freshness limit of this read.
        let (_turn, waited) = self.shared.turns.enter(self.lane);
        self.log_wait = waited;
        let read = self.view.read(typed, render);
        if let Some(e) = read.as_ref().err().filter(|e| database_failed(e)) {
            self.shared
                .turns
                .lost(format!("a read of the replica failed: {}", e.message));
        }
        let (value, progress) = read?;
        Ok((value, progress, bound))
    }
    fn phases(&mut self, enabled: bool) {
        self.view.debug_phases(enabled);
    }
    fn discontinuity(&mut self) {
        self.posted.standing.proven = Err("replica bounded freshness is UNKNOWN".into());
    }
    fn bound(&self, now: u64) -> Option<u64> {
        let sent = self.posted.standing.proven.as_ref().ok()?;
        Some(now.saturating_sub(*sent))
    }
    fn lag_line(&self, now: u64) -> String {
        let ms = |v: Option<u64>| v.map_or("UNKNOWN".to_owned(), |v| format!("{v} ms"));
        let tx = |v: Option<i64>| v.map_or("UNKNOWN".to_owned(), |v| v.to_string());
        let standing = &self.posted.standing;
        format!(
            "staleness bound {}, last frame {} ago, source tx {}, local tx {}",
            ms(self.bound(now)),
            ms(standing.last_frame.map(|at| now.saturating_sub(at))),
            tx(standing.source_tx),
            tx(self.view.local_tx()),
        )
    }
    fn proof(&self) -> Option<(u64, u64)> {
        self.posted.proof
    }
    fn withdrawn(&self) -> bool {
        held(&self.shared.posted).voids != self.posted.voids
    }
}
