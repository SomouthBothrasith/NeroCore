#![cfg(target_os = "linux")]
//! Files and programs of other versions of NeroCore.
//!
//! `samples` has one folder per released version. The configurations were
//! written by that version, after commands such as `nerocore protect` and
//! `nerocore rules add` in an isolated home. The journals hold every event the
//! version knows, in the form it writes, and that version was run once to check
//! that it reads each line. All apps, times, process IDs and sizes are made up.
//! `next` holds what no released version writes yet. Add a folder with each
//! release and never change an old one.
use nerocore_engine::{
    config::Config,
    incidents::{How, Line},
    rules::Action,
};
use nerocore_ipc::{
    HistoryPage, Operation, Record, Request, Response, Status, VERSION, local::query,
};
use nerocore_platform::storage;
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant, SystemTime},
};

const RELEASED: [&str; 3] = ["0.1.0", "0.1.1", "0.2.0"];
/// The first times in the samples.
const EPOCH: u64 = 1_760_000_000;
const DAY: u64 = 86400;

fn sample(version: &str, name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples");
    fs::read_to_string(path.join(version).join(name)).unwrap()
}

fn now() -> u64 {
    SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs()
}

/// The same text as if it had been written `age` seconds ago.
fn aged(text: &str, age: u64) -> String {
    const KEY: &str = "\"unix_seconds\":";
    let mut parts = text.split(KEY);
    let mut out = parts.next().unwrap().to_owned();
    for part in parts {
        let end = part.find(|c: char| !c.is_ascii_digit()).unwrap();
        let time: u64 = part[..end].parse().unwrap();
        out += &format!("{KEY}{}{}", now() - age + (time - EPOCH), &part[end..]);
    }
    out
}

fn records(text: &str) -> Vec<Record> {
    let lines = text.lines().map(serde_json::from_str);
    lines.collect::<Result<_, _>>().unwrap()
}

/// All settings in a file, such as `ui.theme`.
fn keys(text: &str) -> BTreeSet<String> {
    let mut section = "";
    let lines = text.lines().filter_map(|l| {
        if let Some(name) = l.strip_prefix('[') {
            section = name.trim_matches(['[', ']']);
        }
        let (key, _) = l.split_once(" = ")?;
        Some(format!("{section}.{key}"))
    });
    lines.collect()
}

struct Home {
    tmp: tempfile::TempDir,
    daemon: Option<Child>,
}

impl Drop for Home {
    fn drop(&mut self) {
        // Only the isolated daemon created by this test can be stopped here.
        if let Some(mut daemon) = self.daemon.take() {
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
    }
}

impl Home {
    fn new(config: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["config/nerocore", "state/nerocore", "run"] {
            fs::create_dir_all(tmp.path().join(dir)).unwrap();
        }
        let home = Self { tmp, daemon: None };
        fs::write(home.config(), config).unwrap();
        home
    }
    fn config(&self) -> PathBuf {
        self.tmp.path().join("config/nerocore/config.toml")
    }
    fn state(&self) -> PathBuf {
        self.tmp.path().join("state/nerocore")
    }
    fn run(&self) -> PathBuf {
        self.tmp.path().join("run/nerocore")
    }

    /// Write a journal of `age` seconds ago and return its file.
    fn journal(&self, folder: &str, text: &str, age: u64) -> PathBuf {
        let dir = self.state().join(folder);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("events-{}.jsonl", (now() - age) / 3600));
        fs::write(&path, text).unwrap();
        path
    }

    fn start(&mut self) -> Box<Status> {
        let root = self.tmp.path();
        let child = Command::new(env!("CARGO_BIN_EXE_nerocore-daemon"))
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        self.wait("the daemon", |home| {
            match query(&home.run(), Request::Status) {
                Ok(Response::Status(s)) if s.sequence > 0 => Some(s),
                _ => None,
            }
        })
    }

