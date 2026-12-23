//! Linux measurement and process-control adapters. No cmdline or environ reads.
mod apps;
mod breakdown;
mod budget;
pub mod control;
pub mod entries;
pub mod journal;
pub mod limit;
pub mod open;
mod process;
pub mod reach;
pub mod service;
mod system;
pub use breakdown::memory_report;
pub use process::Processes;
pub use system::System;

use nerocore_engine::metrics::{Metric, Unavailable};
use std::{fs, io, path::Path, time::Duration};

pub fn now() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

fn reason(e: io::Error) -> Unavailable {
    match e.kind() {
        io::ErrorKind::PermissionDenied => Unavailable::PermissionDenied,
        io::ErrorKind::NotFound => Unavailable::Unsupported,
        io::ErrorKind::TimedOut => Unavailable::TimedOut,
        _ => Unavailable::Io,
    }
}

fn metric<T>(value: Result<T, Unavailable>) -> Metric<T> {
    match value {
        Ok(x) => Metric::Value(x),
        Err(e) => Metric::Missing(e),
    }
}

fn number(s: Option<&str>) -> Result<u64, Unavailable> {
    s.and_then(|s| s.parse().ok())
        .ok_or(Unavailable::InvalidData)
}

fn field(text: &str, key: &str) -> Result<u64, Unavailable> {
    let mut parts = text
        .lines()
        .map(str::split_ascii_whitespace)
        .find(|p| p.clone().next() == Some(key))
        .ok_or(Unavailable::Unsupported)?;
    number(parts.nth(1))
}

fn kib(text: &str, key: &str) -> Result<u64, Unavailable> {
    field(text, key)?
        .checked_mul(1024)
        .ok_or(Unavailable::InvalidData)
}

fn read(path: impl AsRef<Path>) -> Result<String, Unavailable> {
    fs::read_to_string(path).map_err(reason)
}

/// A per-open PSI trigger. No global threshold is changed.
pub struct PsiTrigger(fs::File);

impl PsiTrigger {
    pub fn open() -> io::Result<Self> {
        use io::Write;
        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/proc/pressure/memory")?;
        file.write_all(b"full 100000 2000000\0")?;
        Ok(Self(file))
    }

    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let mut fds = [PollFd::new(&self.0, PollFlags::PRI)];
        let timeout = Timespec::try_from(timeout).map_err(io::Error::other)?;
        poll(&mut fds, Some(&timeout))?;
        let flags = fds[0].revents();
        if flags.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
            return Err(io::Error::other("PSI trigger unavailable"));
        }
        Ok(flags.contains(PollFlags::PRI))
    }
}

impl crate::PressureEvents for PsiTrigger {
    fn poll_pressure(
        &mut self,
    ) -> Result<
        Option<nerocore_engine::metrics::Sample<nerocore_engine::snapshot::PressureSignal>>,
        Unavailable,
    > {
        self.wait(Duration::ZERO).map_err(reason).map(|ready| {
            ready.then(|| nerocore_engine::metrics::Sample {
                collected_at: now(),
                data: nerocore_engine::snapshot::PressureSignal::Warning,
            })
        })
    }
}
pub use PsiTrigger as Trigger;
pub use control::Linux as Control;
impl PsiTrigger {
    pub fn next_signal(
        &mut self,
        timeout: Duration,
    ) -> io::Result<Option<nerocore_engine::snapshot::PressureSignal>> {
        self.wait(timeout)
            .map(|ready| ready.then_some(nerocore_engine::snapshot::PressureSignal::Warning))
    }
}
