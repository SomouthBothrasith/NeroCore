use super::*;
use crate::ProcessScanner;
use nerocore_engine::{
    killers::{Finder, Killer},
    metrics::Sample,
    snapshot::{ProcessIdentity, ProcessMetrics, ProcessSnapshot, Protection, full_name},
};
use std::{collections::HashMap, fs::File, os::unix::fs::FileExt};

type CpuMap = HashMap<ProcessIdentity, (Duration, u64)>;

#[derive(Default)]
pub struct Processes {
    previous: CpuMap,
    next: CpuMap,
    private_offset: usize,
    units: apps::Units,
    killers: Metric<Vec<Killer>>,
}

#[derive(Default)]
struct PrivateBudget {
    skip: usize,
    attempted: usize,
    spent: Duration,
}

impl PrivateBudget {
    // smaps_rollup walks page tables. Rotate across userspace rows so an
    // expensive address space cannot monopolize every scan. A single kernel
    // read may overrun the time budget. Never publish an old value as new.
    fn measure(&mut self, read: impl FnOnce() -> Result<String, Unavailable>) -> Metric<u64> {
        if self.skip > 0 {
            self.skip -= 1;
            return Metric::default();
        }
        if self.attempted >= 16 || self.spent >= Duration::from_millis(5) {
            return Metric::default();
        }
        self.attempted += 1;
        let start = now();
        let result = private(read().as_deref().map_err(|e| *e));
        self.spent += now().saturating_sub(start);
        result
    }
}

pub(super) fn stat(pid: u32, text: &str) -> Result<(ProcessMetrics, u64), Unavailable> {
    let (prefix, tail) = text.rsplit_once(')').ok_or(Unavailable::InvalidData)?;
    let (_, name) = prefix.split_once('(').ok_or(Unavailable::InvalidData)?;
    let mut row = ProcessMetrics::new(pid);
    row.name = Metric::Value(name.to_owned());
    // Fields after comm begin at #3. comm may itself contain spaces and ')'.
    let mut f = tail.split_ascii_whitespace();
    row.parent_pid = metric(
        number(f.nth(1)).and_then(|n| u32::try_from(n).map_err(|_| Unavailable::InvalidData)),
    );
    let user = number(f.nth(9))?;
    let ticks = user
        .checked_add(number(f.next())?)
        .ok_or(Unavailable::InvalidData)?;
    row.start_ticks = metric(number(f.nth(6)));
    row.virtual_bytes = metric(number(f.next()));
    row.resident_bytes = metric(number(f.next()).and_then(|n| {
        n.checked_mul(rustix::param::page_size() as u64)
            .ok_or(Unavailable::InvalidData)
    }));
    Ok((row, ticks))
}

fn private(text: Result<&str, Unavailable>) -> Metric<u64> {
    metric(text.and_then(|s| {
        kib(s, "Private_Clean:")?
            .checked_add(kib(s, "Private_Dirty:")?)
            .ok_or(Unavailable::InvalidData)
    }))
}

pub(super) fn stat_error(e: io::Error) -> Unavailable {
    if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) {
        Unavailable::ProcessExited
    } else {
        reason(e)
    }
}

pub(super) fn read_stat(path: &Path, pid: u32) -> Result<(ProcessMetrics, u64), Unavailable> {
    let bytes = fs::read(path.join("stat")).map_err(stat_error)?;
    stat(pid, &String::from_utf8_lossy(&bytes))
}

// Read the short procfs record at offset zero on both sides of collection.
// An open stat file stays tied to the original task even if its PID is reused.
// Control operations still open a fresh file for every identity check.
fn scan_stat(file: &File, pid: u32) -> Result<(ProcessMetrics, u64), Unavailable> {
    let mut buf = [0; 4096];
    let n = file.read_at(&mut buf, 0).map_err(stat_error)?;
    if n == 0 {
        return Err(Unavailable::ProcessExited);
    }
    if n == buf.len() || buf[n - 1] != b'\n' {
        return Err(Unavailable::InvalidData);
    }
    stat(pid, &String::from_utf8_lossy(&buf[..n]))
}

/// The real UID and the private memory in swap.
fn status(path: &Path) -> (Metric<String>, Metric<u64>) {
    fn fields(bytes: &[u8]) -> (Metric<String>, Metric<u64>) {
        let text = String::from_utf8_lossy(bytes);
        (
            metric(field(&text, "Uid:").map(|v| v.to_string())),
            metric(kib(&text, "VmSwap:")),
        )
    }
    // The kernel formats the whole record for any read. It is about 1.5 KiB,
    // unless the user is in very many groups.
    let mut buf = [0; 4096];
    let read = File::open(path).and_then(|f| f.read_at(&mut buf, 0));
    match read {
        Ok(n) if n < buf.len() => fields(&buf[..n]),
        Ok(_) => match fs::read(path) {
            Ok(all) => fields(&all),
            Err(e) => {
                let e = reason(e);
                (Metric::Missing(e), Metric::Missing(e))
            }
        },
        Err(e) => {
            let e = reason(e);
            (Metric::Missing(e), Metric::Missing(e))
        }
    }
}

