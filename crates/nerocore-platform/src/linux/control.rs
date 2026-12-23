//! Process control is restricted to verified, same-user application scopes.
//! There is deliberately no numeric-PID signal fallback.
use super::process::{read_stat, stat};
use nerocore_engine::{
    metrics::Metric,
    rules::{Action, Policy, Rule, installed_path},
    snapshot::{ProcessIdentity, ProcessMetrics, Protection},
};
use rustix::process::{self, Pid, PidfdFlags, Signal};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    time::Duration,
};

pub use crate::control::{
    Backend, GuardAncestor, GuardCandidate, GuardMemory, GuardSupport, GuardSystem, GuardUsage,
    Inspection,
};
pub struct Linux {
    pub runtime: PathBuf,
}

fn proc_dir(pid: u32) -> PathBuf {
    PathBuf::from(format!("/proc/{pid}"))
}
fn pid_for(id: ProcessIdentity) -> Result<Pid, String> {
    pid_of(id.pid)
}
fn pid_of(pid: u32) -> Result<Pid, String> {
    i32::try_from(pid)
        .ok()
        .filter(|p| *p > 1)
        .and_then(Pid::from_raw)
        .ok_or("invalid target PID".into())
}

fn line<'a>(status: &'a str, prefix: &str) -> Option<&'a str> {
    status
        .lines()
        .find_map(|l| l.strip_prefix(prefix))
        .map(str::trim)
}

/// This program's path, read once. Comparing it costs no system call.
fn own_exe() -> Option<&'static Path> {
    static EXE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    EXE.get_or_init(|| fs::canonicalize("/proc/self/exe").ok())
        .as_deref()
}

/// Where systemd places this user's desktop applications.
pub(super) fn scope_parent() -> String {
    let uid = process::geteuid().as_raw();
    format!("user.slice/user-{uid}.slice/user@{uid}.service/app.slice/")
}

/// The cgroup v2 path in a `/proc/PID/cgroup` file, relative to the root.
pub(super) fn unified_path(cgroup: &str) -> Option<&str> {
    cgroup.lines().find_map(|l| l.strip_prefix("0::/"))
}

/// The cgroup path in a `/proc/PID/cgroup` file, relative to the cgroup
/// root, if it is a scope directly under `parent`, or a service there with the
/// name of an opened app. Ask [`Services`] about a service, too.
fn scope_in<'a>(cgroup: &'a str, parent: &str) -> Option<&'a str> {
    let relative = unified_path(cgroup)?;
    unit_name(relative.strip_prefix(parent)?).then_some(relative)
}

fn unit_name(leaf: &str) -> bool {
    !leaf.contains('/')
        && (leaf.strip_suffix(".scope").is_some_and(|n| !n.is_empty()) || opened_app(leaf))
}

