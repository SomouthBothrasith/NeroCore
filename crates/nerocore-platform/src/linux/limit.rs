//! Start a command in its own systemd scope with a memory limit. This is the
//! only place where NeroCore creates a scope. It never moves a running process.
//!
//! `systemd-run` replaces itself with this program, the gate, which waits
//! inside the scope. Only after the limits were read back does the gate
//! replace itself with the command. The command is therefore a direct child of
//! the caller, and never runs without its limit.
use super::{control, service};
use nerocore_engine::limit::{Events, Kill, Limits, check_name};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::{Errno, FdFlags, fcntl_getfd, fcntl_setfd},
    process::{Pid, PidfdFlags, Signal, geteuid, pidfd_open, pidfd_send_signal},
};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd},
        unix::{
            fs::FileExt,
            net::UnixStream,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode, ExitStatus},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// First argument that turns a NeroCore program into the gate.
const GATE: &str = "--limit-gate";
/// How long systemd may take to create the scope.
const START_TIMEOUT: Duration = Duration::from_secs(20);

/// Exit codes of `env`, `timeout` and similar tools for their own failures.
pub const FAILED: u8 = 125;
const CANNOT_RUN: u8 = 126;
const NOT_FOUND: u8 = 127;

/// The command was not started.
#[derive(Debug)]
pub struct Failure {
    pub code: u8,
    pub message: String,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            code: FAILED,
            message,
        }
    }
}

/// The programs and folders in use. Tests replace them.
pub struct Host {
    pub systemd_run: Vec<OsString>,
    pub systemctl: Vec<OsString>,
    /// Where cgroup v2 is mounted.
    pub cgroup: PathBuf,
    /// A program that calls [`gate`] first, with its arguments.
    pub gate: Vec<OsString>,
    pub runtime_dir: Option<OsString>,
    pub bus: Option<OsString>,
}

/// A host that can limit memory.
pub struct Ready {
    host: Host,
    systemd: u32,
}

impl Host {
    /// This computer. The calling program must call [`gate`] first in `main`.
    pub fn current() -> io::Result<Self> {
        Ok(Self {
            systemd_run: vec!["systemd-run".into()],
            systemctl: vec!["systemctl".into()],
            cgroup: "/sys/fs/cgroup".into(),
            gate: vec![std::env::current_exe()?.into(), GATE.into()],
            runtime_dir: std::env::var_os("XDG_RUNTIME_DIR"),
            bus: std::env::var_os("DBUS_SESSION_BUS_ADDRESS"),
        })
    }

    fn slice(&self) -> PathBuf {
        self.cgroup.join(control::scope_parent())
    }

    /// Check everything that a limit needs. The error says what is missing.
    pub fn check(self) -> Result<Ready, String> {
        if !self.cgroup.join("cgroup.controllers").is_file() {
            return Err("memory limits need cgroup v2, which this system does not use".into());
        }
        service::same_manager(&self.systemctl, geteuid().as_raw(), |name| match name {
            "XDG_RUNTIME_DIR" => self.runtime_dir.clone(),
            _ => self.bus.clone(),
        })?;
        // systemd passes a controller on to app.slice when a unit needs it.
        let manager = self.slice().with_file_name("cgroup.controllers");
        if !fs::read_to_string(manager)
            .is_ok_and(|text| text.split_whitespace().any(|c| c == "memory"))
        {
            return Err("the systemd user manager may not limit memory, because the memory controller is not available to it".into());
        }
        let text = service::call(&self.systemd_run, "systemd-run", &["--version"])?;
        let systemd = version(&text).ok_or("the version of systemd-run is not known")?;
        Ok(Ready {
            host: self,
            systemd,
        })
    }
}

/// From a line such as `systemd 262 (262.2-1-arch)`.
fn version(text: &str) -> Option<u32> {
    let number = text.strip_prefix("systemd ")?;
    let end = number.find(|c: char| !c.is_ascii_digit())?;
    number[..end].parse().ok()
}

