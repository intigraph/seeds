//! Per-thread, per-list observation of pure core events. Clocks stay native.
use crate::quipu_backend::ReadPhase;
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

const N: usize = 7;
#[derive(Clone)]
pub(super) struct Sample {
    elapsed: [Duration; N],
    starts: [Option<Instant>; N],
    calls: [u64; N],
    valid: bool,
}
impl Default for Sample {
    fn default() -> Self {
        Self {
            elapsed: [Duration::ZERO; N],
            starts: [None; N],
            calls: [0; N],
            valid: true,
        }
    }
}
thread_local! {
    static CURRENT: RefCell<Option<Sample>> = const { RefCell::new(None) };
}
fn index(phase: ReadPhase) -> usize {
    match phase {
        ReadPhase::SelectionQuery => 0,
        ReadPhase::SelectionDecode => 1,
        ReadPhase::FactsRead => 2,
        ReadPhase::FactsDecode => 3,
        ReadPhase::SnapshotBuild => 4,
        ReadPhase::WholeQuery => 5,
        ReadPhase::WholeDecode => 6,
    }
}
pub(crate) fn observe(phase: ReadPhase, begin: bool) {
    CURRENT.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return;
        };
        let Some(sample) = slot.as_mut() else { return };
        let i = index(phase);
        if begin {
            if sample.starts[i].is_some() {
                sample.valid = false;
            }
            sample.starts[i] = Some(Instant::now());
            sample.calls[i] = sample.calls[i].saturating_add(1);
        } else if let Some(start) = sample.starts[i].take() {
            sample.elapsed[i] = sample.elapsed[i].saturating_add(start.elapsed());
        } else {
            sample.valid = false;
        }
    });
}

pub(super) struct Capture {
    previous: Option<Sample>,
    active: bool,
}
impl Capture {
    pub(super) fn new() -> Self {
        let previous = CURRENT.with(|slot| slot.replace(Some(Sample::default())));
        Self {
            previous,
            active: true,
        }
    }
    #[cfg(test)]
    pub(super) fn sample(&self) -> Sample {
        CURRENT.with(|slot| slot.borrow().clone().unwrap_or_default())
    }
    pub(super) fn finish(&mut self) -> Sample {
        self.active = false;
        CURRENT.with(|slot| slot.replace(self.previous.take()).unwrap_or_default())
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        if self.active {
            CURRENT.with(|slot| {
                slot.replace(self.previous.take());
            });
        }
    }
}
impl Sample {
    pub(super) fn fields(&self, backend: Duration) -> String {
        let measured = self
            .elapsed
            .iter()
            .copied()
            .fold(Duration::ZERO, Duration::saturating_add);
        let valid = self.valid && self.starts.iter().all(Option::is_none) && measured <= backend;
        let names = [
            "selection_query",
            "selection_decode",
            "facts_read",
            "facts_decode",
            "snapshot_build",
            "whole_query",
            "whole_decode",
        ];
        let mut fields = String::new();
        for (i, name) in names.iter().enumerate() {
            fields.push_str(&format!(
                " {name}_ms={} {name}_calls={}",
                self.elapsed[i].as_millis(),
                self.calls[i]
            ));
        }
        fields.push_str(&format!(
            " backend_remainder_ms={} phase_accounting_valid={valid}",
            backend.saturating_sub(measured).as_millis()
        ));
        fields
    }
}
