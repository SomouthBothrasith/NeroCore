//! The optional systemd user service, `packaging/linux/nerocore.service`.
use rustix::process::geteuid;
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub const UNIT: &str = "nerocore.service";

/// Folders the daemon derives from the environment, with their defaults.
const FOLDERS: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", ".config"),
    ("XDG_STATE_HOME", ".local/state"),
    ("XDG_CACHE_HOME", ".cache"),
    ("XDG_DATA_HOME", ".local/share"),
];

/// The service that runs this installation's daemon.
#[derive(Debug)]
pub struct Service {
    /// `systemctl`, or a stand-in for tests.
    systemctl: Vec<OsString>,
}

/// The parts of `systemctl show` that matter here.
#[derive(Debug, Default)]
struct State {
    load: String,
    active: String,
    sub: String,
    pid: u32,
    /// The unit file changed since systemd read it.
    stale: bool,
    /// The program, if the unit runs exactly one.
    program: Option<PathBuf>,
}

/// The session bus, if the runtime folder is the one of this user's login.
fn bus(uid: u32, env: impl Fn(&str) -> Option<OsString>) -> Result<OsString, String> {
    let runtime = format!("/run/user/{uid}");
    if env("XDG_RUNTIME_DIR").is_none_or(|p| Path::new(&p) != Path::new(&runtime)) {
        return Err(format!("XDG_RUNTIME_DIR is not {runtime}"));
    }
    let bus = env("DBUS_SESSION_BUS_ADDRESS")
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| format!("unix:path=/run/user/{uid}/bus").into());
    // A trailing GUID identifies the bus instance, not another address.
    Ok(match bus.to_str().and_then(|b| b.split_once(",guid=")) {
        Some((address, _)) => address.into(),
        None => bus,
    })
}