fn usage(old: Option<&(Duration, u64)>, at: Duration, ticks: u64) -> Result<u32, Unavailable> {
    let &(before, last) = old.ok_or(Unavailable::NotCollected)?;
    let elapsed = at
        .checked_sub(before)
        .ok_or(Unavailable::InvalidData)?
        .as_nanos();
    let delta = ticks.checked_sub(last).ok_or(Unavailable::InvalidData)?;
    let divisor = elapsed * u128::from(rustix::param::clock_ticks_per_second());
    let bps = (u128::from(delta) * 10_000_000_000_000)
        .checked_div(divisor)
        .ok_or(Unavailable::InvalidData)?;
    u32::try_from(bps).map_err(|_| Unavailable::InvalidData)
}

impl Processes {
    /// The application units found by the last scan. Pass its rows to
    /// [`AppList::finish`](nerocore_engine::apps::AppList::finish).
    pub fn apps(&mut self) -> nerocore_engine::apps::AppList {
        self.units.take()
    }

    /// The other tools that end programs, as found by the last scan.
    pub fn killers(&mut self) -> Metric<Vec<Killer>> {
        std::mem::take(&mut self.killers)
    }

    fn collect(
        &mut self,
        path: &Path,
        pid: u32,
        budget: &mut PrivateBudget,
    ) -> Result<ProcessSnapshot, Unavailable> {
        let at = now();
        let file = File::open(path.join("stat")).map_err(stat_error)?;
        let (mut row, ticks) = scan_stat(&file, pid)?;
        let id = row.identity()?;
        (row.owner_id, row.swap_bytes) = status(&path.join("status"));
        row.executable = metric(
            fs::read_link(path.join("exe"))
                .map_err(reason)
                .and_then(|p| {
                    p.to_str().ok_or(Unavailable::InvalidData)?;
                    Ok(p)
                }),
        );
        // Control operations read the kernel's short name by themselves.
        if let (Metric::Value(name), Metric::Value(path)) = (&mut row.name, &row.executable)
            && let Some(full) = full_name(name, path)
        {
            *name = full.to_owned();
        }
        if matches!(row.virtual_bytes, Metric::Value(1..)) {
            row.private_bytes = budget.measure(|| read(path.join("smaps_rollup")));
            row.app = self.units.locate(path);
        } else {
            // Kernel threads and zombies belong to no application.
            row.app = Metric::Missing(Unavailable::Unsupported);
        }
        if scan_stat(&file, pid)?.0.identity()? != id {
            return Err(Unavailable::ProcessExited);
        }
        row.cpu_bps = metric(usage(self.previous.get(&id), at, ticks));
        if self.next.len() < 8192 {
            self.next.insert(id, (at, ticks));
        }
        // Only report protections we actually know. Policy matching comes later.
        row.protection = if pid == std::process::id()
            || matches!(&row.executable,Metric::Value(path) if path.file_name().and_then(|n|n.to_str()).is_some_and(crate::monitor_executable))
        {
            Metric::Value(Protection::NeroCore)
        } else if pid == 1 {
            Metric::Value(Protection::System)
        } else {
            Metric::Missing(Unavailable::NotCollected)
        };
        Ok(Sample {
            collected_at: at,
            data: row,
        })
    }

    fn scan(&mut self, mut visit: impl FnMut(ProcessSnapshot)) -> Result<(), Unavailable> {
        self.next.clear();
        self.units.begin();
        let mut budget = PrivateBudget {
            skip: self.private_offset,
            ..Default::default()
        };
        for e in fs::read_dir("/proc").map_err(reason)? {
            let e = e.map_err(reason)?;
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            match self.collect(&e.path(), pid, &mut budget) {
                Ok(row) => visit(row),
                Err(Unavailable::ProcessExited) => continue,
                Err(e) => {
                    let mut row = ProcessMetrics::new(pid);
                    row.start_ticks = Metric::Missing(e);
                    visit(Sample {
                        collected_at: now(),
                        data: row,
                    });
                }
            }
        }
        self.private_offset = if budget.attempted == 0 {
            0
        } else {
            self.private_offset + budget.attempted
        };
        std::mem::swap(&mut self.previous, &mut self.next);
        self.next.clear();
        Ok(())
    }
}

