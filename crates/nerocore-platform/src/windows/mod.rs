//! Windows desktop counters. Commit, process private commit, pagefile
//! occupancy and resident working set are intentionally distinct.
pub mod pipe;
pub use crate::portable::{Control, Processes, System, memory_report};
use nerocore_engine::{
    budget::{Mode, Report},
    metrics::{Metric, Sample, Unavailable},
    rules::Rule,
    snapshot::{PressureSignal, ProcessIdentity, ProcessMetrics, Protection, SystemMetrics},
};
use std::{
    ffi::c_void,
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    ptr::null_mut,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::ConvertSidToStringSidW, *},
    System::{
        Diagnostics::ToolHelp::*, JobObjects::*, Memory::*, ProcessStatus::*,
        SystemInformation::GetTickCount64, SystemServices::JOB_OBJECT_QUERY, Threading::*,
    },
};

pub fn now() -> Duration {
    // SAFETY: GetTickCount64 has no preconditions and includes sleep time.
    Duration::from_millis(unsafe { GetTickCount64() })
}
fn handle(h: HANDLE) -> io::Result<OwnedHandle> {
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Private callers pass newly created, uniquely owned kernel handles.
    Ok(unsafe { OwnedHandle::from_raw_handle(h) })
}
fn error() -> Unavailable {
    unavailable(io::Error::last_os_error())
}
fn unavailable(err: io::Error) -> Unavailable {
    match err.raw_os_error() {
        Some(code) if code == ERROR_ACCESS_DENIED as i32 => Unavailable::PermissionDenied,
        Some(code) if code == ERROR_INVALID_PARAMETER as i32 => Unavailable::ProcessExited,
        _ => Unavailable::Io,
    }
}
fn process(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: Query-only access. OpenProcess returns an owned handle or null.
    handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })
}
fn sid(h: HANDLE) -> io::Result<String> {
    let mut raw = null_mut();
    // SAFETY: The process handle is valid for this call and raw is writable.
    if unsafe { OpenProcessToken(h, TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = handle(raw)?;
    let mut data = [0usize; 128];
    let mut len = 0;
    // SAFETY: The pointer-aligned buffer exceeds TOKEN_USER plus SECURITY_MAX_SID_SIZE.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            data.as_mut_ptr().cast(),
            size_of_val(&data) as u32,
            &mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut text = null_mut();
    // SAFETY: A successful TokenUser call populated this structure and its backing SID.
    if unsafe { ConvertSidToStringSidW((*data.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The system returned an allocated NUL-terminated string. Free it once.
    unsafe {
        let mut n = 0;
        while *text.add(n) != 0 {
            n += 1;
        }
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
        LocalFree(text.cast());
        Ok(result)
    }
}
pub fn owner() -> io::Result<String> {
    // SAFETY: GetCurrentProcess returns a borrowed pseudo-handle.
    sid(unsafe { GetCurrentProcess() })
}
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
unsafe extern "system" fn pagefile(
    ctx: *mut c_void,
    p: *mut ENUM_PAGE_FILE_INFORMATION,
    _: *const u16,
) -> i32 {
    // SAFETY: EnumPageFilesW calls synchronously with the supplied accumulator
    // and a valid information structure for each configured paging file.
    unsafe {
        let totals = &mut *ctx.cast::<[u64; 2]>();
        totals[0] = totals[0].saturating_add((*p).TotalSize as u64);
        totals[1] = totals[1].saturating_add((*p).TotalInUse as u64);
    }
    1
}
pub(crate) fn memory() -> Result<SystemMetrics, Unavailable> {
    let mut info = PERFORMANCE_INFORMATION::default();
    // SAFETY: The buffer size is the exact native structure size.
    if unsafe { GetPerformanceInfo(&mut info, size_of_val(&info) as u32) } == 0 {
        return Err(error());
    }
    let page = info.PageSize as u64;
    if page == 0 {
        return Err(Unavailable::InvalidData);
    }
    let bytes = |n: u64| {
        n.checked_mul(page)
            .map_or(Metric::Missing(Unavailable::InvalidData), Metric::Value)
    };
    let mut m = SystemMetrics {
        physical_total_bytes: bytes(info.PhysicalTotal as u64),
        available_bytes: bytes(info.PhysicalAvailable as u64),
        committed_bytes: bytes(info.CommitTotal as u64),
        commit_limit_bytes: bytes(info.CommitLimit as u64),
        commit_limit_enforced: Metric::Value(true),
        compressed_bytes: Metric::Missing(Unavailable::Unsupported),
        psi_some_us_total: Metric::Missing(Unavailable::Unsupported),
        psi_full_us_total: Metric::Missing(Unavailable::Unsupported),
        ..Default::default()
    };
    let mut totals = [0u64; 2];
    // SAFETY: The callback does not retain a pointer to the local accumulator.
    if unsafe { EnumPageFilesW(Some(pagefile), (&raw mut totals).cast()) } != 0 {
        m.swap_total_bytes = bytes(totals[0]);
        m.swap_used_bytes = bytes(totals[1]);
    } else {
        m.swap_total_bytes = Metric::Missing(error());
        m.swap_used_bytes = m.swap_total_bytes;
    }
    Ok(m)
}
pub struct Trigger {
    event: OwnedHandle,
    low: bool,
}
impl Trigger {
    pub fn open() -> io::Result<Self> {
        // SAFETY: The constant selects a low-memory resource notification handle.
        let event =
            handle(unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) })?;
        Ok(Self { event, low: false })
    }
    pub fn next_signal(&mut self, timeout: Duration) -> io::Result<Option<PressureSignal>> {
        // A signalled low-memory handle stays ready until the condition clears.
        if self.low {
            std::thread::sleep(timeout);
        } else {
            // SAFETY: Live synchronization handle and finite millisecond timeout.
            if unsafe {
                WaitForSingleObject(
                    self.event.as_raw_handle(),
                    timeout.as_millis().min(u32::MAX as u128 - 1) as u32,
                )
            } == WAIT_FAILED
            {
                return Err(io::Error::last_os_error());
            }
        }
        let mut low = 0;
        // SAFETY: Query writes one BOOL to low.
        if unsafe { QueryMemoryResourceNotification(self.event.as_raw_handle(), &mut low) } == 0 {
            return Err(io::Error::last_os_error());
        }
        self.low = low != 0;
        Ok(self.low.then_some(PressureSignal::Warning))
    }
}
impl crate::PressureEvents for Trigger {
    fn poll_pressure(&mut self) -> Result<Option<Sample<PressureSignal>>, Unavailable> {
        self.next_signal(Duration::ZERO)
            .map(|sig| {
                sig.map(|data| Sample {
                    collected_at: now(),
                    data,
                })
            })
            .map_err(|_| Unavailable::Io)
    }
}
fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}
fn details(row: &mut ProcessMetrics, user: &str) -> Result<Option<u64>, Unavailable> {
    let h = process(row.pid).map_err(unavailable)?;
    let raw = h.as_raw_handle();
    let [mut start, mut end, mut kernel, mut app] = [FILETIME::default(); 4];
    // SAFETY: All output pointers refer to distinct FILETIME storage.
    if unsafe { GetProcessTimes(raw, &mut start, &mut end, &mut kernel, &mut app) } == 0 {
        return Err(error());
    }
    // GetProcessTimes leaves the exit timestamp undefined for a live process.
    let mut status = 0;
    // SAFETY: Query-only process handle and writable DWORD.
    if unsafe { GetExitCodeProcess(raw, &mut status) } == 0 {
        return Err(error());
    }
    if status != STILL_ACTIVE as u32 {
        return Err(Unavailable::ProcessExited);
    }
    row.start_ticks = Metric::Value(ticks(start));
    row.owner_id = sid(raw).map_or(
        Metric::Missing(Unavailable::PermissionDenied),
        Metric::Value,
    );
    let mut name = vec![0u16; 1024];
    let mut len = name.len() as u32;
    // SAFETY: len describes writable UTF-16 code units.
    if unsafe { QueryFullProcessImageNameW(raw, 0, name.as_mut_ptr(), &mut len) } != 0
        && let Ok(path) = String::from_utf16(&name[..len as usize])
    {
        let path = PathBuf::from(path);
        row.name = path.file_name().map_or_else(Metric::default, |s| {
            Metric::Value(s.to_string_lossy().into())
        });
        row.executable = Metric::Value(path);
    } else {
        row.executable = Metric::Missing(if len as usize > name.len() {
            Unavailable::InvalidData
        } else {
            error()
        });
    }
    let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
    // SAFETY: The EX layout extends PROCESS_MEMORY_COUNTERS and cb selects it.
    if unsafe { GetProcessMemoryInfo(raw, (&raw mut m).cast(), size_of_val(&m) as u32) } != 0 {
        row.resident_bytes = Metric::Value(m.WorkingSetSize as u64);
        row.private_bytes = Metric::Value(m.PrivateUsage as u64);
    } else {
        row.resident_bytes = Metric::Missing(error());
        row.private_bytes = row.resident_bytes;
    }
    let mut critical = 0;
    // SAFETY: IsProcessCritical takes a query handle and writable BOOL.
    let safe = unsafe { IsProcessCritical(raw, &mut critical) } != 0 && critical == 0;
    row.protection = Metric::Value(
        if row.pid == std::process::id()
            || matches!(&row.name,Metric::Value(n) if crate::monitor_executable(&n.to_ascii_lowercase()))
        {
            Protection::NeroCore
        } else if !safe
            || user.is_empty()
            || row.owner_id != Metric::Value(user.into())
            || row.pid <= 4
        {
            Protection::System
        } else {
            Protection::Unprotected
        },
    );
    Ok(ticks(kernel)
        .checked_add(ticks(app))
        .and_then(|n| n.checked_mul(100)))
}
fn walk(mut visit: impl FnMut(&PROCESSENTRY32W) -> bool) -> Result<(), Unavailable> {
    // SAFETY: This snapshot enumerates process metadata and owns its handle.
    let snap =
        handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }).map_err(unavailable)?;
    let mut e = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: dwSize and buffer type match the Unicode API.
    let mut more = unsafe { Process32FirstW(snap.as_raw_handle(), &mut e) };
    while more != 0 {
        if !visit(&e) {
            return Ok(());
        }
        // SAFETY: Reuse the same initialized structure while the snapshot is alive.
        more = unsafe { Process32NextW(snap.as_raw_handle(), &mut e) };
    }
    // SAFETY: Read immediately after the enumeration call.
    if unsafe { GetLastError() } == ERROR_NO_MORE_FILES {
        Ok(())
    } else {
        Err(Unavailable::Io)
    }
}
pub(crate) fn enumerate(
    visit: &mut dyn FnMut(ProcessMetrics, Option<u64>),
) -> Result<(), Unavailable> {
    let user = owner().unwrap_or_default();
    walk(|e| {
        let mut row = ProcessMetrics::new(e.th32ProcessID);
        row.parent_pid = Metric::Value(e.th32ParentProcessID);
        let n = e
            .szExeFile
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(e.szExeFile.len());
        row.name = Metric::Value(String::from_utf16_lossy(&e.szExeFile[..n]));
        match details(&mut row, &user) {
            Ok(cpu) => visit(row, cpu),
            Err(reason) => {
                row.start_ticks = Metric::Missing(reason);
                row.resident_bytes = Metric::Missing(reason);
                visit(row, None);
            }
        }
        true
    })
}
pub(crate) fn inspect(pid: u32) -> Result<ProcessMetrics, Unavailable> {
    let mut row = ProcessMetrics::new(pid);
    details(
        &mut row,
        &owner().map_err(|_| Unavailable::PermissionDenied)?,
    )?;
    walk(|e| {
        if e.th32ProcessID == pid {
            row.parent_pid = Metric::Value(e.th32ParentProcessID);
            false
        } else {
            true
        }
    })?;
    Ok(row)
}