/// Whether a service has the name that KDE Plasma gives an app that the user
/// opens: `app-ID@INSTANCE.service` with a random instance of 32 hexadecimal
/// digits. Autostart entries (`@autostart`), services that D-Bus starts
/// (`dbus-...@0`), portals and `nerocore.service` have other names.
fn opened_app(leaf: &str) -> bool {
    leaf.strip_prefix("app-")
        .and_then(|l| l.strip_suffix(".service")?.rsplit_once('@'))
        .is_some_and(|(id, instance)| {
            !id.is_empty()
                && instance.len() == 32
                && instance
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// The most that is read of a unit file. It contains the environment.
const MAX_UNIT_FILE: u64 = 256 << 10;

/// Which services behave like a scope when one of their processes ends.
struct Services {
    /// Where the user manager keeps the units that programs create. This is in
    /// RAM, not on a disk.
    folder: PathBuf,
    /// Answers for one listing, so each file is read once.
    known: std::collections::HashMap<String, bool>,
}

impl Default for Services {
    fn default() -> Self {
        let uid = process::geteuid().as_raw();
        Self {
            folder: format!("/run/user/{uid}/systemd/transient").into(),
            known: Default::default(),
        }
    }
}

impl Services {
    /// Whether the unit at a path from [`scope_in`] is a scope, or a service
    /// that systemd neither restarts nor stops as a whole when one process in
    /// it ends. Without a readable file the answer is no.
    fn allow(&mut self, path: &str) -> bool {
        let leaf = path.rsplit('/').next().unwrap_or(path);
        if leaf.ends_with(".scope") {
            return true;
        }
        if let Some(known) = self.known.get(leaf) {
            return *known;
        }
        let mut text = Vec::new();
        let read = fs::File::open(self.folder.join(leaf))
            .and_then(|f| f.take(MAX_UNIT_FILE).read_to_end(&mut text));
        let allowed = read.is_ok_and(|n| (n as u64) < MAX_UNIT_FILE)
            && ends_like_a_scope(&String::from_utf8_lossy(&text));
        self.known.insert(leaf.to_owned(), allowed);
        allowed
    }
}

/// With `ExitType=cgroup` a service runs until its last process ends. By
/// default it is over when its main process ends, and systemd then ends the
/// others, also those that the user protects.
fn ends_like_a_scope(unit_file: &str) -> bool {
    let all = |key: &str, value: &str| {
        let mut lines = unit_file.lines().filter_map(|l| l.strip_prefix(key));
        lines.all(|v| v.trim() == value)
    };
    unit_file.lines().any(|l| l.trim_end() == "ExitType=cgroup")
        && all("ExitType=", "cgroup")
        && all("Restart=", "no")
}

/// The unit of an app: a scope, or a service like those of KDE Plasma. A unit
/// is never itself sufficient authorization. Exclude session managers, other
/// services, system slices and processes with elevated credentials.
pub(super) fn app_scope(pid: u32) -> Option<PathBuf> {
    let text = fs::read_to_string(proc_dir(pid).join("cgroup")).ok()?;
    let relative = scope_in(&text, &scope_parent())?;
    Services::default()
        .allow(relative)
        .then(|| Path::new("/sys/fs/cgroup").join(relative))
}

/// Whether a `/proc/PID/cgroup` file is that of the systemd user manager,
/// which starts the user's services and adopts what a launcher leaves behind.
fn in_manager_group(cgroup: &str, scope_parent: &str) -> bool {
    scope_parent
        .strip_suffix("app.slice/")
        .is_some_and(|manager| {
            unified_path(cgroup).and_then(|p| p.strip_prefix(manager)) == Some("init.scope")
        })
}

/// The systemd user manager. It has a capability, so the kernel hides its
/// program. No program of the user is above it.
fn user_manager(pid: u32) -> bool {
    fs::read_to_string(proc_dir(pid).join("cgroup"))
        .is_ok_and(|cgroup| in_manager_group(&cgroup, &scope_parent()))
}

/// The user's own programs above a process, nearest first, and whether that
/// is all of them. They end at another user's process, the systemd user
/// manager or the first process. A parent whose program is hidden for another
/// reason stays in the list, so that rules which track children refuse.
fn ancestry(
    first: Metric<u32>,
    owner: &Metric<String>,
    mut read: impl FnMut(u32) -> Option<ProcessMetrics>,
    mut manager: impl FnMut(u32) -> bool,
) -> (Vec<ProcessMetrics>, bool) {
    let mut parents = Vec::new();
    let mut parent = first;
    for _ in 0..32 {
        let Metric::Value(pid) = parent else { break };
        if pid <= 1 {
            return (parents, true);
        }
        let Some(p) = read(pid) else { break };
        if p.owner_id != *owner || matches!(p.executable, Metric::Missing(_)) && manager(pid) {
            return (parents, true);
        }
        parent = p.parent_pid;
        parents.push(p);
    }
    (parents, false)
}

/// The guard tells applications from session services by their systemd scope.
/// A scope alone is not enough: NeroCore's own and those that hold only
/// protected programs give the guard nothing to end.
fn guard_support(cgroup: &Path, proc: &Path, policy: &Policy) -> GuardSupport {
    if !cgroup.join("cgroup.controllers").exists() {
        return GuardSupport::Missing("The freeze guard needs the unified cgroup v2 hierarchy, which this system does not mount.".into());
    }
    let Ok(entries) = fs::read_dir(proc) else {
        return GuardSupport::Missing("The process list is unreadable.".into());
    };
    let owner = process::geteuid().as_raw().to_string();
    let endable = |pid: u32| {
        app_scope(pid).is_some()
            && process_row(pid).is_ok_and(|(row, status)| {
                let chosen =
                    matches!(&row.executable, Metric::Value(exe) if policy.protected_path(exe));
                !chosen
                    && row.identity().is_ok_and(|id| {
                        protected_in(id, &row, &status, &owner, true) == Protection::Unprotected
                    })
            })
    };
    if entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .any(endable)
    {
        GuardSupport::Ready
    } else {
        GuardSupport::Idle(NO_TARGET.into())
    }
}

const NO_TARGET: &str = "No open app runs in its own systemd scope or app service, so there is nothing that the freeze guard could end. If apps are open, your desktop starts them in another way. Start them through a launcher that creates a scope for each app.";

fn process_row(pid: u32) -> Result<(ProcessMetrics, String), String> {
    let dir = proc_dir(pid);
    let (mut row, _) = read_stat(&dir, pid).map_err(|_| "cannot read target identity")?;
    let status =
        fs::read_to_string(dir.join("status")).map_err(|_| "cannot read target credentials")?;
    let owner = line(&status, "Uid:")
        .and_then(|s| s.split_whitespace().next())
        .ok_or("missing target UID")?;
    row.owner_id = Metric::Value(owner.into());
    if let Ok(path) = fs::read_link(dir.join("exe")) {
        row.executable = Metric::Value(path);
    }
    if row.identity().is_err()
        || read_stat(&dir, pid)
            .map_err(|_| "process exited")?
            .0
            .identity()
            != row.identity()
    {
        return Err("process identity changed".into());
    }
    Ok((row, status))
}

/// Programs that a session depends on. They normally run outside of
/// application scopes. Some desktops start everything in one, so a launcher or
/// an idle daemon can put a screen locker there. Ending it can unlock the
/// screen on X11, and on Wayland leave it locked for good.
const SESSION: [&str; 37] = [
    "Hyprland",
    "Xorg",
    "Xwayland",
    "cinnamon",
    "cosmic-comp",
    "dbus-broker",
    "dbus-daemon",
    "gnome-shell",
    "gtklock",
    "hyprlock",
    "i3",
    "i3lock",
    "kscreenlocker_greet",
    "kwin_wayland",
    "kwin_x11",
    "labwc",
    "light-locker",
    "marco",
    "mutter",
    "niri",
    "openbox",
    "pipewire",
    "plasmashell",
    "river",
    "slock",
    "sway",
    "swaylock",
    "systemd",
    "waylock",
    "wayfire",
    "weston",
    "wireplumber",
    "xfwm4",
    "xscreensaver",
    "xsecurelock",
    "xss-lock",
    "xwayland-satellite",
];

fn protected(id: ProcessIdentity, row: &ProcessMetrics, status: &str, owner: &str) -> Protection {
    protected_in(id, row, status, owner, app_scope(id.pid).is_some())
}

/// As [`protected`], with the scope already checked.
fn protected_in(
    id: ProcessIdentity,
    row: &ProcessMetrics,
    status: &str,
    owner: &str,
    scoped: bool,
) -> Protection {
    let Metric::Value(exe) = &row.executable else {
        return Protection::System;
    };
    // A program that was upgraded while running keeps its protection.
    let exe = installed_path(exe);
    let name = exe.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if id.pid == std::process::id()
        || crate::monitor_executable(name)
        || own_exe().is_some_and(|p| p == exe)
    {
        return Protection::NeroCore;
    }
    let credentials = line(status, "Uid:").is_some_and(|s| s.split_whitespace().eq([owner; 4]));
    if owner == "0"
        || !credentials
        || !scoped
        || line(status, "CapEff:") != Some("0000000000000000")
        || SESSION.contains(&name)
        || !line(status, "State:").is_some_and(|s| s.starts_with(['R', 'S', 'D', 'I']))
    {
        return Protection::System;
    }
    Protection::Unprotected
}

impl Linux {
    fn socket(&self, id: ProcessIdentity) -> PathBuf {
        self.runtime.join(format!("release-{}.sock", id.pid))
    }

    fn release(&self, id: ProcessIdentity) -> Result<(), String> {
        use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
        let addr = SocketAddrUnix::new(self.socket(id)).map_err(|_| "invalid release endpoint")?;
        let fd = net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .map_err(|_| "socket unavailable")?;
        net::connect(&fd, &addr).map_err(|_| "application endpoint unavailable or busy")?;
        let mut socket = UnixStream::from(fd);
        socket
            .set_nonblocking(false)
            .map_err(|_| "socket setup failed")?;
        if process_row(id.pid)?.0.identity() != Ok(id) {
            return Err("stale application endpoint".into());
        }
        let cred = rustix::net::sockopt::socket_peercred(&socket)
            .map_err(|_| "unknown application credentials")?;
        if cred.uid != process::geteuid() || cred.pid != pid_for(id)? {
            return Err("application peer mismatch".into());
        }
        let deadline = Some(Duration::from_millis(300));
        socket
            .set_write_timeout(deadline)
            .and_then(|_| socket.set_read_timeout(deadline))
            .map_err(|_| "timeout unsupported")?;
        let mut reply = [0; 3];
        socket
            .write_all(b"NeroCore/1 release\n")
            .and_then(|_| socket.read_exact(&mut reply))
            .map_err(|_| "release timed out or failed")?;
        if &reply != b"ok\n" {
            return Err("release not acknowledged".into());
        }
        Ok(())
    }
}

/// The most processes the guard considers, like the process scan.
const MAX_CANDIDATES: usize = 4096;
/// How much of the guard thread's stack to keep in RAM.
const STACK_LOCK: usize = 64 << 10;

/// The freeze guard's view of this system. Reads only procfs and pins every
/// target with a pidfd before signalling it.
pub struct Guard {
    /// Reused for every file read, so a memory check allocates nothing.
    buffer: String,
    status: String,
    zones: String,
    /// A status file as it is. Names of other programs can be cut inside a
    /// character.
    raw: Vec<u8>,
    /// Directory entries of `/proc`, read without allocating.
    entries: Vec<u8>,
    /// A path relative to `/proc`.
    path: String,
    scope_parent: String,
    locked: Vec<(usize, usize)>,
    /// Kernel features, cleared when the kernel turns out to lack them.
    cgroup_kill: bool,
    mrelease: bool,
}

impl Default for Guard {
    fn default() -> Self {
        Self {
            buffer: String::with_capacity(16 << 10),
            status: String::with_capacity(4 << 10),
            zones: String::with_capacity(64 << 10),
            raw: Vec::with_capacity(4 << 10),
            entries: Vec::with_capacity(32 << 10),
            path: String::with_capacity(64),
            scope_parent: scope_parent(),
            locked: Vec::new(),
            cgroup_kill: true,
            mrelease: true,
        }
    }
}

/// The process exists and has not exited. A zombie has already released
/// its memory.
fn alive(pid: u32) -> bool {
    fs::read_to_string(proc_dir(pid).join("stat")).is_ok_and(|text| {
        let state = text
            .rsplit_once(')')
            .and_then(|(_, tail)| tail.split_ascii_whitespace().next());
        !matches!(state, None | Some("Z" | "X" | "x"))
    })
}

/// The processes of the control group at `dir`.
fn group_processes(dir: &Path) -> Result<Vec<u32>, String> {
    let text = fs::read_to_string(dir.join("cgroup.procs"))
        .map_err(|_| "application scope unreadable or gone")?;
    Ok(text.lines().filter_map(|l| l.trim().parse().ok()).collect())
}

/// As [`group_processes`], for a group that can be ended as a whole. Ending it
/// also ends the groups inside it, whose processes are not in this list.
fn whole_group(dir: &Path) -> Result<Vec<u32>, String> {
    if !super::budget::no_descendants(dir) {
        return Err("the application scope has groups of its own".into());
    }
    group_processes(dir)
}

impl Guard {
    /// The cgroup directory of an application scope of this user, or of a
    /// service with the name of an opened app.
    fn scope_dir(&self, scope: &str) -> Result<PathBuf, String> {
        scope
            .strip_prefix(self.scope_parent.as_str())
            .filter(|leaf| unit_name(leaf))
            .ok_or("not one of your application scopes")?;
        Ok(Path::new("/sys/fs/cgroup").join(scope))
    }

    /// Ask the kernel to free a killed process's memory now, in this thread,
    /// instead of when the process next runs. Linux 5.15 and later.
    fn release(&mut self, handle: &rustix::fd::OwnedFd) {
        use rustix::fd::AsRawFd;
        if !self.mrelease {
            return;
        }
        // SAFETY: process_mrelease takes a pidfd and a flags word. It
        // reads no memory of this process.
        let done = unsafe { libc::syscall(libc::SYS_process_mrelease, handle.as_raw_fd(), 0) };
        if done != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOSYS) {
            self.mrelease = false;
        }
    }
}

/// Pages on the per-CPU free lists in `/proc/zoneinfo`.
pub(super) fn listed_pages(zoneinfo: &str) -> u64 {
    zoneinfo
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("count:")?.trim().parse().ok())
        .fold(0, u64::saturating_add)
}

/// Read `/proc/PID/FILE` into `buffer` without allocating.
fn read_proc(
    proc: &rustix::fd::OwnedFd,
    path: &mut String,
    pid: u32,
    file: &str,
    buffer: &mut String,
) -> bool {
    use std::fmt::Write as _;
    path.clear();
    let _ = write!(path, "{pid}/{file}");
    buffer.clear();
    rustix::fs::openat(
        proc,
        path.as_str(),
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .is_ok_and(|fd| fs::File::from(fd).read_to_string(buffer).is_ok())
}

/// `None` for a kernel thread or a process that has ended.
fn usage_in(pid: u32, status: &str) -> Option<GuardUsage> {
    let kib = |key| super::kib(status, key).ok();
    let mut name = [0; 16];
    for (to, from) in name.iter_mut().zip(line(status, "Name:")?.bytes()) {
        *to = from;
    }
    Some(GuardUsage {
        pid,
        uid: line(status, "Uid:")?
            .split_ascii_whitespace()
            .next()?
            .parse()
            .ok()?,
        name,
        private_bytes: kib("RssAnon:")?.saturating_add(kib("VmSwap:")?),
        shared_bytes: kib("RssShmem:")?,
    })
}

/// Address ranges the guard runs from: every mapping of this program, and
/// the code of the C library and the dynamic loader. Notifications use
/// other libraries and are not on the guard's path.
fn code_ranges(maps: &str, exe: &Path) -> Vec<(usize, usize)> {
    maps.lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let range = fields.next()?;
            let perms = fields.next()?;
            let path = fields.skip(3).collect::<Vec<_>>().join(" ");
            let name = Path::new(&path).file_name()?.to_str()?;
            let library = perms.contains('x')
                && (name.starts_with("libc.so") || name.starts_with("ld-linux"));
            if Path::new(&path) != exe && !library {
                return None;
            }
            let (start, end) = range.split_once('-')?;
            let start = usize::from_str_radix(start, 16).ok()?;
            let end = usize::from_str_radix(end, 16).ok()?;
            (end > start).then_some((start, end - start))
        })
        .collect()
}

