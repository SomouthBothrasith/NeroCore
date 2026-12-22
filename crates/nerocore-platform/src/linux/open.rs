//! Open an app with a memory limit and check that it stays inside. Some apps
//! move themselves to another control group when they start, or hand over to a
//! copy that already runs. The limit does not apply there.
use super::{
    control,
    limit::{Effective, Host, Job, members},
};
use nerocore_engine::limit::{Kill, Limits};
use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    fs, io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

/// Set for the program that opens an app, and wrong for the app itself: how
/// the desktop started that program, and what systemd wants from it.
const OWN_VARIABLES: [&str; 14] = [
    "DESKTOP_STARTUP_ID",
    "XDG_ACTIVATION_TOKEN",
    "GIO_LAUNCHED_DESKTOP_FILE",
    "GIO_LAUNCHED_DESKTOP_FILE_PID",
    "BAMF_DESKTOP_FILE_HINT",
    "WAYLAND_SOCKET",
    "NOTIFY_SOCKET",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "LISTEN_PID",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
    "JOURNAL_STREAM",
    "MANAGERPID",
];

pub struct App {
    pub command: Vec<String>,
    /// The folder to start in, or else the home folder.
    pub folder: Option<PathBuf>,
    /// Part of the scope's name.
    pub name: String,
}

/// Where the app's processes are, as found in `/proc` and the scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// All known processes are inside the scope.
    Inside,
    /// Some are outside, in these units.
    Partly { outside: usize, units: Vec<String> },
    /// The program that was started, or all that is left, is outside.
    Outside { units: Vec<String> },
}

impl Place {
    fn rank(&self) -> u8 {
        match self {
            Self::Inside => 0,
            Self::Partly { .. } => 1,
            Self::Outside { .. } => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The limit is in effect and the app starts now.
    Started(Effective),
    /// Sent again only if more of the app is outside than before.
    Placed(Place),
    /// No process is left in the scope.
    Ended {
        /// Before the first check was complete, and nothing was found outside.
        early: bool,
        code: u8,
        kill: Kill,
    },
}

/// Why nothing more is known about an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    NotOpened(String),
    /// It was opened and may still run.
    Lost(String),
}

/// When to look where the app's processes are.
#[derive(Debug, Clone, Copy)]
pub struct Checks {
    pub every: Duration,
    /// After this time, an app that is still inside counts as limited.
    pub settled: Duration,
    /// Then look less often, until `until`.
    pub later: Duration,
    pub until: Duration,
}

impl Default for Checks {
    fn default() -> Self {
        Self {
            every: Duration::from_millis(100),
            settled: Duration::from_secs(5),
            later: Duration::from_secs(5),
            until: Duration::from_secs(60),
        }
    }
}

/// Open `app` and return when nothing is left in its scope. The app does not
/// depend on this process and keeps its limit if this process ends. `prepare`
/// can change its environment.
pub fn open(
    host: Host,
    app: &App,
    limits: Limits,
    checks: Checks,
    prepare: impl FnOnce(&mut Command),
    report: impl Fn(Event) + Sync,
) -> Result<(), Failure> {
    let folder = match &app.folder {
        Some(folder) => folder.clone(),
        None => env::var_os("HOME").map_or("/".into(), PathBuf::from),
    };
    if !folder.is_dir() {
        let error = format!("its folder {} does not exist", folder.display());
        return Err(Failure::NotOpened(error));
    }
    let command: Vec<OsString> = app.command.iter().map(Into::into).collect();
    let name = scope_name(&app.name);
    let prepare = |command: &mut Command| {
        command.current_dir(folder);
        detach(command);
        prepare(command);
    };
    let started = |_: &str, limits| report(Event::Started(limits));
    let job = host
        .check()
        .map_err(Failure::NotOpened)?
        .start(limits, name.as_deref(), &command, None, prepare, started)
        .map_err(|failure| Failure::NotOpened(failure.message))?;

    let start = Instant::now();
    let mut watcher = Watcher::new(&job);
    let (stop, stopped) = mpsc::channel();
    thread::scope(|scope| {
        let watching = scope.spawn(|| watcher.run(checks, stopped, &report));
        let end = job.wait_all();
        let _ = stop.send(());
        let place = watching.join().unwrap_or_default();
        let end = end.map_err(|e| Failure::Lost(e.to_string()))?;
        report(Event::Ended {
            early: start.elapsed() < checks.settled && place == 0,
            code: end.code(),
            kill: end.kill,
        });
        Ok(())
    })
}

/// Characters that a scope name cannot have become hyphens.
pub(super) fn scope_name(name: &str) -> Option<String> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let name: String = name
        .chars()
        .map(|c| if allowed(c) { c } else { '-' })
        .take(32)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Cut the ties to this process: its terminal, standard streams, open files
/// and the variables that are only about it.
fn detach(command: &mut Command) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for name in OWN_VARIABLES {
        command.env_remove(name);
    }
    // SAFETY: setsid and close_range are plain system calls, which may be made
    // between fork and exec. Nothing is closed before the exec, so descriptors
    // that this process still uses in the child keep working.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            // Libraries can open files without the close-on-exec flag. Older
            // kernels do not know this call. Then such files stay open.
            libc::syscall(
                libc::SYS_close_range,
                3 as libc::c_uint,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            );
            Ok(())
        });
    }
}

/// The parts of `/proc/PID/stat` that matter here.
struct Process {
    pid: u32,
    parent: u32,
    /// Together with the PID, this identifies the process.
    start: u64,
}

