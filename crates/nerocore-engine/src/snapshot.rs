//! A series of timestamped observations forms history. Each process series must
//! be keyed by verified identity and scoped to a single monitoring session.
use crate::metrics::{Metric, Sample, Unavailable};
use std::path::PathBuf;

pub type SystemSnapshot = Sample<SystemMetrics>;
pub type ProcessSnapshot = Sample<ProcessMetrics>;

/// Native indications are inputs to analysis, independent of NeroCore's own levels.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressureSignal {
    Normal,
    Warning,
    Critical,
}

/// Byte sizes are instantaneous. Fields ending in `_total` are cumulative
/// counters. Only derive rates across valid samples from the same source.
/// Percentages use basis points (10,000 = 100%). Avoid rounding counter deltas.
#[derive(serde::Serialize, serde::Deserialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SystemMetrics {
    pub physical_total_bytes: Metric<u64>,
    pub available_bytes: Metric<u64>,
    pub used_bytes: Metric<u64>,
    pub utilization_bps: Metric<u16>,
    /// Files in RAM (tmpfs) and shared memory. Part of `used_bytes`.
    pub shared_bytes: Metric<u64>,
    pub swap_total_bytes: Metric<u64>,
    pub swap_used_bytes: Metric<u64>,
    pub swap_in_bytes_total: Metric<u64>,
    pub swap_out_bytes_total: Metric<u64>,
    pub committed_bytes: Metric<u64>,
    pub commit_limit_bytes: Metric<u64>,
    /// Only use the commit limit for exhaustion estimates when enforced.
    pub commit_limit_enforced: Metric<bool>,
    pub pressure: Metric<PressureSignal>,
    /// Cumulative stall times in microseconds, where the OS exposes PSI.
    pub psi_some_us_total: Metric<u64>,
    pub psi_full_us_total: Metric<u64>,
    pub major_faults_total: Metric<u64>,
    /// Processes the kernel's out-of-memory killer ended since the computer
    /// started. Kills inside a memory-limited cgroup count too. Kills by other
    /// programs, including NeroCore, do not.
    pub oom_kills_total: Metric<u64>,
    /// Physical footprint of compressed memory.
    pub compressed_bytes: Metric<u64>,
    pub cpu_bps: Metric<u16>,
    pub disk_read_bytes_total: Metric<u64>,
    pub disk_written_bytes_total: Metric<u64>,
    /// Signed change in used memory. Missing until a trend can be derived.
    pub growth_bytes_per_second: Metric<i64>,
}

/// Preserve native creation time at full resolution (e.g. ticks since boot).
/// Compare only within one host session. Revalidate before acting on a process.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_ticks: u64,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    System,
    NeroCore,
    UserProtected,
    Unprotected,
}

/// A partial row can be displayed even if it has no usable identity.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ProcessMetrics {
    pub pid: u32,
    pub start_ticks: Metric<u64>,
    pub name: Metric<String>,
    pub executable: Metric<PathBuf>,
    pub resident_bytes: Metric<u64>,
    pub private_bytes: Metric<u64>,
    pub virtual_bytes: Metric<u64>,
    /// Private memory in swap. Shared memory in swap is not included.
    pub swap_bytes: Metric<u64>,
    /// Position in the [`AppList`](crate::apps::AppList) of the same scan.
    pub app: Metric<u32>,
    pub growth_bytes_per_second: Metric<i64>,
    /// 10,000 basis points per logical core. May exceed 100%.
    pub cpu_bps: Metric<u32>,
    pub parent_pid: Metric<u32>,
    /// Native account identifier, such as a UID or SID, never a display name.
    pub owner_id: Metric<String>,
    /// Unprotected does not imply authorization.
    pub protection: Metric<Protection>,
}

impl ProcessMetrics {
    /// Start with explicit gaps. Populate only fields the collector observed.
    pub fn new(pid: u32) -> Self {
        Self {
            pid,
            start_ticks: Metric::default(),
            name: Metric::default(),
            executable: Metric::default(),
            resident_bytes: Metric::default(),
            private_bytes: Metric::default(),
            virtual_bytes: Metric::default(),
            swap_bytes: Metric::default(),
            app: Metric::default(),
            growth_bytes_per_second: Metric::default(),
            cpu_bps: Metric::default(),
            parent_pid: Metric::default(),
            owner_id: Metric::default(),
            protection: Metric::default(),
        }
    }

    pub fn identity(&self) -> Result<ProcessIdentity, Unavailable> {
        match self.start_ticks {
            Metric::Value(start_ticks) => Ok(ProcessIdentity {
                pid: self.pid,
                start_ticks,
            }),
            Metric::Missing(reason) => Err(reason),
        }
    }
}
