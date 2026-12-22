//! The user's time zone. The system has the rules, including summer time.

/// Seconds east of UTC at a Unix time. Zero if the system cannot tell. A
/// changed time zone is noticed when the program starts again.
#[cfg(unix)]
pub fn utc_offset(unix_seconds: u64) -> i32 {
    let Ok(t) = libc::time_t::try_from(unix_seconds) else {
        return 0;
    };
    // SAFETY: `tm` holds only integers and a pointer, for which zero is valid.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: Both pointers are valid for the call. `localtime_r` keeps
    // neither. It reads TZ, which no NeroCore program changes while it runs.
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return 0;
    }
    i32::try_from(tm.tm_gmtoff).unwrap_or(0)
}

#[cfg(windows)]
pub fn utc_offset(unix_seconds: u64) -> i32 {
    use windows_sys::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        System::Time::{
            FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
        },
    };
    /// File times count 100 ns steps from the year 1601.
    const STEPS: u64 = 10_000_000;
    const UNIX_EPOCH: u64 = 11_644_473_600;
    let Some(steps) = unix_seconds
        .checked_add(UNIX_EPOCH)
        .and_then(|s| s.checked_mul(STEPS))
    else {
        return 0;
    };
    let utc = FILETIME {
        dwLowDateTime: steps as u32,
        dwHighDateTime: (steps >> 32) as u32,
    };
    let mut time = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    let mut shifted = FILETIME::default();
    // SAFETY: Every pointer is valid for its call. A null time zone means the
    // user's own, with the summer time rules of the year in question.
    let done = unsafe {
        FileTimeToSystemTime(&utc, &mut time) != 0
            && SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &time, &mut local) != 0
            && SystemTimeToFileTime(&local, &mut shifted) != 0
    };
    if !done {
        return 0;
    }
    let shifted = (u64::from(shifted.dwHighDateTime) << 32) | u64::from(shifted.dwLowDateTime);
    // The conversion drops nothing below a second, because there is nothing.
    i32::try_from((shifted as i64 - steps as i64) / STEPS as i64).unwrap_or(0)
}