/// Home folder and session bus, if every other path is at its default.
/// Otherwise the service and this client could mean different daemons.
fn session(
    uid: u32,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<(PathBuf, OsString), String> {
    // The same rule as the `directories` crate: relative paths do not count.
    let path = |name| env(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let home = path("HOME").ok_or("HOME is not set")?;
    let bus = bus(uid, &env)?;
    for (name, default) in FOLDERS {
        if path(name).is_some_and(|p| p != home.join(default)) {
            return Err(format!("{name} is not the default"));
        }
    }
    Ok((home, bus))
}

/// Check that `systemctl` reaches the user manager of this session.
pub(super) fn same_manager(
    systemctl: &[OsString],
    uid: u32,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<(), String> {
    let ours = bus(uid, env)?;
    let theirs = manager_environment(systemctl)?;
    let theirs = bus(uid, |name| variable(&theirs, name))
        .map_err(|e| format!("in the systemd user manager, {e}"))?;
    if ours != theirs {
        return Err("the systemd user manager has a different session bus".into());
    }
    Ok(())
}

fn manager_environment(systemctl: &[OsString]) -> Result<String, String> {
    user(systemctl, &["show-environment"])
        .map_err(|e| format!("the systemd user manager is not available: {e}"))
}

fn variable(environment: &str, name: &str) -> Option<OsString> {
    environment.lines().find_map(|l| {
        let value = l.strip_prefix(name)?.strip_prefix('=')?;
        Some(value.into())
    })
}

/// Output of one `systemctl --user` call.
pub(super) fn user(systemctl: &[OsString], args: &[&str]) -> Result<String, String> {
    let options = ["--user", "--no-pager", "--no-ask-password"];
    call(systemctl, "systemctl", &[&options, args].concat())
}

/// Output of one systemd tool. It has its own timeouts, but a client must not
/// wait that long for a user manager that hangs.
pub(super) fn call(program: &[OsString], name: &str, args: &[&str]) -> Result<String, String> {
    let child = Command::new(&program[0])
        .args(&program[1..])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {name} ({e})"))?;
    let (done, result) = mpsc::sync_channel(1);
    thread::spawn(move || done.send(child.wait_with_output()));
    let output = result
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| format!("{name} did not answer"))?
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        let text = String::from_utf8_lossy(&output.stderr);
        let line = text.lines().next().unwrap_or("it failed without a message");
        return Err(line.trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The service, if it is safe to use for the daemon at `exe`. The error says
/// why the daemon must be started directly. With `reload`, systemd first reads
/// a unit file that an update replaced. That does not disturb what runs.
pub(crate) fn find(exe: &Path, reload: bool) -> Result<Service, String> {
    choose(
        vec!["systemctl".into()],
        exe,
        geteuid().as_raw(),
        |name: &str| std::env::var_os(name),
        reload,
    )
}

fn choose(
    systemctl: Vec<OsString>,
    exe: &Path,
    uid: u32,
    env: impl Fn(&str) -> Option<OsString>,
    reload: bool,
) -> Result<Service, String> {
    // Check the paths first. With overrides, systemctl may reach a user
    // manager that has nothing to do with this client.
    let ours = session(uid, env)?;
    let service = Service { systemctl };
    let theirs = manager_environment(&service.systemctl)?;
    let theirs = session(uid, |name| variable(&theirs, name))
        .map_err(|e| format!("in the systemd user manager, {e}"))?;
    if ours != theirs {
        return Err("the systemd user manager has a different HOME or session bus".into());
    }
    let mut state = service.show()?;
    if reload && state.stale {
        service.run(&["daemon-reload"])?;
        state = service.show()?;
    }
    if state.load != "loaded" {
        return Err(format!("{UNIT} is {}", state.load));
    }
    let same = |a: &Path, b: &Path| {
        fs::canonicalize(a).is_ok_and(|a| fs::canonicalize(b).is_ok_and(|b| a == b))
    };
    if !state.program.is_some_and(|p| same(&p, exe)) {
        return Err(format!("{UNIT} does not run {}", exe.display()));
    }
    Ok(service)
}

/// Whether `pid` belongs to the service's control group.
pub(crate) fn contains(pid: u32) -> Option<bool> {
    fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .map(|text| in_service(&text))
}

fn in_service(cgroup: &str) -> bool {
    cgroup
        .lines()
        .any(|l| l.rsplit_once('/').is_some_and(|(_, leaf)| leaf == UNIT))
}

impl Service {
    fn run(&self, args: &[&str]) -> Result<String, String> {
        user(&self.systemctl, args)
    }

    fn show(&self) -> Result<State, String> {
        let text = self.run(&[
            "show",
            UNIT,
            "--property=LoadState,ActiveState,SubState,MainPID,NeedDaemonReload,ExecStart",
        ])?;
        let mut state = State::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
            match key {
                "LoadState" => state.load = value.into(),
                "ActiveState" => state.active = value.into(),
                "SubState" => state.sub = value.into(),
                "MainPID" => state.pid = value.parse().unwrap_or(0),
                "NeedDaemonReload" => state.stale = value == "yes",
                // ExecStart={ path=/bin/x ; argv[]=/bin/x ; … }, once per command.
                "ExecStart" => {
                    let mut paths = value.split("{ path=").skip(1);
                    state.program = match (paths.next(), paths.next()) {
                        (Some(p), None) => p.split_once(" ; ").map(|(p, _)| p.into()),
                        _ => None,
                    };
                }
                _ => {}
            }
        }
        Ok(state)
    }

    pub(crate) fn start(&self) -> io::Result<()> {
        // A daemon that was just asked to stop closes its socket shortly
        // before it exits. Starting a unit that is still active does nothing.
        let deadline = Instant::now() + Duration::from_secs(3);
        while self
            .show()
            .is_ok_and(|s| matches!(s.active.as_str(), "active" | "deactivating"))
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(50));
        }
        // The start limit is for crashes. It must not refuse the user.
        let _ = self.run(&["reset-failed", UNIT]);
        self.run(&["start", UNIT]).map(drop).map_err(|e| {
            io::Error::other(format!(
                "systemd could not start {UNIT} ({e}). Run 'journalctl --user -u {UNIT}' for details"
            ))
        })
    }

    pub(crate) fn pid(&self) -> io::Result<Option<u32>> {
        let state = self.show().map_err(io::Error::other)?;
        match (state.active.as_str(), state.sub.as_str()) {
            ("active", _) if state.pid != 0 => Ok(Some(state.pid)),
            ("activating", sub) if !sub.starts_with("auto-restart") => Ok(None),
            (active, sub) => Err(io::Error::other(format!(
                "daemon exited during startup ({UNIT} is {active}, {sub}). Run 'journalctl --user -u {UNIT}' for details"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV: [(&str, &str); 3] = [
        ("HOME", "/home/test"),
        ("XDG_RUNTIME_DIR", "/run/user/1234"),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1234/bus"),
    ];

    /// A `systemctl` that logs its arguments and prints prepared answers. It
    /// is run through `sh`, so no test executes a file it has just written.
    struct Fake {
        dir: tempfile::TempDir,
        exe: PathBuf,
    }

    impl Fake {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let exe = dir.path().join("nerocore-daemon");
            fs::write(&exe, "").unwrap();
            let fake = Self { dir, exe };
            // `show` prints show.1, show.2 and so on, then repeats the last.
            fake.write(
                "systemctl",
                r#"cd "$(dirname "$0")" || exit 9
[ "$1 $2 $3" = "--user --no-pager --no-ask-password" ] || exit 9
shift 3
echo "$*" >>log
case $1 in
show-environment) [ -f env ] || { echo "Failed to connect to bus" >&2; exit 1; }; cat env ;;
show)
    n=$(($(cat count 2>/dev/null || echo 0) + 1))
    [ -f "show.$n" ] && echo "$n" >count || n=$(cat count)
    cat "show.$n" ;;
start) [ ! -f refuse ] || { cat refuse >&2; exit 1; } ;;
reset-failed) exit 1 ;;
esac
"#,
            );
            fake.environment(&ENV);
            fake.states(&[("inactive", "dead", 0)]);
            fake
        }
        fn write(&self, name: &str, text: &str) {
            fs::write(self.dir.path().join(name), text).unwrap();
        }
        fn environment(&self, env: &[(&str, &str)]) {
            let text: String = env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
            self.write("env", &text);
        }
        fn states(&self, states: &[(&str, &str, u32)]) {
            let _ = fs::remove_file(self.dir.path().join("count"));
            for (i, (active, sub, pid)) in states.iter().enumerate() {
                let exe = self.exe.display();
                self.write(
                    &format!("show.{}", i + 1),
                    &format!("LoadState=loaded\nActiveState={active}\nSubState={sub}\nMainPID={pid}\nExecStart={{ path={exe} ; argv[]={exe} ; ignore_errors=no ; pid=0 }}\n"),
                );
            }
        }
        fn choose(&self, env: &[(&str, &str)]) -> Result<Service, String> {
            let systemctl = vec!["sh".into(), self.dir.path().join("systemctl").into()];
            choose(
                systemctl,
                &self.exe,
                1234,
                |name| {
                    let (_, value) = env.iter().rev().find(|(k, _)| *k == name)?;
                    Some(value.into())
                },
                true,
            )
        }
        fn log(&self) -> String {
            fs::read_to_string(self.dir.path().join("log")).unwrap_or_default()
        }
        fn starts(&self) -> usize {
            self.log()
                .lines()
                .filter(|l| *l == "start nerocore.service")
                .count()
        }
    }

    #[test]
    fn an_installed_daemon_uses_the_service() {
        let fake = Fake::new();
        fake.choose(&ENV).unwrap();
        assert_eq!(fake.starts(), 0, "choosing must not start anything");
        // Defaults written out, a missing bus address and a bus GUID agree
        // with the manager.
        fake.choose(&[ENV[0], ENV[1], ("XDG_CONFIG_HOME", "/home/test/.config/")])
            .unwrap();
        let guid = "unix:path=/run/user/1234/bus,guid=0af1";
        fake.choose(&[ENV[0], ENV[1], ("DBUS_SESSION_BUS_ADDRESS", guid)])
            .unwrap();
        // The unit may name the program through a symbolic link.
        let link = fake.dir.path().join("link");
        std::os::unix::fs::symlink(&fake.exe, &link).unwrap();
        let show = fs::read_to_string(fake.dir.path().join("show.1")).unwrap();
        fake.write(
            "show.1",
            &show.replace(fake.exe.to_str().unwrap(), link.to_str().unwrap()),
        );
        fake.choose(&ENV).unwrap();
    }

    #[test]
    fn a_unit_that_an_update_replaced_is_read_again() {
        let fake = Fake::new();
        let old = fs::read_to_string(fake.dir.path().join("show.1"))
            .unwrap()
            .replace(fake.exe.to_str().unwrap(), "/old/nerocore-daemon");
        let new = fs::read_to_string(fake.dir.path().join("show.1")).unwrap();
        let reset = || {
            let _ = fs::remove_file(fake.dir.path().join("count"));
            fake.write("log", "");
            fake.write("show.1", &format!("{old}NeedDaemonReload=yes\n"));
            fake.write("show.2", &format!("{new}NeedDaemonReload=no\n"));
        };
        reset();
        fake.choose(&ENV).unwrap();
        assert_eq!(fake.log().matches("daemon-reload\n").count(), 1);
        // A check, as in the doctor, changes nothing.
        reset();
        let systemctl = vec!["sh".into(), fake.dir.path().join("systemctl").into()];
        let env = |name: &str| ENV.iter().find(|e| e.0 == name).map(|e| e.1.into());
        choose(systemctl, &fake.exe, 1234, env, false).unwrap_err();
        assert!(!fake.log().contains("daemon-reload"));
        // Nor does a start with a current unit.
        fake.write("show.1", &new);
        fake.choose(&ENV).unwrap();
        assert!(!fake.log().contains("daemon-reload"));
    }

    #[test]
    fn overridden_paths_never_reach_the_user_manager() {
        let fake = Fake::new();
        for (name, value) in [
            ("XDG_CONFIG_HOME", "/tmp/x"),
            ("XDG_STATE_HOME", "/tmp/x"),
            ("XDG_CACHE_HOME", "/tmp/x"),
            ("XDG_DATA_HOME", "/tmp/x"),
            ("XDG_RUNTIME_DIR", "/tmp/x"),
            ("XDG_RUNTIME_DIR", ""),
            ("HOME", ""),
        ] {
            let mut env = ENV.to_vec();
            env.push((name, value));
            let reason = fake.choose(&env).unwrap_err();
            assert!(reason.contains(name), "{reason}");
        }
        assert_eq!(fake.log(), "", "systemctl was called");
    }

    #[test]
    fn a_different_session_starts_directly() {
        let fake = Fake::new();
        for (name, value) in [
            ("HOME", "/tmp/x"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/tmp/x"),
        ] {
            let mut env = ENV.to_vec();
            env.push((name, value));
            assert!(fake.choose(&env).unwrap_err().contains("different"));
        }
        // An override that only the service would see.
        fake.environment(&[ENV[0], ENV[1], ("XDG_CONFIG_HOME", "/srv/config")]);
        assert!(
            fake.choose(&ENV)
                .unwrap_err()
                .contains("XDG_CONFIG_HOME is not")
        );
        assert_eq!(fake.starts(), 0);
    }

    #[test]
    fn a_missing_manager_or_foreign_unit_starts_directly() {
        let fake = Fake::new();
        let show = fs::read_to_string(fake.dir.path().join("show.1")).unwrap();
        let exe = fake.exe.to_str().unwrap();
        let other = fake.dir.path().join("other");
        fs::write(&other, "").unwrap();
        for (text, expected) in [
            (show.replace("=loaded", "=not-found"), "is not-found"),
            (show.replace("=loaded", "=masked"), "is masked"),
            (show.replace(exe, other.to_str().unwrap()), "does not run"),
            (
                show.replace(exe, "/missing/nerocore-daemon"),
                "does not run",
            ),
            (
                show.replace("pid=0 }", &format!("pid=0 }} {{ path={exe} ; }}")),
                "does not run",
            ),
        ] {
            fake.write("show.1", &text);
            let reason = fake.choose(&ENV).unwrap_err();
            assert!(reason.contains(expected), "{reason}");
        }
        fs::remove_file(fake.dir.path().join("env")).unwrap();
        let reason = fake.choose(&ENV).unwrap_err();
        assert!(reason.contains("Failed to connect to bus"), "{reason}");
        let absent = vec!["/nonexistent/systemctl".into()];
        let env = |name: &str| ENV.iter().find(|e| e.0 == name).map(|e| e.1.into());
        let reason = choose(absent, &fake.exe, 1234, env, true).unwrap_err();
        assert!(reason.contains("could not run systemctl"), "{reason}");
        assert_eq!(fake.starts(), 0);
    }

    #[test]
    fn start_waits_for_a_stopping_daemon_and_clears_the_start_limit() {
        let fake = Fake::new();
        let service = fake.choose(&ENV).unwrap();
        fake.states(&[
            ("active", "running", 41),
            ("deactivating", "stop-sigterm", 41),
            ("inactive", "dead", 0),
        ]);
        fake.write("log", "");
        service.start().unwrap();
        let log = fake.log();
        let calls: Vec<_> = log.lines().collect();
        assert_eq!(calls.len(), 5, "{log}");
        assert!(calls[..3].iter().all(|c| c.starts_with("show ")), "{log}");
        assert_eq!(
            calls[3..],
            ["reset-failed nerocore.service", "start nerocore.service"]
        );
        fake.write("refuse", "Unit is masked.\nMore text.\n");
        let error = service.start().unwrap_err().to_string();
        assert!(
            error.contains("(Unit is masked.)") && error.contains("journalctl"),
            "{error}"
        );
    }

    #[test]
    fn the_main_pid_replaces_the_child_check() {
        let fake = Fake::new();
        let service = fake.choose(&ENV).unwrap();
        fake.states(&[("activating", "start", 0), ("active", "running", 42)]);
        assert_eq!(service.pid().unwrap(), None);
        assert_eq!(service.pid().unwrap(), Some(42));
        for state in [
            ("activating", "auto-restart", 0),
            ("activating", "auto-restart-queued", 0),
            ("failed", "failed", 0),
            ("inactive", "dead", 0),
        ] {
            fake.states(&[state]);
            let error = service.pid().unwrap_err().to_string();
            assert!(error.contains("exited during startup"), "{error}");
        }
    }

    #[test]
    fn the_control_group_shows_the_service() {
        let user = "/user.slice/user-1000.slice/user@1000.service/app.slice";
        assert!(in_service(&format!("0::{user}/nerocore.service\n")));
        assert!(in_service(&format!(
            "4:memory:/\n1:name=systemd:{user}/nerocore.service\n"
        )));
        for other in [
            "app-kitty-7.scope",
            "my-nerocore.service",
            "nerocore.service/x",
        ] {
            assert!(!in_service(&format!("0::{user}/{other}\n")), "{other}");
        }
        assert_eq!(contains(std::process::id()), Some(false));
    }
}
