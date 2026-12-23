//! Request-local, opt-in diagnostics. No identities, selectors or error text.
use super::Reply;
use crate::quipu_backend::ReadPhase;
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

pub(super) struct Pending {
    pub started: Instant,
    pub apply: Duration,
}
impl Pending {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            apply: Duration::ZERO,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Phases {
    queue_wait_ms: f64,
    catch_up_apply_ms: f64,
    snapshot_build_ms: f64,
    selection_ms: f64,
    hydration_ms: f64,
    render_ms: f64,
    proof_check_ms: f64,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Packet {
    pub result: std::result::Result<Reply, String>,
    pub phases: Phases,
}
fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

#[derive(Default)]
struct Sample {
    starts: [Option<Instant>; 7],
    elapsed: [Duration; 7],
    proof: Duration,
}
thread_local! {
    static CURRENT: RefCell<Option<Sample>> = const { RefCell::new(None) };
}
pub(crate) fn observe(phase: ReadPhase, begin: bool) {
    super::super::list_spans::observe_backend(phase, begin);
    CURRENT.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(sample) = slot.as_mut() else { return };
        let i = match phase {
            ReadPhase::SelectionQuery => 0,
            ReadPhase::SelectionDecode => 1,
            ReadPhase::FactsRead => 2,
            ReadPhase::FactsDecode => 3,
            ReadPhase::SnapshotBuild => 4,
            ReadPhase::WholeQuery => 5,
            ReadPhase::WholeDecode => 6,
        };
        if begin {
            sample.starts[i] = Some(Instant::now());
        } else if let Some(start) = sample.starts[i].take() {
            sample.elapsed[i] += start.elapsed();
        }
    });
}
pub(crate) fn proof<T>(call: impl FnOnce() -> T) -> T {
    let started = CURRENT
        .with(|slot| slot.borrow().is_some())
        .then(Instant::now);
    let result = call();
    if let Some(started) = started {
        CURRENT.with(|slot| {
            if let Some(sample) = slot.borrow_mut().as_mut() {
                sample.proof += started.elapsed();
            }
        });
    }
    result
}
pub(super) struct Capture(Option<Sample>);
impl Capture {
    pub fn new() -> Self {
        Self(CURRENT.with(|slot| slot.replace(Some(Sample::default()))))
    }
    pub fn finish(
        self,
        queue: Duration,
        apply: Duration,
        render: Duration,
        proof: Duration,
    ) -> Phases {
        CURRENT.with(|slot| {
            let slot = slot.borrow();
            let s = slot.as_ref().unwrap();
            let measured: Duration = s.elapsed.iter().copied().sum();
            Phases {
                queue_wait_ms: ms(queue),
                catch_up_apply_ms: ms(apply),
                selection_ms: ms(s.elapsed[0] + s.elapsed[1]),
                hydration_ms: ms(s.elapsed[2] + s.elapsed[3] + s.elapsed[5] + s.elapsed[6]),
                snapshot_build_ms: ms(s.elapsed[4]),
                render_ms: ms(render.saturating_sub(measured + s.proof)),
                proof_check_ms: ms(s.proof + proof),
            }
        })
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        CURRENT.with(|slot| {
            slot.replace(self.0.take());
        });
    }
}