impl ProcessScanner for Processes {
    fn scan_processes(
        &mut self,
        visit: &mut dyn FnMut(ProcessSnapshot),
    ) -> Result<(), Unavailable> {
        let mut finder = Finder::new(rustix::process::getuid().as_raw());
        let result = self.scan(|row| {
            let pid = row.data.pid;
            finder.row(&row.data, || read(format!("/proc/{pid}/cgroup")).ok());
            visit(row);
        });
        self.killers = finder.finish(result.err());
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stat_reread_does_not_replay_an_exited_task() {
        use std::process::{Command, Stdio};
        let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let pid = child.id();
        let file = File::open(format!("/proc/{pid}/stat")).unwrap();
        let before = scan_stat(&file, pid).unwrap().0.identity().unwrap();
        assert_eq!(scan_stat(&file, pid).unwrap().0.identity(), Ok(before));
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        assert_eq!(scan_stat(&file, pid), Err(Unavailable::ProcessExited));
    }

    #[test]
    fn a_scan_completes_a_name_that_the_kernel_cut() {
        let dir = tempfile::tempdir().unwrap();
        let line =
            "42 (gnome-calculato) S 1 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24";
        fs::write(dir.path().join("stat"), format!("{line}\n")).unwrap();
        let program = "/usr/bin/gnome-calculator (deleted)";
        std::os::unix::fs::symlink(program, dir.path().join("exe")).unwrap();
        let row = Processes::default()
            .collect(dir.path(), 42, &mut PrivateBudget::default())
            .unwrap()
            .data;
        assert_eq!(row.name, Metric::Value("gnome-calculator".into()));
        assert_eq!(row.executable, Metric::Value(program.into()));
        // What the control code reads stays as the kernel has it.
        let (row, _) = read_stat(dir.path(), 42).unwrap();
        assert_eq!(row.name, Metric::Value("gnome-calculato".into()));
    }

    #[test]
    fn owner_and_swap_are_read_whole_or_reported_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status");
        // Long group lists can push a field past the first read, or cut it.
        for padding in [0, 4070, 4090, 9000] {
            let groups = " ".repeat(padding);
            let text = format!("Groups:{groups}\nUid:\t12345678\t42\nVmSwap:\t  120 kB\n");
            fs::write(&path, text).unwrap();
            let expected = (Metric::Value("12345678".into()), Metric::Value(120 << 10));
            assert_eq!(status(&path), expected);
        }
        // Kernel threads have no VmSwap.
        fs::write(&path, b"Name:\t\xff\nUid:\t0\t0\n").unwrap();
        let unsupported = Metric::Missing(Unavailable::Unsupported);
        assert_eq!(status(&path), (Metric::Value("0".into()), unsupported));
        fs::write(&path, "Name: example\n").unwrap();
        assert_eq!(status(&path).0, Metric::Missing(Unavailable::Unsupported));
    }

    #[test]
    fn a_scan_also_looks_for_other_killers() {
        let mut scanner = Processes::default();
        assert_eq!(scanner.killers(), Metric::default());
        let mut init = false;
        scanner
            .scan_processes(&mut |row| {
                init |= row.data.pid == 1 && matches!(row.data.owner_id, Metric::Value(_));
            })
            .unwrap();
        match scanner.killers() {
            Metric::Value(_) => (),
            // Nothing found, on a system that hides other users' processes.
            hidden => {
                assert!(!init);
                assert_eq!(hidden, Metric::Missing(Unavailable::PermissionDenied));
            }
        }
    }

    #[test]
    fn private_reads_rotate_and_stop_at_budget() {
        let mut budget = PrivateBudget {
            skip: 1,
            ..Default::default()
        };
        assert_eq!(budget.measure(|| panic!("skipped")), Metric::default());
        assert_eq!(
            budget.measure(|| Ok("Private_Clean: 2 kB\nPrivate_Dirty: 1 kB".into())),
            Metric::Value(3072)
        );
        budget.spent = Duration::from_millis(5);
        assert_eq!(
            budget.measure(|| panic!("over budget")),
            Metric::Missing(Unavailable::NotCollected)
        );
    }

    #[test]
    fn handles_comm_permissions_exit_and_reset() {
        let (r, t) = stat(
            42,
            "42 (a ) b) R 1 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24",
        )
        .unwrap();
        assert_eq!(r.start_ticks, Metric::Value(22));
        assert_eq!(r.name, Metric::Value("a ) b".into()));
        assert_eq!(r.virtual_bytes, Metric::Value(23));
        assert_eq!(t, 29);
        assert_eq!(
            private(Err(Unavailable::PermissionDenied)),
            Metric::Missing(Unavailable::PermissionDenied)
        );
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            Processes::default().collect(dir.path(), 42, &mut PrivateBudget::default()),
            Err(Unavailable::ProcessExited)
        );
        assert_eq!(
            usage(Some(&(Duration::ZERO, 10)), Duration::from_secs(1), 1),
            Err(Unavailable::InvalidData)
        );
    }
    #[test]
    fn live_self_matches_native_identity() {
        let pid = std::process::id();
        let row = Processes::default()
            .collect(Path::new("/proc/self"), pid, &mut PrivateBudget::default())
            .unwrap()
            .data;
        assert_eq!(row.identity().unwrap().pid, pid);
        assert_eq!(
            row.owner_id,
            Metric::Value(rustix::process::getuid().as_raw().to_string())
        );
        assert_eq!(
            row.executable,
            Metric::Value(std::env::current_exe().unwrap())
        );
        assert_eq!(row.protection, Metric::Value(Protection::NeroCore));
    }
}