/// `None` if it has ended, also if nobody has asked for its exit code yet.
fn process(pid: u32) -> Option<Process> {
    let text = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let text = String::from_utf8_lossy(&text);
    let mut fields = text.rsplit_once(')')?.1.split_ascii_whitespace();
    if matches!(fields.next()?, "Z" | "X") {
        return None;
    }
    Some(Process {
        pid,
        parent: fields.next()?.parse().ok()?,
        start: fields.nth(17)?.parse().ok()?,
    })
}

fn processes() -> io::Result<Vec<Process>> {
    Ok(fs::read_dir("/proc")?
        .flatten()
        .filter_map(|e| process(e.file_name().to_str()?.parse().ok()?))
        .collect())
}

/// Follows the processes of one job, also those that leave its scope.
struct Watcher {
    dir: PathBuf,
    /// The program that was started.
    main: u32,
    /// Every known process, with its start time.
    known: HashMap<u32, u64>,
}

impl Watcher {
    fn new(job: &Job) -> Self {
        let main = process(job.pid());
        Self {
            dir: job.dir().to_owned(),
            main: job.pid(),
            known: main.into_iter().map(|p| (p.pid, p.start)).collect(),
        }
    }

    /// `None` if no known process runs.
    fn look(&mut self) -> Option<Place> {
        let inside = members(&self.dir);
        let all = processes().ok()?;
        self.known
            .retain(|pid, start| all.iter().any(|p| p.pid == *pid && p.start == *start));
        for p in all.iter().filter(|p| inside.contains(&p.pid)) {
            self.known.insert(p.pid, p.start);
        }
        // Add what they started, also if it left at once.
        loop {
            let before = self.known.len();
            for p in &all {
                if self.known.contains_key(&p.parent) {
                    self.known.insert(p.pid, p.start);
                }
            }
            if self.known.len() == before {
                break;
            }
        }
        if self.known.is_empty() {
            return None;
        }
        // One that started after the first look is in the scope by now, and
        // one that ended since is not outside.
        let inside = members(&self.dir);
        let outside: Vec<u32> = self
            .known
            .iter()
            .filter(|(pid, _)| !inside.contains(pid))
            .filter(|(pid, start)| process(**pid).is_some_and(|p| p.start == **start))
            .map(|(pid, _)| *pid)
            .collect();
        if outside.is_empty() {
            return Some(Place::Inside);
        }
        let mut units: Vec<String> = outside.iter().filter_map(|pid| unit(*pid)).collect();
        units.sort_unstable();
        units.dedup();
        units.truncate(3);
        Some(if outside.contains(&self.main) || inside.is_empty() {
            Place::Outside { units }
        } else {
            Place::Partly {
                outside: outside.len(),
                units,
            }
        })
    }

    /// Look until `stop` says so. Returns the highest rank that was reported.
    fn run(&mut self, checks: Checks, stop: Receiver<()>, report: &impl Fn(Event)) -> u8 {
        let start = Instant::now();
        let mut reported = None;
        loop {
            let age = start.elapsed();
            let wait = if age < checks.settled {
                checks.every
            } else {
                checks.later
            };
            let last = if age > checks.until {
                // Where it is now is clear enough. Only the end is missing.
                let _ = stop.recv();
                true
            } else {
                stop.recv_timeout(wait) != Err(RecvTimeoutError::Timeout)
            };
            if let Some(place) = self.look() {
                let settled = start.elapsed() >= checks.settled && !last;
                if reported.map_or(settled || place.rank() > 0, |r| place.rank() > r) {
                    reported = Some(place.rank());
                    report(Event::Placed(place));
                }
            }
            if last {
                return reported.unwrap_or_default();
            }
        }
    }
}

/// The last part of a process's control group.
fn unit(pid: u32) -> Option<String> {
    let text = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = control::unified_path(text.trim_end())?;
    let name = Path::new(path).file_name()?;
    Some(name.to_str()?.chars().take(120).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, os::fd::AsRawFd};

    #[test]
    fn a_scope_name_has_only_allowed_characters() {
        use nerocore_engine::limit::check_name;
        assert_eq!(scope_name("org.x.My-App").as_deref(), Some("org.x.My-App"));
        assert_eq!(scope_name("a b/é@").as_deref(), Some("a-b---"));
        assert_eq!(scope_name(""), None);
        assert!(check_name(&scope_name(&"x y".repeat(40)).unwrap()).is_ok());
    }

    #[test]
    fn the_app_inherits_no_files_terminal_or_private_variables() {
        let leak = File::open("/dev/null").unwrap();
        // SAFETY: the descriptor belongs to `leak`, which is still open. This
        // clears its close-on-exec flag.
        let cleared = unsafe { libc::fcntl(leak.as_raw_fd(), libc::F_SETFD, 0) };
        assert_eq!(cleared, 0);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let mut command = Command::new("sh");
        command.args([
            "-c",
            r#"{ env; ls -l /proc/self/fd; ps -o sid= -p $$; echo "pid $$"; } >"$0""#,
        ]);
        command.arg(&out).env("KEPT", "yes");
        for name in OWN_VARIABLES {
            command.env(name, "wrong");
        }
        detach(&mut command);
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        assert!(child.wait().unwrap().success());
        let text = fs::read_to_string(out).unwrap();
        assert!(text.contains("KEPT=yes"), "{text}");
        assert!(!text.contains("wrong"), "{text}");
        let leaked = format!(" {} -> ", leak.as_raw_fd());
        assert!(!text.contains(&leaked), "{leaked} in {text}");
        assert_eq!(text.matches("-> /dev/null").count(), 2, "{text}");
        // It leads a session of its own, without a terminal.
        let session = text.lines().rev().nth(1).unwrap().trim();
        assert_eq!(session, pid.to_string(), "{text}");
    }
}
