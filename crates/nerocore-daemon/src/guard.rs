//! The freeze guard: a last resort that ends the user's largest eligible
//! application when memory is nearly exhausted. The user approves this by
//! turning the guard on. It does not wait for a warning, a grace period, a
//! notification service or any client, and it never blocks on the
//! controller that serves rule-based recovery.
use nerocore_engine::{config::Guard, metrics::Metric, rules::Policy, snapshot::SystemMetrics};
use std::time::Duration;

/// The settings the guard acts on, published by the controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub guard: Guard,
    pub paused: bool,
    pub policy: Policy,
}

impl Plan {
    pub fn armed(&self) -> bool {
        self.guard.enabled && !self.paused
    }
}

/// The fastest rate at which memory is assumed to fill, 4 GiB a second.
/// A burst can exceed it, so the guard narrows the gap but cannot promise
/// to see every shortage before the kernel does.
const FILL_RATE: u64 = 4 << 30;
/// The sampler's shortest interval, reached close to the threshold.
pub const FASTEST: Duration = Duration::from_millis(100);

/// How soon to sample again so that memory filling at [`FILL_RATE`] cannot
/// pass the guard's close threshold between two samples, or `None` without
/// memory readings. Free swap above the guard's swap condition counts as
/// headroom, since the guard waits for it to fill too.
pub fn interval(guard: &Guard, m: &SystemMetrics) -> Option<Duration> {
    let (Metric::Value(total), Metric::Value(available)) =
        (m.physical_total_bytes, m.available_bytes)
    else {
        return None;
    };
    let (term, _) = guard.thresholds(total);
    let swap = match (m.swap_total_bytes, m.swap_used_bytes) {
        (Metric::Value(t), Metric::Value(used)) if t > 0 && guard.swap_percent < 100 => {
            let limit = u128::from(t) * u128::from(guard.swap_percent) / 100;
            t.saturating_sub(used)
                .saturating_sub(u64::try_from(limit).unwrap_or(u64::MAX))
        }
        _ => 0,
    };
    let headroom = available.saturating_sub(term).saturating_add(swap);
    Some(Duration::from_millis(headroom / (FILL_RATE / 1000)).max(FASTEST))
}

// The engine acts only on Linux. Its tests use a simulated system everywhere.
#[cfg(any(target_os = "linux", test))]
mod engine;
#[cfg(target_os = "linux")]
pub use engine::spawn;
