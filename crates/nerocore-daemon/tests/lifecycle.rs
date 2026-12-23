#![cfg(target_os = "linux")]
use nerocore_engine::metrics::Metric;
use nerocore_ipc::{
    Request, Response,
    local::{connect, query},
    read_response,
};
use std::{
    fs,
    io::Write,
    os::unix::net::UnixStream,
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

#[test]
fn isolated_restart_stalled_reader_and_disconnect() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("nerocore");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("config.toml"),"version=1\n[notifications]\nenabled=false\n[monitor]\nnormal_interval_ms=100\nelevated_interval_ms=100\nhigh_interval_ms=100\ncritical_interval_ms=100\nemergency_interval_ms=100").unwrap();
    let runtime = tmp.path().join("runtime");
    fs::create_dir(&runtime).unwrap();
    let run = runtime.join("nerocore");
    for run_number in 1..=2 {
        let mut child = Daemon(
            Command::new(env!("CARGO_BIN_EXE_nerocore-daemon"))
                .env("XDG_CONFIG_HOME", tmp.path())
                .env("XDG_RUNTIME_DIR", &runtime)
                .env("XDG_STATE_HOME", tmp.path().join("state"))
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let wait = || {
            assert!(Instant::now() < deadline, "daemon timeout");
            thread::sleep(Duration::from_millis(30));
        };
        loop {
            if run.join("daemon.sock").exists() {
                break;
            }
            assert!(child.0.try_wait().unwrap().is_none());
            wait();
        }
        let mut stalled = UnixStream::connect(run.join("daemon.sock")).unwrap();
        stalled.write_all(&[0, 0]).unwrap();
        let pause = nerocore_ipc::Operation::Pause {
            paused: true,
            confirmed: false,
        };
        let Response::Rules { automation, .. } =
            query(&run, Request::Control(Box::new(pause))).unwrap()
        else {
            panic!()
        };
        assert!(automation.paused && !automation.enabled);
        let mut sub = connect(&run, Request::Subscribe).unwrap();
        sub.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let Response::Status(first) = read_response(&mut sub).unwrap() else {
            panic!()
        };
        let Response::Status(second) = read_response(&mut sub).unwrap() else {
            panic!()
        };
        assert!(second.sequence > first.sequence);
        assert!(second.latest.is_some());
        assert_eq!(second.pid, child.0.id());
        assert!(second.pressure.is_some());
        drop(sub);
        loop {
            let Response::History(page) = query(&run, Request::History).unwrap() else {
                panic!()
            };
            assert!(page.enabled && !page.persistence_error);
            if page.events.len() >= run_number {
                break;
            }
            wait();
        }
        loop {
            let Response::Processes(batch) = query(&run, Request::Processes).unwrap() else {
                panic!()
            };
            if batch.age.is_some() {
                let own = batch.rows.iter().find(|r| r.data.pid == child.0.id());
                // In a unit or grouped by path, depending on where tests run.
                let Metric::Value(app) = own.unwrap().data.app else {
                    panic!("{own:?}")
                };
                let app = &batch.apps.apps[app as usize];
                assert!(app.processes > 0);
                assert!(matches!(app.app_bytes, Metric::Value(1..)), "{app:?}");
                break;
            }
            wait();
        }
        let Response::Memory(Metric::Value(report)) = query(&run, Request::Memory).unwrap() else {
            panic!()
        };
        assert_eq!(report.memory.groups.len(), 9);
        assert_eq!(query(&run, Request::Stop).unwrap(), Response::Stopping);
        while child.0.try_wait().unwrap().is_none() {
            wait();
        }
        assert!(child.0.wait().unwrap().success());
        assert!(!run.join("daemon.sock").exists());
    }
}