pub(crate) fn cooperative(_: &Path, pid: u32) -> bool {
    pipe::available(&format!("release-{pid}"))
}
pub(crate) fn release(_: &Path, id: ProcessIdentity, exe: &Path) -> Result<(), String> {
    let (mut stream, pid) =
        pipe::connect(&format!("release-{}", id.pid)).map_err(|e| e.to_string())?;
    if pid != id.pid {
        return Err("Application peer mismatch".into());
    }
    crate::portable::release_request(&mut stream, id, exe)
}
pub(crate) fn budget(id: ProcessIdentity, rule: Option<&Rule>) -> Report {
    job_report(job_limit(id, rule), rule.and_then(|r| r.hard_mib))
}
fn job_report(limit: Result<Option<u64>, &str>, hard_mib: Option<u64>) -> Report {
    let mut r = Report::default();
    r.reason = match limit {
        Ok(Some(limit)) => {
            if hard_mib.is_some_and(|n| limit > 0 && limit <= n << 20) {
                r.mode = Mode::Enforced;
            }
            format!(
                "Managed Job Object commit limit {limit} bytes. NeroCore only reads existing job limits."
            )
        }
        Ok(None) => "Managed job without a job-wide commit limit. Advisory only.".into(),
        Err(s) => s.into(),
    };
    r
}
fn job_limit(id: ProcessIdentity, rule: Option<&Rule>) -> Result<Option<u64>, &'static str> {
    let rule = rule.ok_or("No approved managed job. Advisory only.")?;
    let h = process(id.pid).map_err(|_| "Process access denied")?;
    let mut member = 0;
    // SAFETY: A null job asks about membership in any job. No assignment occurs.
    if unsafe { IsProcessInJob(h.as_raw_handle(), null_mut(), &mut member) } == 0 {
        return Err("Job membership unavailable");
    }
    if member == 0 {
        return Err("Unmanaged process. NeroCore never assigns arbitrary applications to a job.");
    }
    let name = wide(&format!("Local\\NeroCore-{}", rule.name));
    // SAFETY: JOB_OBJECT_QUERY (4), no inheritance, NUL-terminated scoped name.
    let job = handle(unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, name.as_ptr()) })
        .map_err(|_| "No accessible NeroCore job matching this rule")?;
    // SAFETY: Both handles remain open and member is writable.
    if unsafe { IsProcessInJob(h.as_raw_handle(), job.as_raw_handle(), &mut member) } == 0
        || member == 0
    {
        return Err("Process belongs to an unrelated job");
    }
    if inspect(id.pid).and_then(|p| p.identity()) != Ok(id) {
        return Err("Stale process identity");
    }
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: The output buffer and length match the information class.
    if unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            null_mut(),
        )
    } == 0
    {
        return Err("Job limit readback unavailable");
    }
    Ok(
        (info.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_JOB_MEMORY != 0)
            .then_some(info.JobMemoryLimit as u64),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn job_limits_require_verified_readback_within_the_requested_budget() {
        let cap = 256 << 20;
        for check in [
            Err("unmanaged"),
            Err("access denied"),
            Ok(None),
            Ok(Some(0)),
            Ok(Some(cap + 1)),
        ] {
            let report = job_report(check, Some(256));
            assert_eq!(report.mode, Mode::Advisory);
            assert!(!report.reason.is_empty());
        }
        assert_eq!(job_report(Ok(Some(cap)), None).mode, Mode::Advisory);
        assert_eq!(job_report(Ok(Some(cap)), Some(256)).mode, Mode::Enforced);
    }
    #[test]
    fn exits_and_denials_are_distinguishable() {
        assert_eq!(
            unavailable(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32)),
            Unavailable::PermissionDenied
        );
        assert_eq!(
            unavailable(io::Error::from_raw_os_error(ERROR_INVALID_PARAMETER as i32)),
            Unavailable::ProcessExited
        );
    }
}