/// A name that no other scope has. It starts with `nerocore-run-`.
fn unit_name(name: Option<&str>) -> String {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() ^ d.as_secs() as u32);
    let name = name.map_or(String::new(), |n| format!("{n}-"));
    format!("nerocore-run-{name}{}-{time:08x}.scope", std::process::id())
}

/// Arguments for `systemd-run`, up to and including the `--` that comes
/// before the program.
fn arguments(systemd: u32, unit: &str, limits: Limits) -> Vec<String> {
    let mut args = vec![
        "--user".into(),
        "--scope".into(),
        "--quiet".into(),
        "--no-ask-password".into(),
        format!("--unit={unit}"),
        "--slice=app.slice".into(),
        // The default is the command line, which would go to the journal.
        "--description=Command with a memory limit set by NeroCore".into(),
        format!("--property=MemoryHigh={}", limits.soft),
        format!("--property=MemoryMax={}", limits.hard),
        // Otherwise the job could fill swap after it reached its limit.
        "--property=MemorySwapMax=0".into(),
    ];
    if systemd >= 253 {
        // When the kernel ends one process, systemd asks the others to stop.
        // `kill` would give a build no chance to delete half-written files.
        args.push("--property=OOMPolicy=stop".into());
    }
    if systemd >= 254 {
        // Older versions never replace `$NAME` in the arguments of a scope.
        args.push("--expand-environment=no".into());
    }
    args.push("--".into());
    args
}

/// The limits that Linux applies to a job, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effective {
    pub limits: Limits,
    /// Swap the job may use. `None` if it is not limited.
    pub swap: Option<u64>,
    /// The lowest hard limit of the groups above the job, if it is lower.
    pub outer: Option<u64>,
}

/// Read the limits of the scope at `dir` and check that they are `wanted`.
fn read_back(cgroup: &Path, dir: &Path, pid: u32, wanted: Limits) -> Result<Effective, String> {
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap_or_default();
    if !read("cgroup.procs").lines().any(|l| l == pid.to_string()) {
        return Err("systemd did not put the command in its own scope".into());
    }
    for (name, bytes) in [("memory.max", wanted.hard), ("memory.high", wanted.soft)] {
        let value = read(name);
        if value.trim() != bytes.to_string() {
            let value = match value.trim() {
                "" => "missing",
                value => value,
            };
            return Err(format!(
                "the limit is not in effect ({name} is {value} instead of {bytes})"
            ));
        }
    }
    let outer = dir
        .ancestors()
        .skip(1)
        .take_while(|d| d.starts_with(cgroup))
        .filter_map(|d| {
            let text = fs::read_to_string(d.join("memory.max")).ok()?;
            text.trim().parse().ok()
        })
        .min()
        .filter(|bytes| *bytes < wanted.hard);
    Ok(Effective {
        limits: wanted,
        swap: read("memory.swap.max").trim().parse().ok(),
        outer,
    })
}

/// The job's event counters. The files are opened before the command starts,
/// but the kernel refuses to read them once systemd has removed the scope,
/// about a millisecond after the last process ended.
struct Watch {
    events: File,
    local: Option<File>,
    /// The counters of the group above, which stays. They include every job in
    /// it. With them, the limits reached before this job started.
    above: Option<(File, u64)>,
    last: Option<Events>,
    /// The latest attempt to read them worked.
    live: bool,
}

impl Watch {
    fn open(dir: &Path) -> io::Result<Self> {
        let mut watch = Self {
            events: File::open(dir.join("memory.events"))?,
            local: File::open(dir.join("memory.events.local")).ok(),
            above: dir.parent().and_then(|above| {
                let file = File::open(above.join("memory.events")).ok()?;
                let reached = Self::reached(&file)?;
                Some((file, reached))
            }),
            last: None,
            live: false,
        };
        watch.read();
        if watch.live {
            Ok(watch)
        } else {
            Err(io::Error::other("memory.events has an unknown format"))
        }
    }