/// Drop emits even if configuration, IPC, rendering or the final proof refuses.
/// None creates no timer, allocation, wire field or diagnostic output.
pub(super) struct Client(Option<ClientState>);
struct ClientState {
    started: Instant,
    connecting: Option<Instant>,
    accept: Option<f64>,
    reach: Option<f64>,
    transport: Option<f64>,
    phases: Option<Phases>,
    succeeded: bool,
}
impl Client {
    pub fn new(enabled: bool) -> Self {
        Self(enabled.then(|| ClientState {
            started: Instant::now(),
            connecting: None,
            accept: None,
            reach: None,
            transport: None,
            phases: None,
            succeeded: false,
        }))
    }
    /// Call just before each connection attempt. A resend drops the earlier
    /// attempt's wait, so a wait is never reported for the wrong connection.
    pub fn connecting(&mut self) {
        if let Some(s) = &mut self.0 {
            s.connecting = Some(Instant::now());
            s.accept = None;
        }
    }
    pub fn reached(&mut self) {
        if let Some(s) = &mut self.0 {
            s.accept = s.connecting.map(|start| ms(start.elapsed()));
            s.reach = Some(ms(s.started.elapsed()));
        }
    }
    pub fn reply(&mut self, phases: Phases, transport: Duration) {
        if let Some(s) = &mut self.0 {
            s.phases = Some(phases);
            s.transport = Some(ms(transport));
        }
    }
    pub fn proof(&mut self, elapsed: Duration) {
        if let Some(p) = self.0.as_mut().and_then(|s| s.phases.as_mut()) {
            p.proof_check_ms += ms(elapsed);
        }
    }
    pub fn succeeded(&mut self) {
        if let Some(s) = &mut self.0 {
            s.succeeded = true;
        }
    }
    fn line(&self) -> Option<String> {
        let s = self.0.as_ref()?;
        let mut value = serde_json::json!({
            "type": "sd_push_read_phases", "version": 1,
            "reach_reader_ms": s.reach, "connect_to_accept_ms": s.accept,
            "reply_transport_ms": s.transport,
            "total_ms": ms(s.started.elapsed()), "failed": !s.succeeded,
            "queue_wait_ms": null, "catch_up_apply_ms": null,
            "snapshot_build_ms": null, "selection_ms": null,
            "hydration_ms": null, "render_ms": null, "proof_check_ms": null,
        });
        if let Some(phases) = &s.phases {
            for (key, v) in serde_json::to_value(phases).ok()?.as_object()? {
                value[key] = v.clone();
            }
        }
        Some(value.to_string())
    }
}
#[cfg(test)]
thread_local! { static LAST: RefCell<Option<String>> = const { RefCell::new(None) }; }
#[cfg(test)]
pub(super) fn last_line() -> Option<String> {
    LAST.with(|s| s.take())
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(line) = self.line() {
            #[cfg(test)]
            LAST.with(|s| {
                s.replace(Some(line.clone()));
            });
            eprintln!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn off_creates_no_state_or_output_or_active_capture() {
        let mut client = Client::new(false);
        client.reached();
        client.succeeded();
        assert!(client.0.is_none());
        assert!(client.line().is_none());
        assert!(CURRENT.with(|s| s.borrow().is_none()));
        assert_eq!(proof(|| 42), 42);
        assert!(CURRENT.with(|s| s.borrow().is_none()));
    }
    #[test]
    fn json_keys_are_fixed_and_missing_observations_are_null() {
        let mut client = Client::new(true);
        let value: serde_json::Value = serde_json::from_str(&client.line().unwrap()).unwrap();
        assert!(value["selection_ms"].is_null());
        assert!(value["failed"].as_bool().unwrap());
        client.connecting();
        client.reached();
        client.reply(Phases::default(), Duration::from_millis(3));
        client.succeeded();
        let line = client.line().unwrap();
        assert!(!line.contains('\n'));
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 14);
        for key in [
            "reach_reader_ms",
            "connect_to_accept_ms",
            "queue_wait_ms",
            "catch_up_apply_ms",
            "snapshot_build_ms",
            "selection_ms",
            "hydration_ms",
            "render_ms",
            "proof_check_ms",
            "reply_transport_ms",
            "total_ms",
        ] {
            assert!(value[key].is_number(), "{key}");
        }
        assert_eq!(value["failed"], false);
    }
    #[test]
    fn a_resend_never_reports_the_earlier_attempts_accept_wait() {
        let mut client = Client::new(true);
        let wait = |client: &Client| -> serde_json::Value {
            let line = client.line().unwrap();
            serde_json::from_str::<serde_json::Value>(&line).unwrap()["connect_to_accept_ms"]
                .clone()
        };
        client.connecting();
        client.reached();
        assert!(wait(&client).is_number());
        client.connecting();
        assert!(wait(&client).is_null());
    }
}