impl GuardSystem for Guard {
    fn now(&self) -> Duration {
        super::now()
    }
    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
    fn memory(&mut self) -> Result<GuardMemory, String> {
        self.buffer.clear();
        fs::File::open("/proc/meminfo")
            .and_then(|mut f| f.read_to_string(&mut self.buffer))
            .map_err(|_| "memory figures unreadable")?;
        let k = |key| super::kib(&self.buffer, key).map_err(|_| "memory figures incomplete");
        Ok(GuardMemory {
            total: k("MemTotal:")?,
            available: k("MemAvailable:")?,
            swap_total: k("SwapTotal:")?,
            swap_free: k("SwapFree:")?,
        })
    }
    fn uncounted(&mut self) -> u64 {
        self.zones.clear();
        let read =
            fs::File::open("/proc/zoneinfo").and_then(|mut f| f.read_to_string(&mut self.zones));
        match read {
            Ok(_) => listed_pages(&self.zones).saturating_mul(rustix::param::page_size() as u64),
            Err(_) => 0,
        }
    }
    fn candidates(&mut self, out: &mut Vec<GuardCandidate>) -> Result<(), String> {
        use rustix::fs::{Mode, OFlags, RawDir};
        out.clear();
        let me = std::process::id();
        let owner = process::geteuid().as_raw().to_string();
        let proc = rustix::fs::open(
            "/proc",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| "process list unreadable")?;
        let Self {
            buffer,
            status,
            entries,
            path,
            scope_parent,
            ..
        } = self;
        let mut services = Services::default();
        let mut dir = RawDir::new(&proc, entries.spare_capacity_mut());
        while let Some(entry) = dir.next() {
            let entry = entry.map_err(|_| "process list unreadable")?;
            if out.len() >= MAX_CANDIDATES {
                break;
            }
            let Some(pid) = entry
                .file_name()
                .to_str()
                .ok()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            // The scope check reads one small file without allocating and
            // rules out most processes.
            if pid <= 1 || pid == me || !read_proc(&proc, path, pid, "cgroup", buffer) {
                continue;
            }
            let Some(scope) = scope_in(buffer, scope_parent)
                .filter(|path| services.allow(path))
                .map(str::to_owned)
            else {
                continue;
            };
            // One read of each file. `signal` checks identity and
            // eligibility again on a pinned process before acting.
            let Some(mut row) = read_proc(&proc, path, pid, "stat", buffer)
                .then(|| stat(pid, buffer).ok().map(|r| r.0))
                .flatten()
            else {
                continue;
            };
            let Ok(id) = row.identity() else { continue };
            if !read_proc(&proc, path, pid, "status", status) {
                continue;
            }
            path.clear();
            let _ = std::fmt::Write::write_fmt(path, format_args!("/proc/{pid}/exe"));
            let Ok(exe) = fs::read_link(path.as_str()) else {
                continue;
            };
            row.executable = Metric::Value(exe);
            if protected_in(id, &row, status, &owner, true) != Protection::Unprotected {
                continue;
            }
            let (Metric::Value(executable), Metric::Value(resident_bytes)) =
                (row.executable, row.resident_bytes)
            else {
                continue;
            };
            out.push(GuardCandidate {
                identity: id,
                parent_pid: match row.parent_pid {
                    Metric::Value(p) => Some(p),
                    Metric::Missing(_) => None,
                },
                name: match row.name {
                    Metric::Value(n) => n,
                    Metric::Missing(_) => String::new(),
                },
                executable,
                resident_bytes,
                oom_score: if read_proc(&proc, path, pid, "oom_score", buffer) {
                    buffer.trim().parse().unwrap_or(0)
                } else {
                    0
                },
                scope: Some(scope),
            });
        }
        Ok(())
    }
    fn usage(&mut self, out: &mut Vec<GuardUsage>, until: Duration) -> bool {
        use rustix::{
            fs::{Mode, OFlags, RawDir},
            io::Errno,
        };
        out.clear();
        let flags = OFlags::RDONLY | OFlags::CLOEXEC;
        let folder = flags | OFlags::DIRECTORY;
        let Ok(proc) = rustix::fs::open("/proc", folder, Mode::empty()) else {
            return false;
        };
        let Self {
            raw, entries, path, ..
        } = self;
        let mut complete = true;
        let mut dir = RawDir::new(&proc, entries.spare_capacity_mut());
        while let Some(entry) = dir.next() {
            let Ok(entry) = entry else { return false };
            let name = entry.file_name().to_str();
            let Some(pid) = name.ok().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            if out.len() >= MAX_CANDIDATES || super::now() >= until {
                return false;
            }
            path.clear();
            let _ = std::fmt::Write::write_fmt(path, format_args!("{pid}/status"));
            raw.clear();
            match rustix::fs::openat(&proc, path.as_str(), flags, Mode::empty()) {
                Ok(fd) => match fs::File::from(fd).read_to_end(raw) {
                    Ok(_) => out.extend(usage_in(pid, &String::from_utf8_lossy(raw))),
                    // It ended between the listing and the reading.
                    Err(e) => complete &= Errno::from_io_error(&e) == Some(Errno::SRCH),
                },
                Err(Errno::NOENT | Errno::SRCH) => (),
                Err(_) => complete = false,
            }
        }
        complete
    }
    fn ancestor(&mut self, pid: u32) -> Result<Option<GuardAncestor>, String> {
        if pid <= 1 {
            return Ok(None);
        }
        let (row, _) = process_row(pid)?;
        if row.owner_id != Metric::Value(process::geteuid().as_raw().to_string()) {
            return Ok(None);
        }
        let Metric::Value(executable) = row.executable else {
            return if user_manager(pid) {
                Ok(None)
            } else {
                Err("the program of a parent process is unknown".into())
            };
        };
        match (row.parent_pid, row.start_ticks) {
            (Metric::Value(parent_pid), Metric::Value(start_ticks)) => Ok(Some(GuardAncestor {
                executable,
                parent_pid,
                start_ticks,
            })),
            _ => Err("a parent process is unknown".into()),
        }
    }
    fn lock(&mut self) -> Result<u64, String> {
        self.unlock();
        let exe = fs::read_link("/proc/self/exe").map_err(|_| "own program path unreadable")?;
        let maps =
            fs::read_to_string("/proc/self/maps").map_err(|_| "own memory map unreadable")?;
        let mut ranges = code_ranges(&maps, &exe);
        let page = rustix::param::page_size();
        // Whole pages around a range, as the kernel locks them.
        let pages = |start: usize, len: usize| {
            let first = start / page * page;
            (first, (start + len).div_ceil(page) * page - first)
        };
        let here = 0u8;
        let top = (std::ptr::addr_of!(here) as usize / page + 1) * page;
        ranges.push((top - STACK_LOCK, STACK_LOCK));
        ranges.push(pages(self.buffer.as_ptr() as usize, self.buffer.capacity()));
        ranges.push(pages(self.status.as_ptr() as usize, self.status.capacity()));
        ranges.push(pages(self.raw.as_ptr() as usize, self.raw.capacity()));
        ranges.push(pages(self.zones.as_ptr() as usize, self.zones.capacity()));
        ranges.push(pages(
            self.entries.as_ptr() as usize,
            self.entries.capacity(),
        ));
        // Pages shared by two ranges count once.
        ranges.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
        for (start, len) in ranges {
            match merged.last_mut() {
                Some(last) if start <= last.0 + last.1 => {
                    last.1 = last.1.max(start + len - last.0);
                }
                _ => merged.push((start, len)),
            }
        }
        let ranges = merged;
        let needed: usize = ranges.iter().map(|r| r.1).sum();
        let limit = process::getrlimit(process::Resource::Memlock).current;
        if let Some(limit) = limit.filter(|l| (needed as u64) > *l) {
            return Err(format!(
                "The memory lock limit is {} KiB, below the {} KiB the freeze guard needs, so its code can be paged out under pressure. The guard still works. Raise LimitMEMLOCK for your user session to lock it.",
                limit >> 10,
                needed >> 10
            ));
        }
        for (start, len) in ranges {
            // SAFETY: Locking changes only whether pages may be paged out,
            // never their contents or validity. The kernel rejects ranges
            // that are not mapped.
            let locked = unsafe { rustix::mm::mlock(std::ptr::without_provenance_mut(start), len) };
            if let Err(e) = locked {
                self.unlock();
                return Err(format!(
                    "Locking the freeze guard's code in memory failed ({e}). The guard still works, but its code can be paged out under pressure."
                ));
            }
            self.locked.push((start, len));
        }
        Ok(needed as u64)
    }
    fn unlock(&mut self) {
        for (start, len) in self.locked.drain(..) {
            // SAFETY: As for locking, this only allows the pages to be paged out again.
            let _ = unsafe { rustix::mm::munlock(std::ptr::without_provenance_mut(start), len) };
        }
    }
    fn signal(&mut self, target: &GuardCandidate, kill: bool) -> Result<(), String> {
        let id = target.identity;
        let handle = process::pidfd_open(pid_for(id)?, PidfdFlags::empty())
            .map_err(|_| "cannot pin target")?;
        let (row, status) = process_row(id.pid)?;
        let owner = process::geteuid().as_raw().to_string();
        if row.identity() != Ok(id)
            || row.executable != Metric::Value(target.executable.clone())
            || protected(id, &row, &status, &owner) != Protection::Unprotected
        {
            return Err("final identity or eligibility check failed".into());
        }
        process::pidfd_send_signal(&handle, if kill { Signal::KILL } else { Signal::TERM })
            .map_err(|_| "signal denied or target exited")?;
        if kill {
            self.release(&handle);
        }
        Ok(())
    }
    fn scope_members(&mut self, scope: &str) -> Result<Vec<u32>, String> {
        whole_group(&self.scope_dir(scope)?)
    }
    fn signal_scope(
        &mut self,
        scope: &str,
        executable: &Path,
        kill: bool,
    ) -> Result<usize, String> {
        let dir = self.scope_dir(scope)?;
        if !Services::default().allow(scope) {
            return Err("systemd would not leave this service alone".into());
        }
        let owner = process::geteuid().as_raw().to_string();
        // Pin and check every process before signalling any. One that is
        // not eligible, or runs another program, keeps the whole scope
        // from being ended.
        let mut pinned = Vec::new();
        for pid in self.scope_members(scope)? {
            let Ok(handle) = process::pidfd_open(pid_of(pid)?, PidfdFlags::empty()) else {
                // Exited since the listing.
                continue;
            };
            let Ok((row, status)) = process_row(pid) else {
                if alive(pid) {
                    return Err("a process in the application scope is unreadable".into());
                }
                continue;
            };
            let id = row.identity().map_err(|_| "process identity unreadable")?;
            let here = fs::read_to_string(proc_dir(pid).join("cgroup"))
                .ok()
                .is_some_and(|c| scope_in(&c, &self.scope_parent) == Some(scope));
            if !here
                || row.executable != Metric::Value(executable.to_path_buf())
                || protected_in(id, &row, &status, &owner, true) != Protection::Unprotected
            {
                return Err("a process in the application scope is not eligible".into());
            }
            pinned.push(handle);
        }
        if pinned.is_empty() {
            return Err("the application scope is empty".into());
        }
        if !kill {
            for handle in &pinned {
                let _ = process::pidfd_send_signal(handle, Signal::TERM);
            }
            return Ok(pinned.len());
        }
        // cgroup.kill also ends processes started after the check. Without
        // it (Linux before 5.14), kill each pinned process.
        let whole = self.cgroup_kill
            && match fs::write(dir.join("cgroup.kill"), "1") {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.cgroup_kill = false;
                    false
                }
                Err(_) => false,
            };
        if !whole {
            for handle in &pinned {
                let _ = process::pidfd_send_signal(handle, Signal::KILL);
            }
        }
        for handle in &pinned {
            self.release(handle);
        }
        Ok(pinned.len())
    }
    fn scope_running(&mut self, scope: &str) -> bool {
        self.scope_dir(scope)
            .and_then(|dir| group_processes(&dir))
            .is_ok_and(|pids| pids.into_iter().any(alive))
    }
    fn running(&mut self, id: ProcessIdentity) -> bool {
        let Ok(text) = fs::read_to_string(proc_dir(id.pid).join("stat")) else {
            return false;
        };
        let state = text
            .rsplit_once(')')
            .and_then(|(_, tail)| tail.split_ascii_whitespace().next());
        !matches!(state, None | Some("Z" | "X" | "x"))
            && read_stat(&proc_dir(id.pid), id.pid).is_ok_and(|(row, _)| row.identity() == Ok(id))
    }
}