    fn text(file: &File) -> Option<String> {
        let mut buffer = [0; 1024];
        let n = file.read_at(&mut buffer, 0).ok()?;
        String::from_utf8(buffer[..n].to_vec()).ok()
    }

    /// Times that a group in or below this one was at its limit.
    fn reached(file: &File) -> Option<u64> {
        let text = Self::text(file)?;
        Events::parse(&text, Some(&text))?.own_oom
    }

    /// Whether any limit in the group above was reached since the start. A
    /// shortage of the whole computer does not count there.
    fn limit_reached_nearby(&self) -> bool {
        self.above
            .as_ref()
            .is_some_and(|(file, before)| Self::reached(file).is_some_and(|now| now > *before))
    }

    fn read(&mut self) {
        let read = Self::text;
        // The kernel counts a reached limit before the kill, so this order
        // never shows a kill without its reason.
        let events = read(&self.events).and_then(|events| {
            let local = self.local.as_ref().and_then(read);
            Events::parse(&events, local.as_deref())
        });
        self.live = events.is_some();
        self.last = events.or(self.last);
    }
}

/// Signals that a terminal program passes on to its job instead of ending
/// before it. They stay blocked in the calling thread until it exits.
pub struct Signals {
    fd: File,
    before: libc::sigset_t,
}

impl Signals {
    pub fn block() -> io::Result<Self> {
        // SAFETY: the sets are plain data that sigemptyset and pthread_sigmask
        // initialize. signalfd returns a new descriptor that nothing else owns.
        unsafe {
            let mut set = std::mem::zeroed();
            let mut before = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGHUP] {
                libc::sigaddset(&mut set, signal);
            }
            let error = libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut before);
            if error != 0 {
                return Err(io::Error::from_raw_os_error(error));
            }
            let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                fd: File::from_raw_fd(fd),
                before,
            })
        }
    }

    /// The next signal that must be passed on. The kernel sends Ctrl+C to the
    /// job as well, because both are in the terminal's foreground group.
    fn next(&self) -> Option<Signal> {
        loop {
            let mut info = [0; size_of::<libc::signalfd_siginfo>()];
            (&self.fd).read_exact(&mut info).ok()?;
            let field = |at: usize| i32::from_ne_bytes([0, 1, 2, 3].map(|i| info[at + i]));
            let signal = field(std::mem::offset_of!(libc::signalfd_siginfo, ssi_signo));
            let sender = field(std::mem::offset_of!(libc::signalfd_siginfo, ssi_code));
            if sender != libc::SI_KERNEL {
                return Signal::from_named_raw(signal);
            }
        }
    }
}

/// A running command with a memory limit.
pub struct Job {
    child: Child,
    unit: String,
    dir: PathBuf,
    watch: Watch,
    systemctl: Vec<OsString>,
    systemd: u32,
}

/// How a job ended.
#[derive(Debug)]
pub struct End {
    pub status: ExitStatus,
    pub kill: Kill,
}

impl End {
    /// The command's exit code, or 128 plus the signal that ended it.
    pub fn code(&self) -> u8 {
        let code = self.status.code();
        let signal = || self.status.signal().map(|s| 128 + s);
        code.or_else(signal)
            .and_then(|c| u8::try_from(c).ok())
            .unwrap_or(FAILED)
    }
}

