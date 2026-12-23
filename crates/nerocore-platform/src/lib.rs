//! Native monitoring interfaces. Collectors and consumers share a monotonic
//! session clock. A failed call reports no complete snapshot. Field-level
//! failures belong in the snapshot and must preserve other observations.
use nerocore_engine::metrics::{Sample, Unavailable};
use nerocore_engine::snapshot::{PressureSignal, ProcessIdentity, ProcessSnapshot, SystemSnapshot};

fn monitor_executable(name: &str) -> bool {
    name.starts_with("nerocore")
}

#[test]
fn the_monitor_is_protected() {
    for name in [
        "nerocore",
        "nerocore-daemon",
        "nerocore-agent",
        "nerocore-gui",
    ] {
        assert!(monitor_executable(name));
    }
    assert!(!monitor_executable("editor"));
}

/// Fast system sampling must not require a full process scan.
pub trait SystemSampler {
    fn sample_system(&mut self) -> Result<SystemSnapshot, Unavailable>;
}

/// Stream rows so callers can bound retention. A failed scan may have
/// delivered partial results. Never infer exits from an incomplete scan.
pub trait ProcessScanner {
    fn scan_processes(&mut self, visit: &mut dyn FnMut(ProcessSnapshot))
    -> Result<(), Unavailable>;
}

pub trait PressureEvents {
    /// Nonblocking. None indicates an empty queue. Unsupported is an error.
    fn poll_pressure(&mut self) -> Result<Option<Sample<PressureSignal>>, Unavailable>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    PressureEvents,
    HardMemoryLimit,
    Pause,
    GracefulClose,
    Terminate,
}

pub trait Capabilities {
    /// General availability of an OS mechanism.
    fn supports(&self, capability: Capability) -> bool;

    /// Query the current instance. Eligibility never grants user consent.
    /// Errors indicate that eligibility could not be established.
    fn eligible(
        &self,
        process: ProcessIdentity,
        capability: Capability,
    ) -> Result<bool, Unavailable>;
}
pub mod storage;

pub mod control;
pub mod daemon;
pub mod diagnostics;
pub mod reach;
mod timezone;
pub use timezone::utc_offset;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux as native;
#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub use windows as native;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "macos")]
pub use macos as native;
#[cfg(any(windows, target_os = "macos"))]
mod portable;

/// The ID of the running boot, where the system has one.
pub fn boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    return native::journal::boot_id();
    #[cfg(not(target_os = "linux"))]
    None
}

/// Start a sibling binary independent of the client's console/process group.
pub fn background(name: &str) -> std::io::Result<std::process::Command> {
    let exe =
        std::env::current_exe()?.with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let mut command = std::process::Command::new(exe);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    Ok(command)
}
