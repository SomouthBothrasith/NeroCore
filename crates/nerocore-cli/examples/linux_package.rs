//! Offline install and lifecycle check for a locally built release archive.
//! Run inside a fresh network namespace. See CONTRIBUTING.md.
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
        home: tempfile::TempDir,
        prefix: PathBuf,
    }
    impl Fixture {
        fn command(&self, exe: impl AsRef<Path>) -> Command {
            let mut cmd = Command::new(exe.as_ref());
            let home = self.home.path();
            cmd.env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", home)
                .env("XDG_RUNTIME_DIR", home.join("run"))
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_CACHE_HOME", home.join("cache"))
                .env("XDG_STATE_HOME", home.join("state"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
                .stdin(Stdio::null());
            cmd
        }

        fn cli(&self, args: &[&str]) -> Command {
            let mut cmd = self.command(self.prefix.join("bin/nerocore"));
            cmd.args(args);
            cmd
        }

        fn status(&self) -> Status {
            serde_json::from_slice(&checked(&mut self.cli(&["--json", "status"]))).unwrap()
        }

        fn dashboard_number(&self, command: &str) -> Option<u32> {
            let mut socket =
                UnixStream::connect(self.home.path().join("run/nerocore/dashboard.sock")).ok()?;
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
        let archive = fs::canonicalize(
            std::env::args_os()
                .nth(1)
                .expect("pass the .tar.gz archive"),
        )
        .unwrap();
        let name = archive.file_name().unwrap().to_str().unwrap();
        let home = tempfile::Builder::new()
            .prefix("nm-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = home.path();
        fs::create_dir(root.join("run")).unwrap();
        fs::set_permissions(root.join("run"), fs::Permissions::from_mode(0o700)).unwrap();
        checked(
            Command::new("sha256sum")
                .current_dir(archive.parent().unwrap())
                .args(["-c", &format!("{name}.sha256")]),
        );
        checked(
            Command::new("tar")
                .current_dir(root)
                .arg("-xzf")
                .arg(&archive),
        );
        let install = root
            .join(name.strip_suffix(".tar.gz").unwrap())
            .join("install.sh");
        let prefix = root.join(".local");
        let f = Fixture { home, prefix };
        let root = f.home.path();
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
        let config: Config =
            serde_json::from_slice(&checked(&mut f.cli(&["--json", "config", "show"]))).unwrap();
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
        let doctor: serde_json::Value =
            serde_json::from_slice(&checked(&mut f.cli(&["--json", "doctor"]))).unwrap();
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
