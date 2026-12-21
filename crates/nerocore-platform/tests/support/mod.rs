//! Integration-test fixtures only. Every observation comes from the script.
//! Time advances in memory and no process-control backend is accepted.
use nerocore_engine::metrics::{Sample, Unavailable};
use nerocore_engine::snapshot::{
    PressureSignal, ProcessIdentity, ProcessMetrics, ProcessSnapshot, SystemMetrics, SystemSnapshot,
};
use nerocore_platform::{Capabilities, Capability, PressureEvents, ProcessScanner, SystemSampler};
use std::time::Duration;

#[path = "../../../../tests/clock.rs"]
mod clock;
pub use clock::ManualClock;

/// One observation after a relative delay. Omit an exited process from the
/// next successful scan. Failed scans remain distinguishable from empty ones.
#[derive(Clone, Copy)]
pub struct Frame<'a> {
    pub delay: Duration,
    pub system: Result<SystemMetrics, Unavailable>,
    pub processes: Result<&'a [ProcessMetrics], Unavailable>,
    pub event: Result<Option<PressureSignal>, Unavailable>,
    pub supported: &'a [Capability],
    pub eligible: &'a [(ProcessIdentity, Capability)],
}

pub struct MockPlatform<'a> {
    at: Duration,
    frame: Frame<'a>,
}

/// Each replay has an independent clock. Advancing the iterator never sleeps.
pub fn replay<'a>(script: &'a [Frame<'a>]) -> impl Iterator<Item = MockPlatform<'a>> {
    let mut clock = ManualClock::default();
    script.iter().map(move |frame| {
        clock.advance(frame.delay);
        MockPlatform {
            at: clock.now(),
            frame: *frame,
        }
    })
}

impl SystemSampler for MockPlatform<'_> {
    fn sample_system(&mut self) -> Result<SystemSnapshot, Unavailable> {
        Ok(Sample {
            collected_at: self.at,
            data: self.frame.system?,
        })
    }
}

impl ProcessScanner for MockPlatform<'_> {
    fn scan_processes(
        &mut self,
        visit: &mut dyn FnMut(ProcessSnapshot),
    ) -> Result<(), Unavailable> {
        for row in self.frame.processes? {
            visit(Sample {
                collected_at: self.at,
                data: row.clone(),
            });
        }
        Ok(())
    }
}

impl PressureEvents for MockPlatform<'_> {
    fn poll_pressure(&mut self) -> Result<Option<Sample<PressureSignal>>, Unavailable> {
        let event = std::mem::replace(&mut self.frame.event, Ok(None))?;
        Ok(event.map(|data| Sample {
            collected_at: self.at,
            data,
        }))
    }
}

impl Capabilities for MockPlatform<'_> {
    fn supports(&self, capability: Capability) -> bool {
        self.frame.supported.contains(&capability)
    }

    fn eligible(
        &self,
        process: ProcessIdentity,
        capability: Capability,
    ) -> Result<bool, Unavailable> {
        let row = self
            .frame
            .processes?
            .iter()
            .find(|row| row.pid == process.pid)
            .ok_or(Unavailable::ProcessExited)?;
        if row.identity()? != process {
            return Err(Unavailable::ProcessExited);
        }
        Ok(self.supports(capability) && self.frame.eligible.contains(&(process, capability)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Pause,
    RequestClose,
    Terminate,
}

pub type Attempt = Sample<(ProcessIdentity, Action)>;

/// The only effect of recording a proposal is writing one fixed-size slot.
/// A full buffer rejects the proposal without overwriting earlier evidence.
pub struct ActionRecorder<const N: usize> {
    pub entries: [Option<Attempt>; N],
}

impl<const N: usize> ActionRecorder<N> {
    pub fn new() -> Self {
        Self { entries: [None; N] }
    }

    pub fn record(&mut self, attempt: Attempt) -> Result<(), Attempt> {
        let slot = self
            .entries
            .iter_mut()
            .find(|entry| entry.is_none())
            .ok_or(attempt)?;
        *slot = Some(attempt);
        Ok(())
    }
}