impl Backend for Linux {
    fn guard_support(&self, policy: &Policy) -> GuardSupport {
        guard_support(Path::new("/sys/fs/cgroup"), Path::new("/proc"), policy)
    }
    fn budget(&self, id: ProcessIdentity, rule: Option<&Rule>) -> nerocore_engine::budget::Report {
        super::budget::report(id, rule)
    }
    fn owner(&self) -> String {
        process::geteuid().as_raw().to_string()
    }
    fn inspect(&mut self, id: ProcessIdentity) -> Result<Inspection, String> {
        let pid = pid_for(id)?;
        let (mut row, status) = process_row(id.pid)?;
        if row.identity() != Ok(id) {
            return Err("stale process identity".into());
        }
        let owner = self.owner();
        let protection = protected(id, &row, &status, &owner);
        row.protection = Metric::Value(protection);
        let (parents, complete) = ancestry(
            row.parent_pid,
            &row.owner_id,
            |pid| process_row(pid).ok().map(|r| r.0),
            user_manager,
        );
        let mut supported = Vec::new();
        if protection == Protection::Unprotected
            && process::pidfd_open(pid, PidfdFlags::empty()).is_ok()
            && process::test_kill_process(pid).is_ok()
        {
            if fs::symlink_metadata(self.socket(id))
                .is_ok_and(|m| m.file_type().is_socket() && m.uid() == process::geteuid().as_raw())
            {
                supported.push(Action::Release);
            }
            supported.push(Action::Pause);
            // A default SIGTERM may kill immediately. Only offer close to a handler.
            if line(&status, "SigCgt:")
                .and_then(|v| u64::from_str_radix(v, 16).ok())
                .is_some_and(|mask| mask & (1 << 14) != 0)
            {
                supported.push(Action::Close);
            }
            supported.push(Action::Terminate);
        }
        Ok(Inspection {
            row,
            parents,
            complete,
            supported,
        })
    }