impl Ready {
    /// Start `command`, without a shell. It inherits the folder, environment,
    /// terminal and input, unless `prepare` changes them. `signals` are
    /// unblocked for it. `ready` gets the unit and the limits in effect just
    /// before the command starts.
    pub fn start(
        self,
        limits: Limits,
        name: Option<&str>,
        command: &[OsString],
        signals: Option<&Signals>,
        prepare: impl FnOnce(&mut Command),
        ready: impl FnOnce(&str, Effective),
    ) -> Result<Job, Failure> {
        let Some(program) = command.first() else {
            return Err(Failure::from("there is no command".to_owned()));
        };
        name.map_or(Ok(()), check_name)?;
        let unit = unit_name(name);
        let failed = |e: io::Error| Failure::from(e.to_string());
        let (mut ours, theirs) = UnixStream::pair().map_err(failed)?;
        ours.set_read_timeout(Some(START_TIMEOUT)).map_err(failed)?;

        let mut run = Command::new(&self.host.systemd_run[0]);
        run.args(&self.host.systemd_run[1..])
            .args(arguments(self.systemd, &unit, limits))
            .args(&self.host.gate)
            .arg(theirs.as_raw_fd().to_string())
            .args(command);
        prepare(&mut run);
        let (fd, mask) = (theirs.as_raw_fd(), signals.map(|s| s.before));
        // SAFETY: fcntl and pthread_sigmask may be called between fork and
        // exec. `theirs` keeps the descriptor open until after the spawn.
        unsafe {
            run.pre_exec(move || {
                fcntl_setfd(BorrowedFd::borrow_raw(fd), FdFlags::empty())?;
                if let Some(mask) = mask {
                    libc::pthread_sigmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut());
                }
                Ok(())
            });
        }
        let mut child = run
            .spawn()
            .map_err(|e| format!("could not run systemd-run ({e})"))?;
        drop(theirs);

        let dir = self.host.slice().join(&unit);
        let checked = match ours.read_exact(&mut [0]) {
            Ok(()) => read_back(&self.host.cgroup, &dir, child.id(), limits).and_then(|limits| {
                let watch = Watch::open(&dir)
                    .map_err(|e| format!("cannot watch the memory of the job ({e})"))?;
                Ok((limits, watch))
            }),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                Err("systemd-run could not create a scope".into())
            }
            Err(_) => Err("systemd did not create a scope in time".into()),
        };
        let started = checked.map_err(Failure::from).and_then(|(limits, watch)| {
            ready(&unit, limits);
            let mut error = Vec::new();
            ours.write_all(&[1])
                .and_then(|()| ours.set_read_timeout(None))
                .and_then(|()| ours.read_to_end(&mut error))
                .map_err(failed)?;
            // The socket closes without a message when the command starts.
            match <[u8; 4]>::try_from(error.as_slice()) {
                Ok(code) => Err(exec_failure(program, i32::from_ne_bytes(code))),
                Err(_) => Ok(watch),
            }
        });
        match started {
            Ok(watch) => Ok(Job {
                child,
                unit,
                dir,
                watch,
                systemctl: self.host.systemctl,
                systemd: self.systemd,
            }),
            Err(failure) => {
                // This is still systemd-run or the gate, never the command.
                let _ = child.kill();
                let _ = child.wait();
                Err(failure)
            }
        }
    }
}

fn exec_failure(program: &OsStr, code: i32) -> Failure {
    let error = io::Error::from_raw_os_error(code);
    Failure {
        code: match error.kind() {
            io::ErrorKind::NotFound => NOT_FOUND,
            _ => CANNOT_RUN,
        },
        message: format!("could not run '{}' ({error})", program.display()),
    }
}

impl Job {
    /// Wait until the command ends. Other processes it started can live on in
    /// the scope, where the limits stay in effect.
    pub fn wait(mut self, signals: Option<&Signals>) -> io::Result<End> {
        follow(&self.child, &mut self.watch, signals)?;
        // It has ended, so its scope may disappear at any moment.
        self.watch.read();
        let status = self.child.wait()?;
        Ok(self.end(status))
    }