#[test]
fn settings_updates_and_manual_recovery_over_the_socket() {
    use nerocore_engine::config::{Config, Theme};
    use nerocore_ipc::Operation;
    let tmp = tempfile::tempdir().unwrap();
    let runtime = tmp.path().join("runtime");
    fs::create_dir(&runtime).unwrap();
    let run = runtime.join("nerocore");
    let mut child = Daemon(
        Command::new(env!("CARGO_BIN_EXE_nerocore-daemon"))
            .env("XDG_CONFIG_HOME", tmp.path())
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_STATE_HOME", tmp.path().join("state"))
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !run.join("daemon.sock").exists() {
        assert!(Instant::now() < deadline && child.0.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(30));
    }
    let control = |op| query(&run, Request::Control(Box::new(op))).map_err(|e| e.to_string());
    let Ok(Response::Settings(before)) = control(Operation::Settings) else {
        panic!()
    };
    assert_eq!(*before, Config::default());
    let mut light = (*before).clone();
    light.ui.theme = Theme::Light;
    light.ui.hotkey = "Ctrl+Alt+M".into();
    let update = |c: &Config, base: &Config, confirmed| Operation::Update {
        config: Box::new(c.clone()),
        base: base.fingerprint(),
        confirmed,
    };
    assert_eq!(
        control(update(&light, &before, false)),
        Ok(Response::Settings(Box::new(light.clone())))
    );
    let saved = fs::read_to_string(tmp.path().join("nerocore/config.toml")).unwrap();
    assert_eq!(Config::parse(&saved).unwrap(), light);
    // A second client still holding the old settings is refused.
    let mut stale = (*before).clone();
    stale.history.retention_days = 3;
    let Err(e) = control(update(&stale, &before, true)) else {
        panic!()
    };
    assert!(e.contains("changed elsewhere"), "{e}");
    let mut enable = light.clone();
    enable.automation.enabled = true;
    let Err(e) = control(update(&enable, &light, false)) else {
        panic!()
    };
    assert!(e.contains("Confirmation required"), "{e}");
    let Err(e) = control(Operation::Run) else {
        panic!()
    };
    assert!(e.contains("disabled"), "{e}");
    let Ok(Response::Settings(on)) = control(update(&enable, &light, true)) else {
        panic!()
    };
    assert!(on.automation.enabled && on.automation.dry_run);
    // With no shortage, a manual run explains why nothing happens.
    let Err(e) = control(Operation::Run) else {
        panic!()
    };
    assert!(
        e.contains("shortage") || e.contains("sample") || e.contains("assessment"),
        "{e}"
    );
    assert_eq!(query(&run, Request::Stop).unwrap(), Response::Stopping);
    assert!(child.0.wait().unwrap().success());
}

#[test]
fn unexpected_daemon_exit_drops_subscription_and_allows_clean_rebind() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("nerocore");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("config.toml"),
        "version=1\n[notifications]\nenabled=false\n",
    )
    .unwrap();
    let runtime = temp.path().join("run");
    fs::create_dir(&runtime).unwrap();
    let run = runtime.join("nerocore");
    let start = || {
        let mut child = Daemon(
            Command::new(env!("CARGO_BIN_EXE_nerocore-daemon"))
                .env("XDG_CONFIG_HOME", temp.path())
                .env("XDG_RUNTIME_DIR", &runtime)
                .env("XDG_STATE_HOME", temp.path().join("state"))
                .spawn()
                .unwrap(),
        );
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(Response::Status(s)) = query(&run, Request::Status)
                && s.pid == child.0.id()
                && s.sequence > 0
            {
                return child;
            }
            assert!(Instant::now() < until && child.0.try_wait().unwrap().is_none());
            thread::sleep(Duration::from_millis(50));
        }
    };
    let mut first = start();
    let mut sub = connect(&run, Request::Subscribe).unwrap();
    sub.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    assert!(matches!(read_response(&mut sub), Ok(Response::Status(_))));
    // Only this test's isolated daemon is stopped. No process action is requested.
    first.0.kill().unwrap();
    first.0.wait().unwrap();
    assert!(read_response(&mut sub).is_err());
    assert!(query(&run, Request::Status).is_err());
    let mut second = start();
    assert_eq!(query(&run, Request::Stop).unwrap(), Response::Stopping);
    assert!(second.0.wait().unwrap().success());
}