    fn execute(
        &mut self,
        id: ProcessIdentity,
        exe: &Path,
        policy: &Policy,
        rule: &Rule,
        action: Action,
    ) -> Result<(), String> {
        let handle = process::pidfd_open(pid_for(id)?, PidfdFlags::empty())
            .map_err(|_| "cannot pin target")?;
        let live = self.inspect(id)?;
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "clock error")?
            .as_secs();
        if live.row.executable != Metric::Value(exe.to_owned())
            || policy.resolve(&live.target(id), &self.owner(), wall) != Ok(rule)
            || (action != Action::Enforce && !live.supported.contains(&action))
            || !rule.actions.contains(&action)
        {
            return Err("final identity, protection or permission check failed".into());
        }
        let signal = |sig| {
            process::pidfd_send_signal(&handle, sig)
                .map_err(|_| "native request denied or target exited".to_string())
        };
        match action {
            Action::Release => self.release(id),
            Action::Enforce => super::budget::apply(id, rule, || {
                self.inspect(id).is_ok_and(|v| {
                    v.row.executable == Metric::Value(exe.to_owned())
                        && policy.resolve(&v.target(id), &self.owner(), wall) == Ok(rule)
                })
            }),
            Action::Pause => {
                if !rule.disposable {
                    return Err("not disposable".into());
                }
                signal(Signal::STOP)?;
                // Resume only the same pinned process. Never treat a pause as reclaimed RAM.
                std::thread::sleep(Duration::from_millis(250));
                signal(Signal::CONT)
            }
            Action::Close => signal(Signal::TERM),
            Action::Terminate if rule.disposable => signal(Signal::KILL),
            _ => Err("unsupported or unapproved action".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts this thread's allocations, so parallel tests do not interfere.
    mod heap {
        use std::{
            alloc::{GlobalAlloc, Layout, System},
            cell::Cell,
        };
        thread_local! {
            static COUNT: Cell<u64> = const { Cell::new(0) };
        }
        pub fn count() -> u64 {
            COUNT.with(Cell::get)
        }
        struct Counting;
        // SAFETY: Every call is forwarded unchanged to the system allocator.
        unsafe impl GlobalAlloc for Counting {
            unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
                let _ = COUNT.try_with(|c| c.set(c.get() + 1));
                // SAFETY: The caller upholds `GlobalAlloc::alloc`'s contract.
                unsafe { System.alloc(layout) }
            }
            unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
                // SAFETY: `ptr` came from `alloc` above with this layout.
                unsafe { System.dealloc(ptr, layout) }
            }
            unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
                let _ = COUNT.try_with(|c| c.set(c.get() + 1));
                // SAFETY: The caller upholds `GlobalAlloc::realloc`'s contract.
                unsafe { System.realloc(ptr, layout, size) }
            }
        }
        #[global_allocator]
        static ALLOCATOR: Counting = Counting;
    }

    fn locked_kib() -> u64 {
        fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("VmLck:"))
            .and_then(|v| v.split_whitespace().next()?.parse().ok())
            .unwrap()
    }

    #[test]
    fn guard_locks_within_the_limit_and_reports_a_refusal() {
        let maps = "55d0-55e0 r--p 0 08:01 7 /opt/nerocore/bin/nerocore-daemon\n\
                    55e0-5600 r-xp 0 08:01 7 /opt/nerocore/bin/nerocore-daemon\n\
                    7f00-7f10 r-xp 0 08:01 9 /usr/lib/libc.so.6\n\
                    7f10-7f20 r--p 0 08:01 9 /usr/lib/libc.so.6\n\
                    7f20-7f30 r-xp 0 08:01 11 /usr/lib/libdbus-1.so.3\n\
                    7f30-7f40 r-xp 0 08:01 12 /usr/lib/ld-linux-x86-64.so.2\n\
                    7ffd-7fff rw-p 0 00:00 0 [stack]";
        assert_eq!(
            code_ranges(maps, Path::new("/opt/nerocore/bin/nerocore-daemon")),
            [
                (0x55d0, 0x10),
                (0x55e0, 0x20),
                (0x7f00, 0x10),
                (0x7f30, 0x10)
            ]
        );
        // The guard locks from its own thread, whose stack is 256 KiB.
        std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(|| {
                let mut guard = Guard::default();
                let before = locked_kib();
                let bytes = guard.lock().unwrap();
                let locked = locked_kib() - before;
                eprintln!(
                    "lock reported {} KiB; VmLck grew by {locked} KiB",
                    bytes >> 10
                );
                assert_eq!(bytes >> 10, locked);
                assert!(locked > 64 && locked < 8 << 10, "{locked} KiB");
                guard.unlock();
                assert_eq!(locked_kib(), before);
                let limit = process::getrlimit(process::Resource::Memlock);
                let lowered = process::Rlimit {
                    current: Some(64 << 10),
                    maximum: limit.maximum,
                };
                process::setrlimit(process::Resource::Memlock, lowered).unwrap();
                let refused = guard.lock();
                process::setrlimit(process::Resource::Memlock, limit).unwrap();
                let err = refused.unwrap_err();
                assert!(
                    err.contains("limit is 64 KiB") && err.contains("still works"),
                    "{err}"
                );
                assert_eq!(locked_kib(), before);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    /// Python processes that hold memory and sleep, in a transient scope of
    /// your systemd user session that the test creates for them. Dropping
    /// it ends that scope and nothing else.
    struct Workload {
        main: std::process::Child,
        scope: String,
        pids: Vec<u32>,
    }

    const WORKLOAD: &str = r#"
import os, subprocess, sys, time
count, mib, mixed = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3] == "1"
if mixed:
    subprocess.Popen(["sleep", "120"])
for _ in range(count - 1):
    if os.fork() == 0:
        break
data = b"\x01" * (mib << 20)
print(os.getpid(), flush=True)
time.sleep(120)
"#;

    impl Workload {
        fn start(name: &str, count: usize, mib: usize, mixed: bool) -> Option<Self> {
            use std::io::BufRead;
            let unit = format!("nerocore-test-{}-{name}", std::process::id());
            let mut main = std::process::Command::new("systemd-run")
                .args([
                    "--user",
                    "--scope",
                    "--slice=app.slice",
                    "--collect",
                    "--quiet",
                ])
                .arg(format!("--unit={unit}"))
                .args(["python3", "-c", WORKLOAD])
                .args([count.to_string(), mib.to_string()])
                .arg(if mixed { "1" } else { "0" })
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()?;
            let mut lines = std::io::BufReader::new(main.stdout.take()?).lines();
            let mut pids = Vec::new();
            for _ in 0..count {
                let Some(Ok(line)) = lines.next() else {
                    let _ = main.kill();
                    let _ = main.wait();
                    return None;
                };
                pids.push(line.trim().parse().ok()?);
            }
            let cgroup = fs::read_to_string(proc_dir(main.id()).join("cgroup")).ok()?;
            let scope = scope_in(&cgroup, &scope_parent())?.to_owned();
            assert!(scope.ends_with(&format!("/{unit}.scope")), "{scope}");
            Some(Self { main, scope, pids })
        }
        fn memory(&self) -> Option<u64> {
            fs::read_to_string(
                Path::new("/sys/fs/cgroup")
                    .join(&self.scope)
                    .join("memory.current"),
            )
            .ok()?
            .trim()
            .parse()
            .ok()
        }
    }

    impl Drop for Workload {
        fn drop(&mut self) {
            let dir = Path::new("/sys/fs/cgroup").join(&self.scope);
            if self.scope.contains("/nerocore-test-") {
                let _ = fs::write(dir.join("cgroup.kill"), "1");
            }
            let _ = self.main.kill();
            let _ = self.main.wait();
        }
    }

    fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> Duration {
        let start = std::time::Instant::now();
        while !done() {
            assert!(start.elapsed() < limit, "timed out after {limit:?}");
            std::thread::sleep(Duration::from_micros(200));
        }
        start.elapsed()
    }

    #[test]
    #[ignore = "creates transient scopes in your systemd user session and briefly uses 1 GiB; run with --ignored"]
    fn guard_ends_a_transient_scope_as_one_unit() {
        const COUNT: usize = 4;
        const MIB: usize = 256;
        let available = field_kib("MemAvailable:");
        if available < (4 << 20) + (COUNT * MIB) as u64 * 1024 {
            eprintln!("skipped: less than 5 GiB available");
            return;
        }
        let Some(first) = Workload::start("list", COUNT, MIB, false) else {
            eprintln!("skipped: systemd-run --user or python3 unavailable");
            return;
        };
        let exe = fs::read_link(proc_dir(first.pids[0]).join("exe")).unwrap();
        let mut guard = Guard::default();

        // The test's processes are listed with their scope.
        let mut list = Vec::new();
        guard.candidates(&mut list).unwrap();
        let mut ours: Vec<u32> = list
            .iter()
            .filter(|c| c.scope.as_deref() == Some(first.scope.as_str()))
            .inspect(|c| {
                assert_eq!(c.executable, exe);
                assert!(c.resident_bytes >= (MIB as u64) << 20);
            })
            .map(|c| c.identity.pid)
            .collect();
        let mut expected = first.pids.clone();
        ours.sort_unstable();
        expected.sort_unstable();
        assert_eq!(ours, expected);
        let mut members = guard.scope_members(&first.scope).unwrap();
        members.sort_unstable();
        assert_eq!(members, expected);

        // SIGTERM reaches every process in the scope.
        assert_eq!(guard.signal_scope(&first.scope, &exe, false), Ok(COUNT));
        let closed = wait_until(Duration::from_secs(5), || {
            !guard.scope_running(&first.scope)
        });
        eprintln!("SIGTERM to {COUNT} processes: scope empty after {closed:?}");
        drop(first);

        // Another program in the scope keeps it from being ended, and
        // nothing in it is signalled.
        let mixed = Workload::start("mixed", 2, 16, true).unwrap();
        let before = guard.scope_members(&mixed.scope).unwrap();
        assert_eq!(before.len(), 3);
        assert!(guard.signal_scope(&mixed.scope, &exe, true).is_err());
        assert!(guard.signal_scope(&mixed.scope, &exe, false).is_err());
        std::thread::sleep(Duration::from_millis(200));
        assert!(before.iter().all(|pid| alive(*pid)));
        drop(mixed);

        // SIGKILL ends the scope as one unit. Time how soon its memory
        // returns, with and without process_mrelease, and with the fallback
        // for kernels that have neither feature.
        for (label, cgroup_kill, mrelease) in [
            ("cgroup.kill and process_mrelease", true, true),
            ("cgroup.kill alone", true, false),
            ("SIGKILL to each process alone", false, false),
        ] {
            let mut calls = Vec::new();
            let mut released = Vec::new();
            let mut emptied = Vec::new();
            for round in 0..5 {
                let w = Workload::start(&format!("kill{round}"), COUNT, MIB, false).unwrap();
                guard.cgroup_kill = cgroup_kill;
                guard.mrelease = mrelease;
                let charged = w.memory().unwrap();
                assert!(charged >= ((COUNT * MIB) as u64) << 20, "{charged}");
                let start = std::time::Instant::now();
                assert_eq!(guard.signal_scope(&w.scope, &exe, true), Ok(COUNT));
                calls.push(start.elapsed());
                wait_until(Duration::from_secs(5), || {
                    w.memory().is_none_or(|m| m < charged / 10)
                });
                released.push(start.elapsed());
                wait_until(Duration::from_secs(5), || !guard.scope_running(&w.scope));
                emptied.push(start.elapsed());
                // The kernel has both features, so neither was turned off.
                assert_eq!((guard.cgroup_kill, guard.mrelease), (cgroup_kill, mrelease));
                drop(w);
            }
            let median = |v: &mut Vec<Duration>| {
                v.sort_unstable();
                v[v.len() / 2]
            };
            eprintln!(
                "{label}: {COUNT} x {MIB} MiB, median of 5: signal call {:?}, 90% of memory returned after {:?}, scope empty after {:?} (all: {released:?})",
                median(&mut calls),
                median(&mut released),
                median(&mut emptied),
            );
        }
    }

    fn field_kib(key: &str) -> u64 {
        fs::read_to_string("/proc/meminfo")
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|v| v.split_whitespace().next()?.parse().ok())
            .unwrap()
    }

    #[test]
    fn guard_checks_allocate_nothing_and_listing_is_bounded() {
        let mut guard = Guard::default();
        guard.memory().unwrap();
        guard.uncounted();
        let before = heap::count();
        for _ in 0..1000 {
            guard.memory().unwrap();
            guard.uncounted();
        }
        assert_eq!(heap::count() - before, 0, "memory checks allocate");
        let mut list = Vec::with_capacity(MAX_CANDIDATES);
        let pids: Vec<u32> = fs::read_dir("/proc")
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .collect();
        let scoped = pids.iter().filter(|p| app_scope(**p).is_some()).count() as u64;
        let before = heap::count();
        guard.candidates(&mut list).unwrap();
        let used = heap::count() - before;
        eprintln!(
            "listing {} candidates among {} processes, {scoped} in application scopes, took {used} allocations",
            list.len(),
            pids.len()
        );
        // Nothing per process outside application scopes, a few per scoped one.
        assert!(used <= 8 + 8 * scoped, "{used} allocations");
    }

    #[test]
    fn the_memory_of_every_process_is_read_without_allocating_for_each() {
        let status = "Name:\tmy app\nUid:\t0\t0\t0\t0\nRssAnon:\t 100 kB\n\
            RssFile:\t 5000 kB\nRssShmem:\t 7 kB\nVmSwap:\t 20 kB\n";
        let usage = usage_in(9, status).unwrap();
        assert_eq!((usage.pid, usage.uid), (9, 0));
        assert_eq!(&usage.name[..7], b"my app\0");
        // Mapped files come and go with the memory. Swapped memory does not.
        assert_eq!(usage.private_bytes, 120 << 10);
        assert_eq!(usage.shared_bytes, 7 << 10);
        assert_eq!(usage_in(2, "Name:\tkthreadd\nUid:\t0\t0\t0\t0\n"), None);

        let mut guard = Guard::default();
        let mut rows = Vec::with_capacity(MAX_CANDIDATES);
        let soon = super::super::now() + Duration::from_secs(30);
        let start = std::time::Instant::now();
        let before = heap::count();
        guard.usage(&mut rows, soon);
        let used = heap::count() - before;
        eprintln!(
            "{} processes in {:?}, {used} allocations",
            rows.len(),
            start.elapsed()
        );
        // Only a name that is cut inside a character needs a copy.
        assert!(used <= 8, "{used} allocations");
        let own = rows.iter().find(|r| r.pid == std::process::id()).unwrap();
        assert!(own.private_bytes > 0);
        // Out of time: whatever is missing is unknown.
        assert!(!guard.usage(&mut rows, Duration::ZERO));
        assert!(rows.is_empty());
    }

    #[test]
    fn guard_lists_only_eligible_processes_and_signals_by_identity() {
        let mut guard = Guard::default();
        let m = guard.memory().unwrap();
        assert!(m.total > 0 && m.available <= m.total && m.swap_free <= m.swap_total);
        // The decision path reads memory and lists candidates. Report its cost.
        let start = std::time::Instant::now();
        let runs = 5;
        let mut listed = 0;
        let mut list = Vec::new();
        for _ in 0..runs {
            guard.memory().unwrap();
            guard.candidates(&mut list).unwrap();
            listed = list.len();
        }
        eprintln!(
            "memory read and {listed} candidates listed in {:?} on average",
            start.elapsed() / runs
        );
        // Never lists itself, root or session processes, whatever the desktop.
        for c in list {
            assert_ne!(c.identity.pid, std::process::id());
            assert!(c.identity.pid > 1);
            // Only the program's own name counts. Other tests may run from a
            // folder with this name at the same time.
            let program = c.executable.file_name().unwrap().to_string_lossy();
            assert!(!program.starts_with("nerocore"), "{program}");
            assert!(
                !["systemd", "dbus-daemon", "dbus-broker", "pipewire"].contains(&c.name.as_str())
            );
        }
        // Signal only a child this test started, and only by its identity.
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let (row, _) = process_row(pid).unwrap();
        let target = GuardCandidate {
            identity: row.identity().unwrap(),
            parent_pid: None,
            name: "sleep".into(),
            executable: match row.executable {
                Metric::Value(p) => p,
                Metric::Missing(_) => panic!("unknown executable"),
            },
            resident_bytes: 0,
            oom_score: 0,
            scope: None,
        };
        assert!(guard.running(target.identity));
        let stale = GuardCandidate {
            identity: ProcessIdentity {
                start_ticks: target.identity.start_ticks + 1,
                ..target.identity
            },
            ..target.clone()
        };
        assert!(!guard.running(stale.identity));
        // In a desktop scope the stale identity is refused. Outside one, so is the real one.
        assert!(guard.signal(&stale, true).is_err());
        let scoped = app_scope(pid).is_some();
        assert_eq!(guard.signal(&target, false).is_ok(), scoped);
        if !scoped {
            child.kill().unwrap();
        }
        child.wait().unwrap();
        assert!(!guard.running(target.identity));
    }

    /// Rules with `track_children` need the whole line of parents. It used to
    /// end at the user manager, whose program is hidden, so that one such rule
    /// made recovery refuse every application.
    #[test]
    fn the_user_manager_ends_the_parents_and_other_hidden_programs_do_not() {
        use nerocore_engine::rules::{Denial, Target};
        let process = |pid: u32, parent: u32, exe: Option<&str>, owner: &str| {
            let mut p = ProcessMetrics::new(pid);
            p.start_ticks = Metric::Value(pid.into());
            p.parent_pid = Metric::Value(parent);
            p.owner_id = Metric::Value(owner.into());
            if let Some(exe) = exe {
                p.executable = Metric::Value(exe.into());
            }
            p
        };
        let policy = nerocore_engine::config::Config::parse(
            "version = 1\n\
             [[policy.rules]]\nname = 'app'\nexecutables = ['/app']\nactions = ['close']\n\
             [[policy.rules]]\nname = 'ide'\nexecutables = ['/ide']\nprotected = true\ntrack_children = true",
        )
        .unwrap()
        .policy;
        // systemd (10) > something (20) > the target (30).
        let resolve = |middle: ProcessMetrics, manager: u32| {
            let mut row = process(30, 20, Some("/app"), "1000");
            row.protection = Metric::Value(Protection::Unprotected);
            let tree = [middle, process(10, 1, None, "1000")];
            let (parents, complete) = ancestry(
                row.parent_pid,
                &row.owner_id,
                |pid| tree.iter().find(|p| p.pid == pid).cloned(),
                |pid| pid == manager,
            );
            let target = Target {
                identity: row.identity().unwrap(),
                row: &row,
                parents: &parents,
                complete,
            };
            policy.resolve(&target, "1000", 0).map(|r| r.name.clone())
        };
        let shell = || process(20, 10, Some("/shell"), "1000");
        assert_eq!(resolve(shell(), 10), Ok("app".into()));
        // Only the manager ends the search. Any other hidden program protects.
        assert_eq!(resolve(shell(), 0), Err(Denial::IncompleteAncestry));
        let hidden = process(20, 10, None, "1000");
        assert_eq!(resolve(hidden, 10), Err(Denial::IncompleteAncestry));
        let ide = process(20, 10, Some("/ide"), "1000");
        assert_eq!(resolve(ide, 10), Err(Denial::Protected));
        // Another user's process ends it, and a parent that is gone does not.
        assert_eq!(resolve(process(20, 10, None, "0"), 0), Ok("app".into()));
        let orphan = process(20, 99, Some("/shell"), "1000");
        assert_eq!(resolve(orphan, 10), Err(Denial::IncompleteAncestry));
    }

    #[test]
    fn only_the_group_of_the_user_manager_counts_as_the_manager() {
        let parent = "user.slice/user-7.slice/user@7.service/app.slice/";
        let group = |path: &str| in_manager_group(&format!("0::/{path}\n"), parent);
        assert!(group("user.slice/user-7.slice/user@7.service/init.scope"));
        for other in [
            "init.scope",
            "user.slice/user-8.slice/user@8.service/init.scope",
            "user.slice/user-7.slice/user@7.service/app.slice/init.scope",
            "user.slice/user-7.slice/user@7.service/init.scope/x",
            "user.slice/user-7.slice/session-2.scope",
            "",
        ] {
            assert!(!group(other), "{other}");
        }
    }

    #[test]
    fn ancestors_are_found_whether_or_not_they_are_candidates() {
        let mut guard = Guard::default();
        assert_eq!(guard.ancestor(1), Ok(None));
        let own = guard.ancestor(std::process::id()).unwrap().unwrap();
        assert_eq!(own.executable, std::env::current_exe().unwrap());
        assert_eq!(own.parent_pid, std::os::unix::process::parent_id());
        // Above the kernel's PID limit.
        assert!(guard.ancestor(4_194_305).is_err());
    }

    #[test]
    fn a_scope_with_groups_inside_is_never_ended_as_a_whole() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        assert!(whole_group(dir).is_err());
        fs::write(dir.join("cgroup.procs"), "12\n34\n").unwrap();
        // Nothing says that there are no groups inside.
        assert!(whole_group(dir).is_err());
        let stat = |n| format!("nr_descendants {n}\nnr_dying_descendants 0\n");
        fs::write(dir.join("cgroup.stat"), stat(0)).unwrap();
        assert_eq!(whole_group(dir), Ok(vec![12, 34]));
        fs::write(dir.join("cgroup.stat"), stat(1)).unwrap();
        assert!(whole_group(dir).is_err());
        // Its own processes are still found while the guard waits for them.
        assert_eq!(group_processes(dir), Ok(vec![12, 34]));
    }

    #[test]
    fn per_cpu_free_lists_are_counted_once() {
        let text = "Node 0, zone   Normal\n  pages free     155252\n        high     21764\n      nr_free_pages 155252\n  pagesets\n    cpu: 0\n              count:    1556\n              high:     1637\n              batch:    63\n              high_max: 35876\n  vm stats threshold: 64\n    cpu: 1\n              count:    1488\n              high:     1511\n";
        assert_eq!(listed_pages(text), 1556 + 1488);
        assert_eq!(listed_pages("  pagesets\n    cpu: 0\n   count: many\n"), 0);
        let mut guard = Guard::default();
        let total = guard.memory().unwrap().total;
        assert!(guard.uncounted() < total);
    }

    #[test]
    fn session_programs_stay_protected_after_an_upgrade() {
        let id = ProcessIdentity {
            pid: 4_194_305,
            start_ticks: 1,
        };
        let status = "State:\tS (sleeping)\nUid:\t7\t7\t7\t7\nCapEff:\t0000000000000000\n";
        for (exe, expected) in [
            ("/usr/bin/Xwayland", Protection::System),
            ("/usr/bin/Xwayland (deleted)", Protection::System),
            ("/usr/bin/niri", Protection::System),
            ("/usr/bin/swaylock", Protection::System),
            ("/usr/bin/i3lock (deleted)", Protection::System),
            ("/usr/bin/nerocore-gui (deleted)", Protection::NeroCore),
            ("/usr/bin/editor (deleted)", Protection::Unprotected),
        ] {
            let mut row = ProcessMetrics::new(id.pid);
            row.executable = Metric::Value(exe.into());
            assert_eq!(protected_in(id, &row, status, "7", true), expected, "{exe}");
        }
    }

    #[test]
    fn only_scopes_and_opened_apps_are_application_units() {
        let parent = "user.slice/user-1000.slice/user@1000.service/app.slice/";
        let find = |leaf: &str| scope_in(&format!("0::/{parent}{leaf}\n"), parent).is_some();
        let random = "2759a53ca22c46ea9c73f51b2de69c0d";
        assert!(find("app-browser-7.scope"));
        assert!(find(&format!("app-org.kde.kate@{random}.service")));
        assert!(find(&format!(r"app-my\x2dapp@{random}.service")));
        // The daemon's own service, `packaging/linux/nerocore.service`.
        assert!(!find(super::super::service::UNIT));
        // Names from Fedora 45 with KDE Plasma and Ubuntu 26.04 with GNOME.
        for other in [
            "app-org.kde.kdeconnect.daemon@autostart.service",
            "app-org.kde.discover.notifier@autostart.service",
            "dbus-:1.2-org.freedesktop.impl.portal.desktop.kwallet@0.service",
            "xdg-desktop-portal-gtk.service",
            "gnome-keyring-daemon.service",
            "ssh-agent.service",
            "dconf.service",
            ".scope",
        ] {
            assert!(!find(other), "{other}");
        }
        for wrong in [
            format!("app-@{random}.service"),
            format!("app-kate@{}.service", random.to_uppercase()),
            format!("app-kate@{}.service", &random[1..]),
            format!("app-kate@{random}0.service"),
            format!("kate@{random}.service"),
            format!("app-kate@{random}.service/tab(7).scope"),
            format!("app-x.slice/app-kate@{random}.service"),
        ] {
            assert!(!find(&wrong), "{wrong}");
        }
    }

    /// Ending one process must not make systemd end protected ones beside it,
    /// nor start the app again.
    #[test]
    fn services_must_end_like_a_scope() {
        let folder = tempfile::tempdir().unwrap();
        let mut services = Services {
            folder: folder.path().into(),
            known: Default::default(),
        };
        assert!(services.allow("a/app-x-1.scope"));
        assert!(!services.allow("a/missing.service"));
        // As KDE Plasma 6.8 writes it.
        let kde = "[Service]\nType=simple\nExitType=cgroup\nSlice=app.slice\n";
        let env = "Environment=\"A=ExitType=main\" \"B=Restart=always\"\n";
        for (name, text, allowed) in [
            ("kde", format!("{kde}{env}"), true),
            ("never", format!("{kde}Restart=no\n"), true),
            ("default", kde.replace("ExitType=cgroup\n", ""), false),
            ("main", kde.replace("cgroup", "main"), false),
            ("both", format!("{kde}ExitType=main\n"), false),
            ("always", format!("{kde}Restart=always\n"), false),
            ("failure", format!("{kde}Restart=on-failure\n"), false),
            ("env", "Environment=\"X=\n".into(), false),
            ("large", format!("{kde}{}", "#".repeat(256 << 10)), false),
        ] {
            fs::write(folder.path().join(name), text).unwrap();
            assert_eq!(services.allow(&format!("a/{name}")), allowed, "{name}");
        }
    }

    #[test]
    fn guard_support_explains_what_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let (cgroup, proc) = (root.path().join("cgroup"), root.path().join("proc"));
        fs::create_dir_all(&cgroup).unwrap();
        // Names above the kernel's PID limit never belong to a process.
        for pid in ["4194305", "4194306", "self", "sys"] {
            fs::create_dir_all(proc.join(pid)).unwrap();
        }
        let support = |proc: &Path| guard_support(&cgroup, proc, &Policy::default());
        let missing = |support: GuardSupport, why: &str| match support {
            GuardSupport::Missing(text) => assert!(text.contains(why), "{text}"),
            other => panic!("{other:?}"),
        };
        missing(support(&proc), "cgroup v2");
        fs::write(cgroup.join("cgroup.controllers"), "memory pids").unwrap();
        missing(support(&root.path().join("missing")), "unreadable");
        let idle = GuardSupport::Idle(NO_TARGET.into());
        assert_eq!(support(&proc), idle);
        // This test is NeroCore's own program, which the guard never ends. It
        // may run in a scope, for example that of a terminal.
        let own = proc.join(std::process::id().to_string());
        fs::create_dir(own).unwrap();
        assert_eq!(support(&proc), idle);
    }
}