    /// Like [`Job::wait`], but until no process is left in the scope.
    pub fn wait_all(mut self) -> io::Result<End> {
        follow(&self.child, &mut self.watch, None)?;
        self.watch.read();
        let status = self.child.wait()?;
        while self.watch.live && !members(&self.dir).is_empty() {
            // A scope that disappears also ends this wait.
            let mut fds = [PollFd::new(&self.watch.events, PollFlags::PRI)];
            let timeout = Timespec {
                tv_sec: 1,
                tv_nsec: 0,
            };
            match poll(&mut fds, Some(&timeout)) {
                Ok(_) | Err(Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
            self.watch.read();
        }
        Ok(self.end(status))
    }

    /// The process that became the command.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The folder of the scope's control group.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn end(&self, status: ExitStatus) -> End {
        let kill = match self.watch.last.map(Events::kill) {
            Some(Kill::None) if self.watch.live => Kill::None,
            Some(Kill::None) | None => match self.ask_systemd() {
                Kill::Unclear if self.watch.limit_reached_nearby() => Kill::LikelyOwnLimit,
                kill => kill,
            },
            Some(kill) => {
                // Forget the failed scope, or it stays in the user's list.
                self.ask_systemd();
                kill
            }
        };
        End { status, kill }
    }

    /// systemd looks for kills before it removes a scope, and keeps the scope
    /// in its list as failed if there were any.
    fn ask_systemd(&self) -> Kill {
        let properties = "--property=LoadState,ActiveState,Result";
        for _ in 0..20 {
            let Ok(text) = service::user(&self.systemctl, &["show", &self.unit, properties]) else {
                break;
            };
            let has = |line: &str| text.lines().any(|l| l == line);
            if has("Result=oom-kill") && has("ActiveState=failed") {
                let _ = service::user(&self.systemctl, &["reset-failed", &self.unit]);
                return Kill::Unclear;
            }
            if has("LoadState=not-found") || has("ActiveState=inactive") {
                // Older versions do not look for kills in scopes.
                if self.systemd < 253 {
                    break;
                }
                return Kill::None;
            }
            thread::sleep(Duration::from_millis(50));
        }
        Kill::Unknown
    }
}

/// Read the counters whenever they change and pass on signals until `child`
/// has ended. It is not reaped yet.
fn follow(child: &Child, watch: &mut Watch, signals: Option<&Signals>) -> io::Result<()> {
    let process = pidfd_open(Pid::from_child(child), PidfdFlags::empty())?;
    loop {
        let (ended, changed, signalled) = {
            let mut fds = vec![PollFd::new(&process, PollFlags::IN)];
            if let Some(signals) = signals {
                fds.push(PollFd::new(&signals.fd, PollFlags::IN));
            }
            // A removed group is always ready, so stop asking about it.
            if watch.live {
                fds.push(PollFd::new(&watch.events, PollFlags::PRI));
            }
            match poll(&mut fds, None) {
                Err(Errno::INTR) => continue,
                result => result?,
            };
            let ready = |i: usize| fds.get(i).is_some_and(|f| !f.revents().is_empty());
            let events = 1 + usize::from(signals.is_some());
            (
                ready(0),
                watch.live && ready(events),
                signals.is_some() && ready(1),
            )
        };
        if changed {
            watch.read();
        }
        if ended {
            return Ok(());
        }
        if let Some(signals) = signals.filter(|_| signalled) {
            while let Some(signal) = signals.next() {
                let _ = pidfd_send_signal(&process, signal);
            }
        }
    }
}

/// The running processes of the control group at `dir` and those inside it.
pub(super) fn members(dir: &Path) -> Vec<u32> {
    fn add(dir: &Path, depth: usize, all: &mut Vec<u32>) {
        let text = fs::read_to_string(dir.join("cgroup.procs")).unwrap_or_default();
        all.extend(text.lines().filter_map(|l| l.parse::<u32>().ok()));
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if depth > 0 && entry.file_type().is_ok_and(|t| t.is_dir()) {
                add(&entry.path(), depth - 1, all);
            }
        }
    }
    let mut all = Vec::new();
    add(dir, 4, &mut all);
    all.retain(|pid| Path::new(&format!("/proc/{pid}")).exists());
    all
}

/// RAM that programs can use now without swapping, in bytes.
pub fn available_ram() -> Option<u64> {
    meminfo("MemAvailable:")
}