    fn wait<T>(&self, label: &str, mut get: impl FnMut(&Self) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(value) = get(self) {
                return value;
            }
            assert!(Instant::now() < deadline, "timeout waiting for {label}");
            thread::sleep(Duration::from_millis(30));
        }
    }

    fn control(&self, op: Operation) -> Result<Response, String> {
        query(&self.run(), Request::Control(Box::new(op))).map_err(|e| e.to_string())
    }
    fn settings(&self) -> Config {
        match self.control(Operation::Settings) {
            Ok(Response::Settings(c)) => *c,
            other => panic!("{other:?}"),
        }
    }
    fn protect(&self, path: &str) -> Result<Response, String> {
        self.control(Operation::Protect {
            path: path.into(),
            protected: true,
            confirmed: false,
        })
    }
    fn ends(&mut self) {
        let mut daemon = self.daemon.take().unwrap();
        self.wait("the end of the daemon", |_| daemon.try_wait().unwrap());
        assert!(daemon.wait().unwrap().success());
        assert!(!self.run().join("daemon.sock").exists());
    }
}

/// Nothing that acts on apps or stores their names.
fn nothing_acts(c: &Config) {
    assert!(!c.automation.enabled && c.automation.dry_run && !c.automation.allow_termination);
    assert!(!c.guard.enabled || c.guard.dry_run);
    assert!(!c.incidents.enabled);
}

#[test]
fn settings_and_records_of_every_release_are_kept() {
    for version in RELEASED {
        let text = sample(version, "config.toml");
        let mut home = Home::new(&text);
        let journals = [
            ("history", "history.jsonl"),
            ("logs/audit", "warnings.jsonl"),
            ("logs/recovery", "recovery.jsonl"),
        ]
        .map(|(folder, name)| {
            // Older than the default limit, within the one that is set.
            let text = aged(&sample(version, name), 20 * DAY);
            (home.journal(folder, &text, 20 * DAY), text)
        });
        let status = home.start();
        assert!(!status.config_fallback, "{version}");
        assert!(status.guard.enabled && status.guard.dry_run && status.guard.paused);

        // Written out, so that this does not depend on how files are read.
        let c = home.settings();
        nothing_acts(&c);
        assert!(c.automation.paused, "{version}");
        assert_eq!(
            (c.automation.cooldown_seconds, c.automation.max_actions),
            (90, 2)
        );
        assert_eq!((c.guard.term_percent, c.guard.kill_percent), (5, 3));
        assert_eq!(
            (c.history.retention_days, c.history.max_storage_mb),
            (30, 20)
        );
        assert_eq!(
            (c.monitor.normal_interval_ms, c.pressure.elevated_percent),
            (1500, 70)
        );
        assert_eq!(c.growth.windows_minutes, [5, 30]);
        assert!(!c.notifications.enabled && c.ui.low_resource && !c.ui.close_to_tray);
        assert!(c.ui.launch_at_login && c.ui.hotkey == "Ctrl+Alt+M");
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            c.policy.protected,
            paths(&["/opt/sample/editor", "/opt/sample/photo tool"])
        );
        let [office, browser, batch] = &c.policy.rules[..] else {
            panic!("{version}: {:?}", c.policy.rules)
        };
        assert_eq!(
            office.executables,
            paths(&["/opt/sample/writer", "/opt/sample/sheets"])
        );
        assert!(office.protected && office.track_children && office.actions.is_empty());
        assert_eq!(
            (browser.soft_mib, browser.hard_mib),
            (Some(4096), Some(6144))
        );
        assert_eq!(browser.actions, [Action::Release, Action::Close]);
        assert!(browser.warn && browser.track_children && !browser.protected);
        assert_eq!(batch.actions, [Action::Terminate]);
        assert!(batch.disposable && !batch.warn && batch.disabled_until == 1_700_000_000);

        let events = |page: HistoryPage| Vec::from(page.events);
        let expected = records(&journals[0].1);
        home.wait("the history", |home| {
            let Ok(Response::History(page)) = query(&home.run(), Request::History) else {
                panic!()
            };
            assert!(page.enabled && !page.persistence_error);
            events(page).starts_with(&expected).then_some(())
        });
        let Ok(Response::History(audit)) = home.control(Operation::Audit) else {
            panic!()
        };
        assert_eq!(events(audit), records(&journals[2].1), "{version}");

        // The first change adds nothing else to the file.
        home.protect("/opt/sample/later").unwrap();
        let saved = fs::read_to_string(home.config()).unwrap();
        let mut expected = c.clone();
        expected.policy.protected.push("/opt/sample/later".into());
        assert_eq!(Config::parse(&saved).unwrap(), expected, "{version}");
        assert_eq!(
            query(&home.run(), Request::Stop).unwrap(),
            Response::Stopping
        );
        home.ends();
        for (path, text) in journals {
            assert_eq!(fs::read_to_string(path).unwrap(), text, "{version}");
        }
        assert!(!home.state().join("incidents").exists());
    }
}

