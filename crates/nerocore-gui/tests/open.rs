//! Opening an app with a limit, with stand-ins for systemd and the cgroup
//! folder. The dashboard program is the real gate, and no scope is created.
#![cfg(target_os = "linux")]
use nerocore_engine::limit::{Kill, Limits};
use nerocore_platform::linux::open::{App, Checks, Event, Failure, Place, open};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[allow(dead_code)]
#[path = "../../nerocore-cli/tests/fake/mod.rs"]
mod fake;
use fake::Fake;

const GUI: &str = env!("CARGO_BIN_EXE_nerocore-gui");
const LIMIT: u64 = 64 << 20;
const CHECKS: Checks = Checks {
    every: Duration::from_millis(20),
    settled: Duration::from_millis(400),
    later: Duration::from_millis(50),
    until: Duration::from_secs(20),
};

fn app(fake: &Fake, script: &str) -> App {
    // The working folder of the script is where the stand-ins are.
    App {
        command: ["sh", "-c", script].map(Into::into).into(),
        folder: Some(fake.dir.path().into()),
        name: "org.example.Editor".into(),
    }
}

/// The events without the first, which must be `Started`.
fn events(fake: &Fake, script: &str) -> Vec<Event> {
    events_with(fake, script, CHECKS)
}

fn events_with(fake: &Fake, script: &str, checks: Checks) -> Vec<Event> {
    let all = Mutex::new(Vec::new());
    let limits = Limits::new(LIMIT, None).unwrap();
    let report = |e| all.lock().unwrap().push(e);
    let host = fake.host(GUI.into());
    open(host, &app(fake, script), limits, checks, |_| {}, report).unwrap();
    let mut all = all.into_inner().unwrap();
    assert!(matches!(all.remove(0), Event::Started(e) if e.limits == limits && e.swap == Some(0)));
    all
}

fn ended(early: bool, code: u8, kill: Kill) -> Event {
    Event::Ended { early, code, kill }
}

#[test]
fn an_app_that_stays_in_its_scope_is_limited() {
    let fake = Fake::new();
    let found = events(&fake, "exec sleep 1");
    let expected = [Event::Placed(Place::Inside), ended(false, 0, Kill::None)];
    assert_eq!(found, expected);
    let args = fake.read("args");
    assert!(
        args.contains("\n--unit=nerocore-run-org.example.Editor-"),
        "{args}"
    );
    assert!(
        args.contains("\n--property=MemoryHigh=67108864\n"),
        "{args}"
    );
}

#[test]
fn an_app_that_leaves_its_scope_is_noticed() {
    let fake = Fake::new();
    // The program itself moves out, as Chrome does.
    let found = events(&fake, ": >scope/cgroup.procs; exec sleep 0.6");
    assert!(
        matches!(found[0], Event::Placed(Place::Outside { .. })),
        "{found:?}"
    );
    assert_eq!(found[1..], [ended(false, 0, Kill::None)]);
    // Only after a while.
    let found = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_secs(1));
            fake.write("scope/cgroup.procs", "");
        });
        events(&fake, "exec sleep 2")
    });
    assert_eq!(found[0], Event::Placed(Place::Inside));
    assert!(
        matches!(found[1], Event::Placed(Place::Outside { .. })),
        "{found:?}"
    );
    assert_eq!(found[2..], [ended(false, 0, Kill::None)]);
    // It stays, but something that it started moves out.
    let found = events(&fake, "sleep 0.7 & wait");
    let Event::Placed(Place::Partly { outside: 1, .. }) = &found[0] else {
        panic!("{found:?}");
    };
    assert_eq!(found.len(), 2, "reported once: {found:?}");
    // It starts a program outside and ends. That is not an app that ended.
    let found = events(&fake, "sleep 0.7 & sleep 0.2");
    assert!(
        matches!(found.last(), Some(Event::Ended { early: false, .. })),
        "{found:?}"
    );
}

#[test]
fn an_app_that_ends_at_once_is_not_called_limited() {
    let fake = Fake::new();
    let checks = Checks {
        settled: Duration::from_secs(15),
        ..CHECKS
    };
    for code in [0, 3] {
        let found = events_with(&fake, &format!("exit {code}"), checks);
        assert_eq!(found, [ended(true, code, Kill::None)]);
    }
}

#[test]
fn a_starter_that_ends_leaves_a_limited_app() {
    let fake = Fake::new();
    let start = Instant::now();
    let kill = "printf 'oom 1\\noom_kill 1\\n' >scope/memory.events; printf 'oom 1\\n' >scope/memory.events.local";
    // The rest of the job goes on in the scope after its first process.
    let script = format!("(sleep 1; {kill}; exec sleep 1.5) & echo $! >>scope/cgroup.procs");
    let found = events(&fake, &script);
    assert!(start.elapsed() > Duration::from_secs(2));
    let kill = Kill::OwnLimit { processes: 1 };
    assert_eq!(found.last(), Some(&ended(false, 0, kill)), "{found:?}");
}

#[test]
fn an_app_that_cannot_start_is_a_failure() {
    let fake = Fake::new();
    let limits = Limits::new(LIMIT, None).unwrap();
    let failure = |app: &App| {
        let host = fake.host(GUI.into());
        match open(host, app, limits, CHECKS, |_| {}, |_| {}) {
            Err(Failure::NotOpened(e)) => e,
            other => panic!("{other:?}"),
        }
    };
    let mut missing = app(&fake, "true");
    missing.command = vec!["nerocore-no-such-app".into()];
    assert!(failure(&missing).contains("nerocore-no-such-app"));
    let mut folder = app(&fake, "true");
    folder.folder = Some("/nonexistent/folder".into());
    assert!(failure(&folder).contains("/nonexistent/folder does not exist"));
    fake.write("no-limit", "");
    let marker = app(&fake, "touch marker");
    assert!(failure(&marker).contains("the limit is not in effect"));
    assert!(!fake.path("marker").exists());
}
