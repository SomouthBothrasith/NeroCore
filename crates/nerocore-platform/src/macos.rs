//! Darwin memory accounting and process lifetimes. Native pressure events
//! are independent of the free + inactive estimate used for graphing.
pub use crate::portable::{Control, Processes, System, memory_report};
use dispatch2::{DispatchObject, DispatchRetained, DispatchSource};
use nerocore_engine::{
    budget::Report,
    metrics::{Metric, Sample, Unavailable},
    rules::Rule,
    snapshot::{PressureSignal, ProcessIdentity, ProcessMetrics, Protection, SystemMetrics},
};
use std::{
    ffi::CStr,
    io,
    mem::{MaybeUninit, size_of},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

use mach2::{
    mach_init::mach_host_self,
    mach_port::mach_port_deallocate,
    mach_time::{mach_continuous_time, mach_timebase_info},
    traps::mach_task_self,
};
fn nanos(ticks: u64) -> Option<u64> {
    static SCALE: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    let (n, d) = (*SCALE.get_or_init(|| {
        let mut scale = mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: The kernel fills the caller-owned scale structure.
        let ok = unsafe { mach_timebase_info(&mut scale) } == 0;
        (ok && scale.numer != 0 && scale.denom != 0).then_some((scale.numer, scale.denom))
    }))?;
    u64::try_from(u128::from(ticks) * u128::from(n) / u128::from(d)).ok()
}
pub fn now() -> Duration {
    // SAFETY: This clock has no preconditions and advances through sleep.
    let ticks = unsafe { mach_continuous_time() };
    // Preserve scheduling on a failed timebase lookup. Refuse measurements
    // below so that this fallback cannot authorize an action after sleep.
    nanos(ticks).map(Duration::from_nanos).unwrap_or_else(|| {
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    })
}
pub fn owner() -> io::Result<String> {
    // SAFETY: geteuid takes no arguments.
    Ok(unsafe { libc::geteuid() }.to_string())
}
fn error() -> Unavailable {
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::EPERM | libc::EACCES) => Unavailable::PermissionDenied,
        Some(libc::ESRCH | libc::ENOENT) => Unavailable::ProcessExited,
        _ => Unavailable::Io,
    }
}
fn sysctl(name: &CStr, out: &mut [u8]) -> Result<(), Unavailable> {
    let mut len = out.len();
    // SAFETY: Read-only query into a bounded byte slice with a terminated key.
    if unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            out.as_mut_ptr().cast(),
            &mut len,
            null_mut(),
            0,
        )
    } != 0
    {
        return Err(error());
    }
    if len != out.len() {
        return Err(Unavailable::InvalidData);
    }
    Ok(())
}
pub(crate) fn memory() -> Result<SystemMetrics, Unavailable> {
    nanos(0).ok_or(Unavailable::Io)?;
    let mut total = [0u8; 8];
    sysctl(c"hw.memsize", &mut total)?;
    let total = u64::from_ne_bytes(total);
    // SAFETY: _SC_PAGESIZE is a supported query, including on Apple Silicon.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page <= 0 {
        return Err(Unavailable::InvalidData);
    }
    let page = page as u64;
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: vm_statistics64 contains only integer fields. Zero initialization
    // also accommodates shorter replies from older Darwin kernels.
    let mut info = unsafe { std::mem::zeroed::<libc::vm_statistics64>() };
    // SAFETY: Count is in integer_t units. Release the acquired host send right.
    let kr = unsafe {
        let host = mach_host_self();
        let kr = libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            (&raw mut info).cast(),
            &mut count,
        );
        mach_port_deallocate(mach_task_self(), host);
        kr
    };
    if kr != 0 {
        return Err(Unavailable::Io);
    }
    let available = (u64::from(info.free_count) + u64::from(info.inactive_count))
        .checked_mul(page)
        .ok_or(Unavailable::InvalidData)?;
    let mut m = SystemMetrics {
        physical_total_bytes: Metric::Value(total),
        available_bytes: Metric::Value(available),
        committed_bytes: Metric::Missing(Unavailable::Unsupported),
        commit_limit_bytes: Metric::Missing(Unavailable::Unsupported),
        commit_limit_enforced: Metric::Missing(Unavailable::Unsupported),
        psi_some_us_total: Metric::Missing(Unavailable::Unsupported),
        psi_full_us_total: Metric::Missing(Unavailable::Unsupported),
        ..Default::default()
    };
    if count as usize * 4 >= std::mem::offset_of!(libc::vm_statistics64, compressor_page_count) + 4
    {
        m.compressed_bytes = Metric::Value(u64::from(info.compressor_page_count) * page);
        let bytes = |v: u64| {
            v.checked_mul(page)
                .map_or(Metric::Missing(Unavailable::InvalidData), Metric::Value)
        };
        m.swap_in_bytes_total = bytes(info.swapins);
        m.swap_out_bytes_total = bytes(info.swapouts);
    }
    let mut buf = [0u8; size_of::<libc::xsw_usage>()];
    match sysctl(c"vm.swapusage", &mut buf) {
        Ok(()) => {
            // SAFETY: Exact native byte count checked above. xsw_usage has integer fields.
            let swap = unsafe { buf.as_ptr().cast::<libc::xsw_usage>().read_unaligned() };
            m.swap_total_bytes = Metric::Value(swap.xsu_total);
            m.swap_used_bytes = Metric::Value(swap.xsu_used);
        }
        Err(e) => {
            m.swap_total_bytes = Metric::Missing(e);
            m.swap_used_bytes = Metric::Missing(e);
        }
    }
    Ok(m)
}