/// All RAM that Linux can use, in bytes.
pub fn total_ram() -> Option<u64> {
    meminfo("MemTotal:")
}

fn meminfo(name: &str) -> Option<u64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find_map(|l| l.strip_prefix(name))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

/// Call this first in `main` of a program that starts jobs. If this process
/// is the gate of a job, it becomes the command and this never returns, or
/// returns the exit code after a failure that the parent reports.
pub fn gate() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != GATE {
        return None;
    }
    let failed = Some(ExitCode::from(FAILED));
    let fd = args.next().and_then(|a| a.to_str()?.parse::<i32>().ok());
    let (Some(fd), Some(program)) = (fd.filter(|fd| *fd > 2), args.next()) else {
        return failed;
    };
    // SAFETY: the parent passed this descriptor to this process only. Nothing
    // else here uses it, and a wrong number is refused before it is owned.
    let mut parent = unsafe {
        if fcntl_getfd(BorrowedFd::borrow_raw(fd)).is_err() {
            return failed;
        }
        UnixStream::from_raw_fd(fd)
    };
    let approved = fcntl_setfd(&parent, FdFlags::CLOEXEC)
        .map_err(io::Error::from)
        .and_then(|()| parent.write_all(&[1]))
        .and_then(|()| parent.read_exact(&mut [0]));
    if approved.is_err() {
        // The limits are not in effect, or the parent is gone.
        return failed;
    }
    let error = Command::new(&program).args(args).exec();
    let code = error.raw_os_error().unwrap_or(libc::EINVAL);
    let _ = parent.write_all(&code.to_ne_bytes());
    Some(ExitCode::from(exec_failure(&program, code).code))
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u64 = 1 << 30;

    fn limits() -> Limits {
        Limits::new(8 * G, Some(7372 << 20)).unwrap()
    }

    #[test]
    fn arguments_match_the_systemd_version() {
        let args = arguments(262, "nerocore-run-1.scope", limits());
        assert_eq!(
            args,
            [
                "--user",
                "--scope",
                "--quiet",
                "--no-ask-password",
                "--unit=nerocore-run-1.scope",
                "--slice=app.slice",
                "--description=Command with a memory limit set by NeroCore",
                "--property=MemoryHigh=7730102272",
                "--property=MemoryMax=8589934592",
                "--property=MemorySwapMax=0",
                "--property=OOMPolicy=stop",
                "--expand-environment=no",
                "--"
            ]
        );
        let count = |systemd| arguments(systemd, "x.scope", limits()).len();
        assert_eq!(
            [count(254), count(253), count(252)].map(|n| args.len() - n),
            [0, 1, 2]
        );
    }

    #[test]
    fn versions_and_names() {
        assert_eq!(version("systemd 262 (262.2-1-arch)\n+PAM"), Some(262));
        assert_eq!(version("systemd 257.5 (x)"), Some(257));
        for text in ["", "systemd", "systemd ", "systemd x (1)", "busybox 3 "] {
            assert_eq!(version(text), None, "{text}");
        }
        let (plain, named) = (unit_name(None), unit_name(Some("build")));
        let pid = std::process::id();
        assert!(plain.starts_with(&format!("nerocore-run-{pid}-")));
        assert!(named.starts_with(&format!("nerocore-run-build-{pid}-")));
        assert!(plain.ends_with(".scope") && plain != unit_name(None));
    }

    /// A scope folder with limits, in a parent without any.
    fn scope() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("app.slice/x.scope");
        fs::create_dir_all(&dir).unwrap();
        for (name, text) in [
            ("../memory.max", "max\n"),
            ("cgroup.procs", "7\n42\n"),
            ("memory.max", "8589934592\n"),
            ("memory.high", "7730102272\n"),
            ("memory.swap.max", "0\n"),
            ("memory.events", "oom 0\noom_kill 0\n"),
            ("memory.events.local", "oom 0\noom_kill 0\n"),
        ] {
            fs::write(dir.join(name), text).unwrap();
        }
        (temp, dir)
    }

    #[test]
    fn a_limit_counts_only_if_it_can_be_read_back() {
        let (temp, dir) = scope();
        let read = || read_back(temp.path(), &dir, 42, limits());
        let expected = Effective {
            limits: limits(),
            swap: Some(0),
            outer: None,
        };
        assert_eq!(read(), Ok(expected));
        // Swap is explained to the user instead.
        fs::write(dir.join("memory.swap.max"), "max\n").unwrap();
        assert_eq!(read().unwrap().swap, None);
        fs::write(dir.join("../memory.max"), "1073741824\n").unwrap();
        assert_eq!(read().unwrap().outer, Some(G));
        fs::write(dir.join("../memory.max"), "9589934592\n").unwrap();
        assert_eq!(read().unwrap().outer, None);

        assert!(read_back(temp.path(), &dir, 4, limits()).is_err());
        for (name, good) in [("memory.max", 8 * G), ("memory.high", 7372 << 20)] {
            for bad in ["max\n", "", "8589934593\n"] {
                fs::write(dir.join(name), bad).unwrap();
                let error = read().unwrap_err();
                assert!(error.contains("not in effect") && error.contains(name));
            }
            fs::remove_file(dir.join(name)).unwrap();
            assert!(read().unwrap_err().contains("missing"));
            fs::write(dir.join(name), format!("{good}\n")).unwrap();
        }
        assert!(read().is_ok());
    }

    #[test]
    fn counters_that_disappear_keep_their_last_value() {
        let (_temp, dir) = scope();
        let mut watch = Watch::open(&dir).unwrap();
        fs::write(dir.join("memory.events"), "oom 1\noom_kill 1\n").unwrap();
        fs::write(dir.join("memory.events.local"), "oom 1\n").unwrap();
        watch.read();
        assert!(watch.live);
        fs::write(dir.join("memory.events"), "").unwrap();
        watch.read();
        assert!(!watch.live);
        assert_eq!(watch.last.unwrap().kill(), Kill::OwnLimit { processes: 1 });
        assert!(Watch::open(&dir).is_err());
    }

    #[test]
    fn the_group_above_tells_whether_a_limit_was_reached() {
        let (_temp, dir) = scope();
        let above = dir.parent().unwrap().join("memory.events");
        // Without that file nothing is claimed.
        assert!(!Watch::open(&dir).unwrap().limit_reached_nearby());
        // Limits reached before this job started do not count.
        fs::write(&above, "oom 4\noom_kill 4\n").unwrap();
        let watch = Watch::open(&dir).unwrap();
        assert!(!watch.limit_reached_nearby());
        // The whole computer was out of memory: a kill, but no limit.
        fs::write(&above, "oom 4\noom_kill 5\n").unwrap();
        assert!(!watch.limit_reached_nearby());
        fs::write(&above, "oom 5\noom_kill 5\n").unwrap();
        assert!(watch.limit_reached_nearby());
        fs::remove_file(&above).unwrap();
    }

    #[test]
    fn signals_reach_the_job() {
        let (_temp, dir) = scope();
        // Blocked for this thread only, which also sends it to itself.
        let signals = Signals::block().unwrap();
        // SAFETY: pthread_self is this running thread.
        let sent = unsafe { libc::pthread_kill(libc::pthread_self(), libc::SIGTERM) };
        assert_eq!(sent, 0);
        let mask = signals.before;
        let mut command = Command::new("sleep");
        // SAFETY: pthread_sigmask may be called between fork and exec.
        unsafe {
            command.arg("30").pre_exec(move || {
                libc::pthread_sigmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut());
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        let mut watch = Watch::open(&dir).unwrap();
        follow(&child, &mut watch, Some(&signals)).unwrap();
        let end = End {
            status: child.wait().unwrap(),
            kill: Kill::None,
        };
        assert_eq!(end.code(), 128 + 15);
    }
}