#[test]
fn an_update_turns_nothing_on_and_nothing_off() {
    for version in RELEASED {
        let text = sample(version, "config-few.toml");
        let mut home = Home::new(&text);
        let status = home.start();
        assert!(
            !status.config_fallback && !status.guard.enabled,
            "{version}"
        );
        let c = home.settings();
        nothing_acts(&c);
        assert!(!c.guard.enabled && !c.automation.paused);
        let mut expected = Config::default();
        expected.policy.protected.push("/opt/sample/editor".into());
        expected.notifications.enabled = false;
        assert_eq!(c, expected, "{version}");
        assert_eq!(
            fs::read_to_string(home.config()).unwrap(),
            text,
            "{version}"
        );

        // What the user turned on stays on. Only read, never run.
        let on = text.replacen(
            "[automation]\npaused = false\nenabled = false\ndry_run = true",
            "[automation]\npaused = false\nenabled = true\ndry_run = false",
            1,
        );
        let on = on.replacen("[guard]\nenabled = false", "[guard]\nenabled = true", 1);
        let c = Config::parse(&on).unwrap();
        assert!(c.automation.enabled && !c.automation.dry_run && c.guard.enabled);
        assert!(!c.guard.dry_run && !c.automation.allow_termination && !c.incidents.enabled);
    }
}

#[test]
fn the_previous_version_can_read_a_saved_file_unless_a_new_feature_is_on() {
    let known = &keys(&sample("0.2.0", "config.toml")) | &keys(&sample("0.2.0", "config-few.toml"));
    assert!(known.contains("ui.theme") && known.contains("policy.rules.name"));
    let mut c = Config::parse(&sample("0.2.0", "config.toml")).unwrap();
    // The names of settings, even of those that are off, make an old version
    // refuse the whole file, and rules and protection with it.
    let unknown = |c: &Config| -> Vec<_> {
        let saved = keys(&c.encode().unwrap());
        saved.difference(&known).cloned().collect()
    };
    assert_eq!(unknown(&c), [""; 0]);
    c.incidents.enabled = true;
    assert_eq!(unknown(&c), ["incidents.enabled"]);
    assert!(
        Config::parse(&c.encode().unwrap())
            .unwrap()
            .incidents
            .enabled
    );
    c.incidents.enabled = false;
    assert_eq!(unknown(&c), [""; 0]);
}