#[test]
fn full_subscription_pool_leaves_control_and_shutdown_available() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = temp.path().join("runtime");
    let config = temp.path().join("nerocore");
    fs::create_dir(&runtime).unwrap();
    fs::create_dir(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "version=1\n[notifications]\nenabled=false\n",
    )
    .unwrap();
    let run = runtime.join("nerocore");
    let mut daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_nerocore-daemon"))
            .env("XDG_CONFIG_HOME", temp.path())
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_STATE_HOME", temp.path().join("state"))
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let wait = || {
        assert!(Instant::now() < deadline, "daemon timeout");
        thread::sleep(Duration::from_millis(50));
    };
    while !run.join("daemon.sock").exists() {
        assert!(daemon.0.try_wait().unwrap().is_none());
        wait();
    }
    let subscribe = || {
        let mut stream = connect(&run, Request::Subscribe).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let response = read_response(&mut stream).unwrap();
        (stream, response)
    };
    let mut monitors = Vec::new();
    for _ in 0..4 {
        let (stream, response) = subscribe();
        assert!(matches!(response, Response::Status(_)));
        monitors.push(stream);
    }
    assert!(matches!(subscribe().1, Response::Error(e) if e.contains("subscription limit")));
    let mut stalled = UnixStream::connect(run.join("daemon.sock")).unwrap();
    stalled.write_all(&[0, 0]).unwrap();
    let pause = nerocore_ipc::Operation::Pause {
        paused: true,
        confirmed: false,
    };
    assert!(
        matches!(query(&run, Request::Control(Box::new(pause))), Ok(Response::Rules { automation, .. }) if automation.paused)
    );
    // Now every place is taken. Another pause waits for one, and a client that
    // sends too slowly loses its place.
    let mut second = UnixStream::connect(run.join("daemon.sock")).unwrap();
    second.write_all(&[0, 0]).unwrap();
    thread::sleep(Duration::from_millis(500));
    let pause = nerocore_ipc::Operation::Pause {
        paused: true,
        confirmed: false,
    };
    let answer = query(&run, Request::Control(Box::new(pause)));
    assert!(matches!(answer, Ok(Response::Rules { .. })), "{answer:?}");
    drop((stalled, second));
    // On the next publish the server discovers the disconnect and frees a slot.
    drop(monitors.pop());
    loop {
        let (stream, response) = subscribe();
        match response {
            Response::Status(_) => {
                monitors.push(stream);
                break;
            }
            Response::Error(e) if e.contains("subscription limit") => wait(),
            _ => panic!("unexpected subscription reply"),
        }
    }
    assert_eq!(query(&run, Request::Stop).unwrap(), Response::Stopping);
    while daemon.0.try_wait().unwrap().is_none() {
        wait();
    }
    assert!(daemon.0.wait().unwrap().success());
}

#[test]
fn running_out_of_files_does_not_end_the_daemon() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = temp.path().join("runtime");
    let config = temp.path().join("nerocore");
    fs::create_dir(&runtime).unwrap();
    fs::create_dir(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "version=1\n[notifications]\nenabled=false\n",
    )
    .unwrap();
    let run = runtime.join("nerocore");
    let mut daemon = Daemon(
        Command::new("sh")
            .args(["-c", "ulimit -n 14; exec \"$0\""])
            .arg(env!("CARGO_BIN_EXE_nerocore-daemon"))
            .env("XDG_CONFIG_HOME", temp.path())
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_STATE_HOME", temp.path().join("state"))
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !matches!(query(&run, Request::Status), Ok(Response::Status(_))) {
        assert!(Instant::now() < deadline && daemon.0.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(30));
    }
    // Each one takes two files in the daemon until its request is late.
    let clients: Vec<_> = (0..12)
        .map(|_| UnixStream::connect(run.join("daemon.sock")).unwrap())
        .collect();
    thread::sleep(Duration::from_secs(1));
    assert!(daemon.0.try_wait().unwrap().is_none(), "the daemon ended");
    drop(clients);
    while !matches!(query(&run, Request::Stop), Ok(Response::Stopping)) {
        assert!(Instant::now() < deadline, "no answer");
        thread::sleep(Duration::from_millis(100));
    }
    assert!(daemon.0.wait().unwrap().success());
}

