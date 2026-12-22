//! Offline install and lifecycle check for a locally built release archive.
//! Run inside a fresh network namespace. See CONTRIBUTING.md.
//!
//!   linux_package ARCHIVE                    install, use and remove. Needs Xvfb.
//!   linux_package --upgrade ARCHIVE OLD...   update from each old archive and
//!                                            go back. Needs no display.
//!   linux_package --upgrade-service ARCHIVE OLD...
//!       The same with the real systemd user service. It uses the home folder
//!       and refuses to run outside a container. See test-service.sh.
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("This check needs Linux, a private network namespace and Xvfb.");
}

#[cfg(target_os = "linux")]
fn main() {
    linux::run()
}

#[cfg(target_os = "linux")]
mod linux {
    use nerocore_engine::{config::Config, metrics::Metric};
    use nerocore_ipc::Status;
    use serde_json::Value;
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        os::unix::{fs::PermissionsExt, net::UnixStream},
        path::{Path, PathBuf},
        process::{Child, Command, Stdio},
        thread::sleep,
        time::{Duration, Instant},
    };

    fn wait_for(label: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !ready() {
            assert!(Instant::now() < deadline, "timeout waiting for {label}");
            sleep(Duration::from_millis(80));
        }
    }

    fn checked(cmd: &mut Command) -> Vec<u8> {
        let output = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
        assert!(
            output.status.success(),
            "{cmd:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    struct Fixture {
        work: tempfile::TempDir,
        home: PathBuf,
        prefix: PathBuf,
        /// Use the systemd user service of a disposable container.
        service: bool,
    }
    impl Fixture {
        /// An empty home. Nothing is installed yet.
        fn new(service: bool) -> Self {
            let work = tempfile::Builder::new()
                .prefix("nm-")
                .tempdir_in("/tmp")
                .unwrap();
            let home = if service {
                assert!(
                    Path::new("/.dockerenv").exists(),
                    "the service check is only for a disposable container"
                );
                PathBuf::from(std::env::var_os("HOME").unwrap())
            } else {
                work.path().to_owned()
            };
            let f = Self {
                prefix: home.join(".local"),
                work,
                home,
                service,
            };
            assert!(!f.prefix.join("bin/nerocore").exists() && !f.config().exists());
            if !service {
                let run = f.home.join("run");
                fs::create_dir(&run).unwrap();
                fs::set_permissions(run, fs::Permissions::from_mode(0o700)).unwrap();
            }
            f
        }

        fn config(&self) -> PathBuf {
            let folder = if self.service { ".config" } else { "config" };
            self.home.join(folder).join("nerocore/config.toml")
        }
        fn state(&self) -> PathBuf {
            let folder = if self.service {
                ".local/state"
            } else {
                "state"
            };
            self.home.join(folder).join("nerocore")
        }

        /// Check and unpack an archive into `folder`. Returns its folder.
        fn unpack(&self, archive: &Path, folder: &str) -> PathBuf {
            let archive = fs::canonicalize(archive).unwrap();
            let name = archive.file_name().unwrap().to_str().unwrap();
            checked(
                Command::new("sha256sum")
                    .current_dir(archive.parent().unwrap())
                    .args(["-c", &format!("{name}.sha256")]),
            );
            // Archives of two versions can have the same name before a release.
            let root = self.work.path().join(folder);
            fs::create_dir(&root).unwrap();
            checked(
                Command::new("tar")
                    .current_dir(&root)
                    .arg("-xzf")
                    .arg(&archive),
            );
            root.join(name.strip_suffix(".tar.gz").unwrap())
        }

        fn command(&self, exe: impl AsRef<Path>) -> Command {
            let mut cmd = Command::new(exe.as_ref());
            let home = &self.home;
            cmd.env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", home)
                .stdin(Stdio::null());
            if self.service {
                let runtime = std::env::var_os("XDG_RUNTIME_DIR");
                cmd.env("XDG_RUNTIME_DIR", runtime.expect("XDG_RUNTIME_DIR"));
                return cmd;
            }
            cmd.env("XDG_RUNTIME_DIR", home.join("run"))
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_CACHE_HOME", home.join("cache"))
                .env("XDG_STATE_HOME", home.join("state"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
            cmd
        }

        fn cli(&self, args: &[&str]) -> Command {
            let mut cmd = self.command(self.prefix.join("bin/nerocore"));
            cmd.args(args);
            cmd
        }

        /// JSON of any version.
        fn json(&self, args: &[&str]) -> Value {
            serde_json::from_slice(&checked(self.cli(&["--json"]).args(args))).unwrap()
        }

        /// Exit code and all output of a command that may fail.
        fn attempt(&self, args: &[&str]) -> (Option<i32>, String) {
            let output = self.cli(args).output().unwrap();
            let text = [output.stdout, output.stderr].concat();
            (output.status.code(), String::from_utf8(text).unwrap())
        }

        fn status(&self) -> Status {
            serde_json::from_slice(&checked(&mut self.cli(&["--json", "status"]))).unwrap()
        }

        fn dashboard_number(&self, command: &str) -> Option<u32> {
            let mut socket =
                UnixStream::connect(self.home.join("run/nerocore/dashboard.sock")).ok()?;
            socket.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
            writeln!(socket, "{command}").ok()?;
            let mut line = String::new();
            BufReader::new(socket).read_line(&mut line).ok()?;
            line.trim().parse().ok()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            // Reap only clients and the daemon in this fixture, even on a failed assertion.
            if self.prefix.join("bin/nerocore").exists() {
                let _ = self
                    .command(self.prefix.join("bin/nerocore-gui"))
                    .arg("--quit")
                    .output();
                let _ = self.cli(&["daemon", "stop", "--yes"]).output();
            }
        }
    }

    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    pub fn run() {
        assert!(
            fs::read_to_string("/proc/net/dev")
                .unwrap()
                .lines()
                .skip(2)
                .all(|line| line.trim_start().starts_with("lo:")),
            "run in an empty network namespace"
        );
        let args: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
        match &args[..] {
            [archive] => install(archive),
            [mode, new, old @ ..] if mode == Path::new("--upgrade") && !old.is_empty() => {
                old.iter().for_each(|old| upgrade(new, old, false))
            }
            [mode, new, old @ ..] if mode == Path::new("--upgrade-service") && !old.is_empty() => {
                old.iter().for_each(|old| upgrade(new, old, true))
            }
            _ => panic!("usage: linux_package [--upgrade | --upgrade-service] ARCHIVE [OLD...]"),
        }
    }

    /// Every setting in `old` has the same value in `new`.
    fn assert_kept(old: &Value, new: &Value, at: &str) {
        match (old, new) {
            (Value::Object(old), Value::Object(new)) => {
                for (key, value) in old {
                    let at = format!("{at}.{key}");
                    assert_kept(value, new.get(key).expect(&at), &at);
                }
            }
            _ => assert_eq!(old, new, "{at} changed"),
        }
    }

    fn in_service(pid: u64) -> bool {
        let groups = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
        groups.trim_end().ends_with("/nerocore.service")
    }

    /// Replace the programs and the service file as a package manager does: it
    /// asks nobody, and systemd does not hear about it.
    fn replace(f: &Fixture, new: &Path) {
        let put = |target: PathBuf, content: &[u8], mode: u32| {
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            let copy = target.with_extension("new");
            fs::write(&copy, content).unwrap();
            fs::set_permissions(&copy, fs::Permissions::from_mode(mode)).unwrap();
            fs::rename(copy, target).unwrap();
        };
        let bin = f.prefix.join("bin");
        for program in [
            "nerocore",
            "nerocore-daemon",
            "nerocore-gui",
            "nerocore-agent",
        ] {
            let content = fs::read(new.join("bin").join(program)).unwrap();
            put(bin.join(program), &content, 0o755);
        }
        let unit = Path::new("share/systemd/user/nerocore.service");
        let content = fs::read_to_string(new.join(unit)).unwrap();
        let content = content.replace("@BINDIR@", bin.to_str().unwrap());
        let content = content + "Environment=NEROCORE_TEST=updated\n";
        put(f.prefix.join(unit), content.as_bytes(), 0o644);
    }

    /// Install the old version, use it, update while it runs, then go back.
    fn upgrade(new: &Path, old: &Path, service: bool) {
        let f = Fixture::new(service);
        let (new, old) = (f.unpack(new, "new"), f.unpack(old, "old"));
        let config = f.config();
        let bytes = |path: &Path| fs::read_to_string(path).unwrap();
        // All journal files with their content, the oldest first.
        let journals = |kind: &str| -> String {
            let dir = f.state().join(kind);
            // The warning audit starts with the first warning.
            let entries = fs::read_dir(dir).into_iter().flatten();
            let mut files: Vec<_> = entries.map(|e| e.unwrap().path()).collect();
            files.sort();
            files.iter().map(|p| bytes(p)).collect()
        };

        checked(&mut f.command(old.join("install.sh")));
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(
            &config,
            "version = 1\n[notifications]\nenabled = false\n[history]\nretention_days = 30\n[ui]\ntheme = \"light\"\n",
        )
        .unwrap();
        checked(&mut f.cli(&["daemon", "start"]));
        checked(&mut f.cli(&["protect", "/opt/sample/editor"]));
        checked(&mut f.cli(&[
            "rules",
            "add",
            "--name",
            "browser",
            "--exe",
            "/opt/sample/browser",
            "--soft-mib",
            "4096",
            "--action",
            "close",
            "--yes",
        ]));
        checked(&mut f.cli(&["guard", "set", "--term-percent", "3"]));
        let settings = f.json(&["config", "show"]);
        let saved = bytes(&config);
        let pid = f.json(&["status"])["pid"].as_u64().unwrap();
        let output = f.command(new.join("install.sh")).output().unwrap();
        assert!(!output.status.success(), "installed over a running daemon");
        assert!(String::from_utf8_lossy(&output.stderr).contains("daemon stop"));

        // Version 0.1.0 came without the service.
        let unit = "share/systemd/user/nerocore.service";
        assert_eq!(in_service(pid), service && old.join(unit).exists());
        replace(&f, &new);
        let exe = fs::read_link(format!("/proc/{pid}/exe")).unwrap();
        assert!(exe.to_str().unwrap().ends_with(" (deleted)"));
        let message = "NeroCore was updated. Restart monitoring to finish.";
        for command in [&["status"][..], &["history"], &["daemon", "start"]] {
            let (code, text) = f.attempt(command);
            assert!(
                code == Some(3) && text.contains(message),
                "{command:?}: {text}"
            );
        }
        assert_eq!(f.attempt(&["daemon", "restart"]).0, Some(4));
        assert!(Path::new(&format!("/proc/{pid}")).exists(), "not confirmed");
        // What a package tells its users, after the confirmation.
        checked(f.command(f.prefix.join("bin/nerocore-gui")).arg("--quit"));
        checked(&mut f.cli(&["daemon", "restart", "--yes"]));
        wait_for("the end of the old daemon", || {
            !Path::new(&format!("/proc/{pid}")).exists()
        });
        let status = f.status();
        let now = u64::from(status.pid);
        assert!(now != pid && !status.config_fallback);
        assert!(!status.guard.enabled);
        assert_eq!(in_service(now), service);
        if service {
            // systemd did not keep the old unit.
            let environment = fs::read(format!("/proc/{now}/environ")).unwrap();
            let mut variables = environment.split(|b| *b == 0);
            assert!(variables.any(|v| v == b"NEROCORE_TEST=updated"));
        }

        // The normal way, with everything that belongs to the installation.
        checked(&mut f.cli(&["daemon", "stop", "--yes"]));
        let before = [journals("history"), journals("logs/audit")];
        assert!(before[0].contains("Observation"));
        checked(&mut f.command(new.join("install.sh")));
        checked(&mut f.cli(&["daemon", "start"]));
        let now = f.json(&["config", "show"]);
        assert_kept(&settings, &now, "config");
        for (section, setting) in [
            ("automation", "enabled"),
            ("automation", "allow_termination"),
            ("guard", "enabled"),
            ("incidents", "enabled"),
        ] {
            assert_eq!(now[section][setting], false, "{section}.{setting}");
        }
        assert_eq!(now["automation"]["dry_run"], true);
        assert_eq!(bytes(&config), saved, "the update wrote the settings");
        let rules = f.json(&["rules", "list"]);
        assert_eq!(rules["policy"]["protected"][0], "/opt/sample/editor");
        assert_eq!(rules["policy"]["rules"][0]["actions"][0], "close");
        checked(&mut f.cli(&["protect", "/opt/sample/later"]));
        checked(&mut f.cli(&["daemon", "stop", "--yes"]));
        let after = [journals("history"), journals("logs/audit")];
        assert!(after[0].starts_with(&before[0]) && after[1].starts_with(&before[1]));

        // Going back.
        let saved = bytes(&config);
        checked(&mut f.command(old.join("install.sh")));
        checked(&mut f.cli(&["daemon", "start"]));
        assert_eq!(f.json(&["status"])["config_fallback"], false);
        let rules = f.json(&["rules", "list"]);
        assert_eq!(
            rules["policy"]["protected"],
            serde_json::json!(["/opt/sample/editor", "/opt/sample/later"])
        );
        assert_kept(
            &f.json(&["config", "show"]),
            &now_with(&now, &rules),
            "config",
        );
        // The new client can also only stop the old daemon.
        let pid = f.json(&["status"])["pid"].as_u64().unwrap();
        replace(&f, &new);
        assert_eq!(f.attempt(&["status"]).0, Some(3));
        checked(&mut f.cli(&["daemon", "stop", "--yes"]));
        wait_for("the old daemon to stop", || {
            !Path::new(&format!("/proc/{pid}")).exists()
        });
        if service {
            // Longer than systemd waits before it restarts after a crash.
            sleep(Duration::from_secs(3));
        }
        let (code, text) = f.attempt(&["status"]);
        assert!(code == Some(3) && !text.contains(message), "{text}");
        assert_eq!(bytes(&config), saved);
        assert!(journals("history").starts_with(&after[0]));
        checked(&mut f.command(f.prefix.join("share/nerocore/uninstall.sh")));
        assert!(config.exists() && f.state().join("history").is_dir());
        if service {
            fs::remove_dir_all(config.parent().unwrap()).unwrap();
            fs::remove_dir_all(f.state()).unwrap();
        }
        println!(
            "Updated from {} while it ran and went back. Settings, rules, protection and history were kept.",
            old.file_name().unwrap().to_str().unwrap()
        );
    }

    /// The settings with the rules and protection as they are now.
    fn now_with(settings: &Value, rules: &Value) -> Value {
        let mut settings = settings.clone();
        settings["policy"] = rules["policy"].clone();
        settings
    }

    fn install(archive: &Path) {
        let f = Fixture::new(false);
        let install = f.unpack(archive, "archive").join("install.sh");
        let root = &f.home;
        let bin = f.prefix.join("bin");
        let gui = bin.join("nerocore-gui");
        let remove = f.prefix.join("share/nerocore/uninstall.sh");
        let manifest = f.prefix.join("share/nerocore/manifest");
        checked(&mut f.command(&install));
        let installed = fs::read_to_string(&manifest).unwrap();
        for program in [
            "nerocore",
            "nerocore-daemon",
            "nerocore-gui",
            "nerocore-agent",
        ] {
            let path = bin.join(program);
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o755
            );
            assert!(installed.lines().any(|line| Path::new(line) == path));
        }
        let icon = f
            .prefix
            .join("share/icons/hicolor/scalable/apps/org.nerocore.NeroCore.svg");
        assert!(installed.lines().any(|line| Path::new(line) == icon));
        let entry = fs::read_to_string(
            f.prefix
                .join("share/applications/org.nerocore.NeroCore.desktop"),
        )
        .unwrap();
        assert!(entry.contains(&format!("\nIcon={}\n", icon.display())));
        let unit = f.prefix.join("share/systemd/user/nerocore.service");
        assert!(installed.lines().any(|line| Path::new(line) == unit));
        let exec = format!("\nExecStart={}\n", bin.join("nerocore-daemon").display());
        assert!(fs::read_to_string(&unit).unwrap().contains(&exec));
        assert!(!root.join("config/nerocore").exists());
        assert!(!root.join("run/nerocore/daemon.sock").exists());
        let config: Config = serde_json::from_value(f.json(&["config", "show"])).unwrap();
        assert!(
            config.notifications.enabled
                && !config.automation.enabled
                && config.automation.dry_run
                && !config.automation.allow_termination
                && !config.guard.enabled
        );
        checked(&mut f.cli(&["daemon", "start"]));
        checked(&mut f.cli(&["doctor"]));
        // The fixture overrides every XDG path, so the daemon starts directly.
        let doctor = f.json(&["doctor"]);
        assert_eq!(doctor["service"], false);
        let original = f.status();
        assert!(!original.guard.enabled && !original.config_fallback);
        let meminfo = fs::read_to_string("/proc/meminfo").unwrap();
        let total = meminfo
            .lines()
            .find_map(|l| l.strip_prefix("MemTotal:"))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            * 1024;
        assert_eq!(
            original.latest.unwrap().data.physical_total_bytes,
            Metric::Value(total)
        );
        assert_eq!(
            checked(&mut f.cli(&["--json", "recover", "--dry-run"])),
            b"[]\n"
        );
        assert!(
            !f.command(&install).output().unwrap().status.success(),
            "upgrade while running"
        );
        println!(
            "Installed four programs. Safe defaults, dry run, doctor and {total} bytes of RAM verified."
        );

        // Pick a free X display without touching an existing desktop or notification service.
        let mut x = ChildGuard(
            f.command("Xvfb")
                .args([
                    "-displayfd",
                    "1",
                    "-nolisten",
                    "tcp",
                    "-screen",
                    "0",
                    "1440x900x24",
                ])
                .stdout(Stdio::piped())
                .spawn()
                .expect("Xvfb required"),
        );
        let display: u32 = BufReader::new(x.0.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap()
            .parse()
            .unwrap();
        let mut app = ChildGuard(
            f.command(&gui)
                .env("DISPLAY", format!(":{display}"))
                .env("LIBGL_ALWAYS_SOFTWARE", "1")
                .spawn()
                .unwrap(),
        );
        wait_for("dashboard startup", || {
            assert!(app.0.try_wait().unwrap().is_none());
            f.dashboard_number("daemon-pid") == Some(original.pid)
        });
        let frames = f.dashboard_number("frames").unwrap();
        checked(f.command(&gui).arg("--history"));
        let stream = root.join("monitor.jsonl");
        let mut monitor = ChildGuard(
            f.cli(&["--json", "monitor"])
                .stdout(fs::File::create(&stream).unwrap())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        wait_for("monitor subscription", || {
            let bytes = fs::read(&stream).unwrap();
            serde_json::from_slice::<Status>(
                bytes
                    .split_inclusive(|b| *b == b'\n')
                    .next()
                    .unwrap_or_default(),
            )
            .is_ok_and(|s| s.pid == original.pid)
        });
        checked(&mut f.cli(&["daemon", "restart", "--yes"]));
        wait_for("monitor disconnect", || {
            monitor.0.try_wait().unwrap().is_some()
        });
        assert_eq!(monitor.0.wait().unwrap().code(), Some(3));
        let replacement = f.status();
        assert_ne!(original.pid, replacement.pid);
        wait_for("dashboard reconnect", || {
            f.dashboard_number("daemon-pid") == Some(replacement.pid)
                && f.dashboard_number("frames").is_some_and(|n| n > frames)
        });
        checked(f.command(&gui).arg("--quit"));
        wait_for("dashboard shutdown", || app.0.try_wait().unwrap().is_some());
        assert!(app.0.wait().unwrap().success());
        assert_eq!(f.status().pid, replacement.pid);
        println!("CLI and dashboard reconnected. Monitoring survived dashboard shutdown.");

        let autostart = root.join("config/autostart/org.nerocore.NeroCore.desktop");
        fs::create_dir_all(autostart.parent().unwrap()).unwrap();
        fs::write(&autostart, format!("Exec={} --login\n", gui.display())).unwrap();
        checked(&mut f.command(&remove));
        assert!(
            !manifest.exists()
                && !autostart.exists()
                && !root.join("run/nerocore/daemon.sock").exists()
        );
        for file in installed.lines() {
            assert!(!Path::new(file).exists(), "left installed {file}");
        }
        assert!(root.join("state/nerocore/history").is_dir());
        checked(&mut f.command(&install));
        checked(f.command(&remove).arg("--purge"));
        for dir in ["config", "state", "cache", "run"] {
            assert!(!root.join(dir).join("nerocore").exists());
        }
        println!("Verified stopped daemon, removal, history retention and explicit purge.");
    }
}
