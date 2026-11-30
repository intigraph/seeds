//! Optional, clock-free read boundaries. Native diagnostics supply the observer.
//! Neither phase names nor events contain query text, identifiers or values.
#[derive(Clone, Copy, Debug)]
pub enum ReadPhase {
    SelectionQuery,
    SelectionDecode,
    FactsRead,
    FactsDecode,
    SnapshotBuild,
    WholeQuery,
    WholeDecode,
}

/// Fixed begin/end event sink. An observer must not alter read authority.
pub type ReadObserver = fn(ReadPhase, bool);

pub(super) struct Guard {
    observer: Option<ReadObserver>,
    phase: ReadPhase,
}
impl Guard {
    pub(super) fn new(observer: Option<ReadObserver>, phase: ReadPhase) -> Self {
        if let Some(observe) = observer {
            observe(phase, true);
        }
        Self { observer, phase }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(observe) = self.observer {
            observe(self.phase, false);
        }
    }
}
