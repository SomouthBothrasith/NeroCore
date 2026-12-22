#![cfg(target_os = "linux")]
//! Incident records of a real daemon. Its memory figures are made up. Nothing
//! uses memory for this.
use nerocore_engine::{
    config::Config,
    incidents::{How, Line},
    metrics::Metric,
    pressure::Level,
};
use nerocore_ipc::{Operation, Request, Response, local::query};
use std::{
    fs,
    path::PathBuf,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        // Only the isolated daemon created by this test can be stopped here.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    tmp: tempfile::TempDir,
    run: PathBuf,
    records: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("nerocore")).unwrap();
        fs::write(
            tmp.path().join("nerocore/config.toml"),
            "version=1\n[incidents]\nenabled=true\n[notifications]\nenabled=false\n[monitor]\nnormal_interval_ms=100\nelevated_interval_ms=100\nhigh_interval_ms=100\ncritical_interval_ms=100\nemergency_interval_ms=100\nprocess_interval_ms=1000",
        )
        .unwrap();
        let runtime = tmp.path().join("runtime");
        fs::create_dir(&runtime).unwrap();
        Self {
            run: runtime.join("nerocore"),
            records: tmp.path().join("state/nerocore/incidents"),
            tmp,
        }
    }

    fn start(&self) -> Daemon {
        self.launch(Command::new(env!("CARGO_BIN_EXE_nerocore-daemon")))
    }

    /// Start the daemon with a made-up `/proc/meminfo` that shows a shortage.
    /// Only the daemon sees it, in a mount namespace of its own.
    fn start_short_of_memory(&self) -> Daemon {
        let real = fs::read_to_string("/proc/meminfo").unwrap();
        let lines = real.lines().map(|l| {
            if l.starts_with("MemAvailable:") {
                "MemAvailable:     300000 kB"
            } else {
                l
            }
        });
        let fake = self.tmp.path().join("meminfo");
        fs::write(&fake, lines.collect::<Vec<_>>().join("\n")).unwrap();
        let mut command = Command::new("unshare");
        command
            .args(["--user", "--map-root-user", "--mount", "sh", "-c"])
            .arg("mount --bind \"$1\" /proc/meminfo && exec \"$2\"")
            .arg("sh")
            .arg(&fake)
            .arg(env!("CARGO_BIN_EXE_nerocore-daemon"));
        self.launch(command)
    }

    fn launch(&self, mut command: Command) -> Daemon {
        let daemon = command
            .env("XDG_CONFIG_HOME", self.tmp.path())
            .env("XDG_RUNTIME_DIR", self.tmp.path().join("runtime"))
            .env("XDG_STATE_HOME", self.tmp.path().join("state"))
            .spawn()
            .unwrap();
        let mut daemon = Daemon(daemon);
        until("the daemon", || {
            assert!(daemon.0.try_wait().unwrap().is_none(), "the daemon ended");
            matches!(query(&self.run, Request::Status), Ok(Response::Status(s)) if s.pid == daemon.0.id())
        });
        daemon
    }

    fn sequence(&self) -> u64 {
        match query(&self.run, Request::Status) {
            Ok(Response::Status(s)) => s.sequence,
            other => panic!("{other:?}"),
        }
    }

    fn stop(&self, mut daemon: Daemon) {
        assert_eq!(query(&self.run, Request::Stop).unwrap(), Response::Stopping);
        until("the daemon to stop", || {
            daemon.0.try_wait().unwrap().is_some()
        });
        assert!(daemon.0.wait().unwrap().success());
    }

    /// The lines of all records, the oldest first.
    fn lines(&self) -> Vec<Line> {
        let mut files: Vec<_> = fs::read_dir(&self.records)
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
            .collect();
        files.sort();
        files
            .iter()
            .flat_map(|p| {
                let text = fs::read_to_string(p).unwrap();
                text.lines()
                    .filter_map(|l| serde_json::from_str(l).ok())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn ends(&self) -> Vec<How> {
        let lines = self.lines();
        lines
            .iter()
            .filter_map(|l| match l {
                Line::End(e) => Some(e.how),
                _ => None,
            })
            .collect()
    }
}

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !ready() {
        assert!(Instant::now() < deadline, "timeout waiting for {what}");
        thread::sleep(Duration::from_millis(30));
    }
}

/// Some systems do not let users create namespaces.
fn namespaces() -> bool {
    let ok = Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "true"])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("skipped: this system does not allow user namespaces");
    }
    ok
}

#[test]
fn records_survive_a_killed_daemon() {
    if !namespaces() {
        return;
    }
    let f = Fixture::new();
    let mut daemon = f.start_short_of_memory();
    until("app figures", || {
        f.lines()
            .iter()
            .any(|l| matches!(l, Line::Apps(a) if !a.largest.is_empty()))
    });
    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
    assert_eq!(f.ends(), []);
    assert!(f.lines().iter().any(
        |l| matches!(l, Line::Sample(s) if s.level >= Level::High && s.available_bytes == Metric::Value(300_000 << 10))
    ));

    let daemon = f.start_short_of_memory();
    until("a verdict and a second record", || {
        let lines = f.lines();
        f.ends() == [How::DaemonLost]
            && lines.iter().filter(|l| matches!(l, Line::Start(_))).count() == 2
    });
    f.stop(daemon);
    assert_eq!(f.ends(), [How::DaemonLost, How::DaemonStopped]);
}

#[test]
fn the_setting_applies_at_once_and_needs_confirmation() {
    let f = Fixture::new();
    let state = f.records.join("state.json");
    let daemon = f.start();
    until("the kernel's total", || state.exists());
    let control = |op| query(&f.run, Request::Control(Box::new(op)));
    let Ok(Response::Settings(on)) = control(Operation::Settings) else {
        panic!()
    };
    let mut off = on.clone();
    off.incidents.enabled = false;
    let update = |to: &Config, from: &Config, confirmed| {
        control(Operation::Update {
            config: Box::new(to.clone()),
            base: from.fingerprint(),
            confirmed,
        })
    };
    update(&off, &on, false).unwrap();
    until("recording to stop", || !state.exists());
    let refused = update(&on, &off, false).unwrap_err().to_string();
    assert!(refused.contains("names"), "{refused}");
    update(&on, &off, true).unwrap();
    until("recording to start", || state.exists());
    f.stop(daemon);
}

/// Opening a pipe without a writer hangs, like a disk that does not answer.
#[test]
fn a_hanging_disk_stops_neither_sampling_nor_requests_nor_shutdown() {
    let f = Fixture::new();
    fs::create_dir_all(&f.records).unwrap();
    let state = f.records.join("state.json");
    let made = Command::new("mkfifo").arg(&state).status().unwrap();
    assert!(made.success());
    let short = namespaces();
    let daemon = if short {
        f.start_short_of_memory()
    } else {
        f.start()
    };
    // The first reading makes the writer open the pipe.
    let first = f.sequence();
    until("samples", || f.sequence() > first + 80);
    // It hangs: at most the first entry is there, although time has passed for
    // a second one.
    let lines = f.lines();
    let samples = lines.iter().filter(|l| matches!(l, Line::Sample(_)));
    assert!(samples.count() <= 1);
    f.stop(daemon);
}