#[test]
fn files_of_a_newer_version_are_kept_and_reported() {
    let config = sample("0.2.0", "config.toml") + "\n[from_a_newer_version]\nenabled = true\n";
    let mut home = Home::new(&config);
    // Kept for 30 days in the file, which cannot be read. The default is 7.
    let newer = r#"{"unix_seconds":1760000300,"event":{"FromANewerVersion":{"count":1}},"level":"High","before_bytes":null,"available_bytes":1,"utilization_bps":null}"#;
    let text = aged(&(sample("0.2.0", "history.jsonl") + newer + "\n"), 20 * DAY);
    let known = records(text.rsplit_once("\n{").unwrap().0);
    let history = home.journal("history", &text, 20 * DAY);
    let incidents = home.state().join("incidents");
    fs::create_dir(&incidents).unwrap();
    let id = now() - 3 * DAY;
    let record = aged(&sample("next", "incident-1760000000.jsonl"), 3 * DAY)
        + "{\"from_a_newer_version\":{}}\n";
    fs::write(storage::incident_path(&incidents, id), &record).unwrap();

    let status = home.start();
    assert!(status.config_fallback && !status.guard.enabled);
    nothing_acts(&home.settings());
    home.wait("the history", |home| {
        let Ok(Response::History(page)) = query(&home.run(), Request::History) else {
            panic!()
        };
        Vec::from(page.events).starts_with(&known).then_some(())
    });
    // Nothing can be changed, because that would drop the unknown part.
    let e = home.protect("/opt/sample/later").unwrap_err();
    assert!(e.contains("configuration"), "{e}");
    let e = Config::parse(&config).unwrap_err();
    assert!(
        e.contains("from_a_newer_version") && e.contains("newer NeroCore") && e.contains("kept"),
        "{e}"
    );
    assert_eq!(
        query(&home.run(), Request::Stop).unwrap(),
        Response::Stopping
    );
    home.ends();
    assert_eq!(fs::read_to_string(home.config()).unwrap(), config);
    assert_eq!(fs::read_to_string(history).unwrap(), text);
    let file = &storage::incidents(&incidents).unwrap()[0];
    assert_eq!(fs::read_to_string(&file.path).unwrap(), record);
    let lines = storage::parse_incident(record.as_bytes());
    assert_eq!(lines.len(), record.lines().count() - 1);
    assert!(
        lines
            .iter()
            .any(|l| matches!(l, Line::End(e) if e.how == How::Recovered))
    );
    let report = storage::incident_report(file, false).unwrap().unwrap();
    assert_eq!(report.lowest.unwrap().available_bytes, 200 << 20);
}

/// One request exactly as another version sends it, and the answer.
fn raw(home: &Home, version: u16, message: &str) -> serde_json::Value {
    let mut s = UnixStream::connect(home.run().join("daemon.sock")).unwrap();
    let text = format!(r#"{{"version":{version},"message":{message}}}"#);
    s.write_all(&(text.len() as u32).to_be_bytes()).unwrap();
    s.write_all(text.as_bytes()).unwrap();
    let mut answer = Vec::new();
    s.read_to_end(&mut answer).unwrap();
    serde_json::from_slice(&answer[4..]).unwrap()
}

#[test]
fn programs_of_the_first_versions_can_only_stop_the_daemon() {
    for version in [7, 8] {
        let mut home = Home::new("version = 1\n[notifications]\nenabled = false\n");
        home.start();
        let before = fs::read_to_string(home.config()).unwrap();
        for message in [
            r#""status""#,
            r#""processes""#,
            r#""history""#,
            r#""subscribe""#,
            r#"{"control":"settings"}"#,
            r#"{"control":"run"}"#,
            r#"{"control":{"pause":{"paused":true,"confirmed":true}}}"#,
            r#"{"control":{"protect":{"path":"/opt/x","protected":true,"confirmed":true}}}"#,
            r#"["stop"]"#,
        ] {
            let answer = raw(&home, version, message);
            assert_eq!(answer["version"], version, "{message}");
            let text = answer["message"]["error"].as_str().unwrap();
            assert!(text.contains("newer than this program"), "{text}");
        }
        assert_eq!(home.settings().automation, Config::default().automation);
        assert_eq!(fs::read_to_string(home.config()).unwrap(), before);
        // Later programs recognize the version in the answer. Older or unknown
        // ones were never released.
        for other in [0, 1, 6, VERSION + 1, u16::MAX] {
            let answer = raw(&home, other, r#""stop""#);
            assert_eq!(answer["version"], VERSION);
            assert!(answer["message"]["error"].is_string());
        }
        let answer = raw(&home, version, r#""stop""#);
        assert_eq!(
            answer,
            serde_json::json!({"version":version,"message":"stopping"})
        );
        home.ends();
    }
}