fn pressure_level(mask: usize) -> Option<PressureSignal> {
    if mask & 4 != 0 {
        Some(PressureSignal::Critical)
    } else if mask & 2 != 0 {
        Some(PressureSignal::Warning)
    } else if mask & 1 != 0 {
        Some(PressureSignal::Normal)
    } else {
        None
    }
}

pub struct Trigger {
    source: DispatchRetained<DispatchSource>,
    rx: mpsc::Receiver<()>,
    level: Arc<AtomicUsize>,
}
impl Trigger {
    pub fn open() -> io::Result<Self> {
        // Dispatch sends transitions. Coalesce wakeups without losing the
        // newest level when the sampler is sleeping or a callback races it.
        let (tx, rx) = mpsc::sync_channel(1);
        let level = Arc::new(AtomicUsize::new(0));
        let latest = level.clone();
        // SAFETY: The system source uses handle 0 and the normal/warn/critical mask.
        let source = unsafe {
            DispatchSource::new(
                (&raw const dispatch2::_dispatch_source_type_memorypressure).cast_mut(),
                0,
                1 | 2 | 4,
                None,
            )
        };
        let ptr = DispatchRetained::as_ptr(&source);
        let callback = block2::RcBlock::new(move || {
            // SAFETY: libdispatch keeps this source alive while its own handler runs.
            let bits = unsafe { ptr.as_ref() }.data();
            latest.store(bits, Ordering::Release);
            let _ = tx.try_send(());
        });
        // SAFETY: dispatch copies the block before returning. It captures only
        // the source's non-owning pointer and a thread-safe bounded sender.
        unsafe { source.set_event_handler_with_block((&raw const *callback).cast_mut()) };
        source.activate();
        Ok(Self { source, rx, level })
    }
    pub fn current_signal(&self) -> Option<PressureSignal> {
        pressure_level(self.level.load(Ordering::Acquire))
    }
    pub fn next_signal(&mut self, timeout: Duration) -> io::Result<Option<PressureSignal>> {
        match self.rx.recv_timeout(timeout) {
            Ok(()) => Ok(self.current_signal()),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            _ => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}
impl Drop for Trigger {
    fn drop(&mut self) {
        self.source.cancel();
    }
}
impl crate::PressureEvents for Trigger {
    fn poll_pressure(&mut self) -> Result<Option<Sample<PressureSignal>>, Unavailable> {
        self.next_signal(Duration::ZERO)
            .map(|s| {
                s.map(|data| Sample {
                    collected_at: now(),
                    data,
                })
            })
            .map_err(|_| Unavailable::Io)
    }
}
fn lifetime(b: &libc::proc_bsdinfo) -> Result<u64, Unavailable> {
    b.pbi_start_tvsec
        .checked_mul(1_000_000)
        .and_then(|t| t.checked_add(b.pbi_start_tvusec))
        .filter(|n| *n != 0)
        .ok_or(Unavailable::InvalidData)
}
fn details(pid: u32) -> Result<(ProcessMetrics, Option<u64>), Unavailable> {
    let pid = i32::try_from(pid)
        .ok()
        .filter(|p| *p > 0)
        .ok_or(Unavailable::InvalidData)?;
    let mut info = MaybeUninit::<libc::proc_taskallinfo>::uninit();
    let len = size_of::<libc::proc_taskallinfo>() as i32;
    // SAFETY: PROC_PIDTASKALLINFO selects the matching type and exact byte length.
    if unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKALLINFO,
            0,
            info.as_mut_ptr().cast(),
            len,
        )
    } != len
    {
        return Err(error());
    }
    // SAFETY: The kernel returned the entire structure.
    let info = unsafe { info.assume_init() };
    let b = info.pbsd;
    let task = info.ptinfo;
    let mut row = ProcessMetrics::new(pid as u32);
    if b.pbi_pid != row.pid {
        return Err(Unavailable::ProcessExited);
    }
    let start = lifetime(&b)?;
    row.start_ticks = Metric::Value(start);
    row.parent_pid = Metric::Value(b.pbi_ppid);
    row.owner_id = Metric::Value(b.pbi_uid.to_string());
    row.resident_bytes = Metric::Value(task.pti_resident_size);
    row.virtual_bytes = Metric::Value(task.pti_virtual_size);
    let name: Vec<_> = b
        .pbi_comm
        .iter()
        .copied()
        .take_while(|n| *n != 0)
        .map(|n| n as u8)
        .collect();
    if !name.is_empty() {
        row.name = Metric::Value(String::from_utf8_lossy(&name).into_owned());
    }
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: path has the platform-defined capacity.
    if unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) } > 0 {
        if let Ok(s) = CStr::from_bytes_until_nul(&path)
            && let Ok(s) = s.to_str()
        {
            row.executable = Metric::Value(PathBuf::from(s));
        }
    } else {
        row.executable = Metric::Missing(error());
    }
    let mut verify = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let len = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: Verify creation time across path lookup using a full BSD info reply.
    if unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            verify.as_mut_ptr().cast(),
            len,
        )
    } != len
    {
        return Err(error());
    }
    // SAFETY: Exact returned byte count checked above.
    let after = unsafe { verify.assume_init() };
    if lifetime(&after)? != start || after.pbi_uid != b.pbi_uid {
        return Err(Unavailable::ProcessExited);
    }
    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    row.protection = Metric::Value(
        if row.pid == std::process::id()
            || matches!(&row.executable,Metric::Value(p) if p.file_name().and_then(|n|n.to_str()).is_some_and(crate::monitor_executable))
        {
            Protection::NeroCore
        } else if uid == 0
            || b.pbi_uid != uid
            || b.pbi_svuid != uid
            || b.pbi_ruid != uid
            || pid == 1
            || !matches!(&row.executable,Metric::Value(p) if !p.starts_with("/System"))
        {
            Protection::System
        } else {
            Protection::Unprotected
        },
    );
    Ok((
        row,
        task.pti_total_user
            .checked_add(task.pti_total_system)
            .and_then(nanos),
    ))
}
pub(crate) fn inspect(pid: u32) -> Result<ProcessMetrics, Unavailable> {
    details(pid).map(|p| p.0)
}
pub(crate) fn enumerate(
    visit: &mut dyn FnMut(ProcessMetrics, Option<u64>),
) -> Result<(), Unavailable> {
    let mut pids = vec![0i32; 8192];
    // SAFETY: proc_listallpids expects the buffer size in bytes, returns PID count.
    let count =
        unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size_of_val(&pids[..]) as i32) };
    if count <= 0 {
        return Err(error());
    }
    for &pid in pids.iter().take(count as usize).filter(|p| **p > 0) {
        match details(pid as u32) {
            Ok((row, t)) => visit(row, t),
            Err(reason) => {
                let mut row = ProcessMetrics::new(pid as u32);
                row.start_ticks = Metric::Missing(reason);
                row.resident_bytes = Metric::Missing(reason);
                visit(row, None);
            }
        }
    }
    if count as usize >= pids.len() {
        return Err(Unavailable::InvalidData);
    }
    Ok(())
}
pub(crate) fn budget(_: ProcessIdentity, _: Option<&Rule>) -> Report {
    Report {
        reason: "Advisory only. macOS has no supported per-app hard limit in NeroCore.".into(),
        ..Default::default()
    }
}
fn endpoint(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!("release-{pid}.sock"))
}
pub(crate) fn cooperative(dir: &Path, pid: u32) -> bool {
    std::fs::symlink_metadata(endpoint(dir, pid))
        .is_ok_and(|m| m.file_type().is_socket() && owner().is_ok_and(|u| u == m.uid().to_string()))
}
pub(crate) fn release(dir: &Path, id: ProcessIdentity, exe: &Path) -> Result<(), String> {
    let mut socket =
        UnixStream::connect(endpoint(dir, id.pid)).map_err(|_| "Application not connected")?;
    let (mut uid, mut gid, mut pid) = (0, 0, 0i32);
    let mut len = size_of_val(&pid) as libc::socklen_t;
    // SAFETY: The connected descriptor is borrowed and every output has native size.
    let valid = unsafe {
        libc::getpeereid(socket.as_raw_fd(), &mut uid, &mut gid) == 0
            && uid == libc::geteuid()
            && libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&raw mut pid).cast(),
                &mut len,
            ) == 0
    };
    if !valid || pid as u32 != id.pid {
        return Err("Application peer mismatch".into());
    }
    let timeout = Some(Duration::from_millis(300));
    socket
        .set_read_timeout(timeout)
        .and_then(|_| socket.set_write_timeout(timeout))
        .map_err(|_| "Timeout unavailable")?;
    crate::portable::release_request(&mut socket, id, exe)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dispatch_levels_preserve_absence_and_urgency() {
        assert_eq!(pressure_level(0), None);
        assert_eq!(pressure_level(1), Some(PressureSignal::Normal));
        assert_eq!(pressure_level(2), Some(PressureSignal::Warning));
        assert_eq!(pressure_level(6), Some(PressureSignal::Critical));
    }
}
