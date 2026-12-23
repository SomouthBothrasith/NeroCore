//! Daemon-facing inspection and execution contract shared across platforms.
use nerocore_engine::{
    rules::{Action, Policy, Rule, Target},
    snapshot::{ProcessIdentity, ProcessMetrics},
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
pub struct Inspection {
    pub row: ProcessMetrics,
    pub parents: Vec<ProcessMetrics>,
    pub complete: bool,
    pub supported: Vec<Action>,
}

impl Inspection {
    pub fn target(&self, identity: ProcessIdentity) -> Target<'_> {
        Target {
            identity,
            row: &self.row,
            parents: &self.parents,
            complete: self.complete,
        }
    }
}

/// Memory figures the freeze guard reads immediately before deciding, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuardMemory {
    pub total: u64,
    pub available: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

/// A process the freeze guard may end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardCandidate {
    pub identity: ProcessIdentity,
    pub parent_pid: Option<u32>,
    /// The kernel's short name. Shown in the notification only, never stored.
    pub name: String,
    pub executable: PathBuf,
    pub resident_bytes: u64,
    /// The kernel's `oom_score`, which includes the application's own adjustment.
    pub oom_score: u32,
    /// The application scope it runs in, as a cgroup path. Never stored.
    pub scope: Option<String>,
}

/// The memory of one process, whoever runs it. Without allocations, because
/// it is read during a shortage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuardUsage {
    pub pid: u32,
    pub uid: u32,
    /// The kernel's short name, filled up with zeros. Untrusted, never stored.
    pub name: [u8; 16],
    /// Memory of its own in RAM and swap. Mapped files do not count, because
    /// programs read them back whenever memory returns.
    pub private_bytes: u64,
    /// Shared memory it uses. Several processes can report the same memory.
    pub shared_bytes: u64,
}

/// A process between a candidate and the program that started everything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardAncestor {
    pub executable: PathBuf,
    pub parent_pid: u32,
    pub start_ticks: u64,
}

/// What the freeze guard needs from the system. Tests replace the clock.
pub trait GuardSystem: Send {
    fn now(&self) -> Duration;
    fn sleep(&mut self, duration: Duration);
    fn memory(&mut self) -> Result<GuardMemory, String>;
    /// Free bytes that `memory` does not count as available yet. Linux keeps
    /// recently freed pages on per-CPU lists for a while and takes them back
    /// before it runs out. Zero if unknown.
    fn uncounted(&mut self) -> u64;
    /// Replace `out` with the user's own unprivileged processes in desktop
    /// application scopes. NeroCore, session services and system processes
    /// are never listed.
    fn candidates(&mut self, out: &mut Vec<GuardCandidate>) -> Result<(), String>;
    /// Replace `out` with the memory of every process, until the time `until`
    /// on the clock of [`GuardSystem::now`]. `false` if some are missing.
    /// Processes that ended meanwhile and kernel threads do not count.
    fn usage(&mut self, out: &mut Vec<GuardUsage>, until: Duration) -> bool;
    /// One of the user's processes, whether or not it is a candidate. `None`
    /// where the user's own programs end: at another user's process, the
    /// systemd user manager or the first process. An error means unknown.
    fn ancestor(&mut self, pid: u32) -> Result<Option<GuardAncestor>, String>;
    /// Keep the guard's code, the calling thread's working stack and the
    /// guard's buffers in RAM, within the user's lock limit. Returns the
    /// bytes locked, or why nothing was.
    fn lock(&mut self) -> Result<u64, String>;
    fn unlock(&mut self);
    /// The processes now in `scope`, a path from [`GuardCandidate::scope`].
    fn scope_members(&mut self, scope: &str) -> Result<Vec<u32>, String>;
    /// Signal every process in `scope` as one unit, after checking that each
    /// is still eligible and runs `executable`. Returns how many were
    /// signalled. A kill ends the scope at once where the kernel can, and
    /// asks the kernel to release the memory without waiting for the
    /// processes to exit.
    fn signal_scope(&mut self, scope: &str, executable: &Path, kill: bool)
    -> Result<usize, String>;
    /// Whether any process is left in `scope`.
    fn scope_running(&mut self, scope: &str) -> bool;
    /// Pin the process, confirm that it is still `target` and still
    /// eligible, then send SIGTERM, or SIGKILL when `kill` is set.
    fn signal(&mut self, target: &GuardCandidate, kill: bool) -> Result<(), String>;
    /// Whether this process is still running. An exited process that its
    /// parent has not yet reaped has already released its memory.
    fn running(&mut self, id: ProcessIdentity) -> bool;
}

/// Whether the freeze guard could act now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardSupport {
    /// At least one app runs that it could end.
    Ready,
    /// The system has what it needs, but no app runs that it could end.
    Idle(String),
    /// The system lacks something that it needs.
    Missing(String),
}

impl GuardSupport {
    /// Why it cannot act now.
    pub fn problem(&self) -> Option<&str> {
        match self {
            Self::Ready => None,
            Self::Idle(why) | Self::Missing(why) => Some(why),
        }
    }
}

pub trait Backend: Send {
    fn owner(&self) -> String;
    fn budget(&self, _: ProcessIdentity, _: Option<&Rule>) -> nerocore_engine::budget::Report {
        Default::default()
    }
    fn inspect(&mut self, id: ProcessIdentity) -> Result<Inspection, String>;
    /// Whether an app runs that the guard could end under `policy`.
    fn guard_support(&self, _policy: &Policy) -> GuardSupport {
        GuardSupport::Missing("The freeze guard is available on Linux only.".into())
    }
    fn execute(
        &mut self,
        id: ProcessIdentity,
        exe: &Path,
        policy: &Policy,
        rule: &Rule,
        action: Action,
    ) -> Result<(), String>;
}