#[test]
fn a_damaged_settings_file_is_not_quoted_in_the_journal() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = temp.path().join("runtime");
    let config = temp.path().join("nerocore");
    fs::create_dir(&runtime).unwrap();
    fs::create_dir(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "version = 1\n[policy]\nprotected = [\"/opt/private-name/app\"], x\n",
    )
    .unwrap();
    let run = runtime.join("nerocore");
    let errors = temp.path().join("errors");
    let mut daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_nerocore-daemon"))
            .env("XDG_CONFIG_HOME", temp.path())
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_STATE_HOME", temp.path().join("state"))
            // Safe defaults include notifications.
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .stderr(fs::File::create(&errors).unwrap())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !matches!(query(&run, Request::Stop), Ok(Response::Stopping)) {
        assert!(Instant::now() < deadline && daemon.0.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(30));
    }
    assert!(daemon.0.wait().unwrap().success());
    let text = fs::read_to_string(errors).unwrap();
    assert!(
        text.contains("safe defaults") && text.contains("config validate"),
        "{text}"
    );
    assert!(!text.contains("private-name"), "{text}");
}

/// systemd restarts the service only after a failure. An exit code of 0 is a
/// deliberate stop, whether a client or systemd asked for it.
#[test]
fn deliberate_stops_do_not_restart_the_service() {
    let unit = include_str!("../../../packaging/linux/nerocore.service");
    let settings: Vec<_> = unit.lines().filter_map(|l| l.split_once('=')).collect();
    let get = |key| settings.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    assert_eq!(get("Restart"), Some("on-failure"));
    assert_eq!(get("ExecStart"), Some("@BINDIR@/nerocore-daemon"));
    assert!(get("StartLimitBurst").is_some() && get("StartLimitIntervalSec").is_some());
    for (key, _) in &settings {
        // Nothing may restart a clean exit, or lower the memory lock limit
        // that the freeze guard needs.
        assert!(
            !["RestartForceExitStatus", "LimitMEMLOCK"].contains(key),
            "{key}"
        );
    }

    let temp = tempfile::tempdir().unwrap();
    let runtime = temp.path().join("runtime");
    let config = temp.path().join("nerocore");
    fs::create_dir(&runtime).unwrap();
    fs::create_dir(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "version=1\n[notifications]\nenabled=false\n",
    )
    .unwrap();
    let run = runtime.join("nerocore");
    for (how, expected) in [("client", Some(0)), ("SIGTERM", Some(0)), ("SIGKILL", None)] {
        let mut daemon = Daemon(
            Command::new(env!("CARGO_BIN_EXE_nerocore-daemon"))
                .env("XDG_CONFIG_HOME", temp.path())
                .env("XDG_RUNTIME_DIR", &runtime)
                .env("XDG_STATE_HOME", temp.path().join("state"))
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !matches!(query(&run, Request::Status), Ok(Response::Status(s)) if s.pid == daemon.0.id())
        {
            assert!(Instant::now() < deadline && daemon.0.try_wait().unwrap().is_none());
            thread::sleep(Duration::from_millis(30));
        }
        match how {
            "client" => assert_eq!(query(&run, Request::Stop).unwrap(), Response::Stopping),
            "SIGTERM" => {
                let pid = daemon.0.id().to_string();
                let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
                assert!(sent.success());
            }
            _ => daemon.0.kill().unwrap(),
        }
        assert_eq!(daemon.0.wait().unwrap().code(), expected, "{how}");
    }
}

#[test]
fn questions_and_wrong_arguments_never_start_the_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = tmp.path().join("runtime");
    fs::create_dir(&runtime).unwrap();
    for (args, code, expected) in [
        (&["--help"][..], 0, "Usage: nerocore-daemon"),
        (&["-V"], 0, env!("CARGO_PKG_VERSION")),
        (&["start"], 2, "Usage: nerocore-daemon"),
        (&["--version", "extra"], 2, "Usage: nerocore-daemon"),
    ] {
        let mut child = Daemon(
            Command::new(env!("CARGO_BIN_EXE_nerocore-daemon"))
                .args(args)
                .env("XDG_CONFIG_HOME", tmp.path())
                .env("XDG_RUNTIME_DIR", &runtime)
                .env("XDG_STATE_HOME", tmp.path().join("state"))
                .stdout(fs::File::create(tmp.path().join("out")).unwrap())
                .stderr(fs::File::create(tmp.path().join("err")).unwrap())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "{args:?} started the daemon");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(code), "{args:?}");
        let file = if code == 0 { "out" } else { "err" };
        let text = fs::read_to_string(tmp.path().join(file)).unwrap();
        assert!(text.contains(expected), "{args:?}: {text}");
        assert!(!runtime.join("nerocore").exists());
    }
}
