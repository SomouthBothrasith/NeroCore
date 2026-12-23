//! Every sample, app and message here is made up. No test creates memory
//! pressure or reads the system journal.
use super::*;
use nerocore_engine::{
    apps::{App, AppList},
    metrics::Sample,
    snapshot::{ProcessIdentity, ProcessMetrics, SystemMetrics},
};
use std::sync::mpsc::{Sender, channel};

const A: &str = "boot-a";
const B: &str = "boot-b";
const MIB: u64 = 1 << 20;

fn host(boot: &str) -> Host {
    Host {
        boot_id: Some(boot.into()),
        append: Box::new(append),
        journal: Box::new(|_, _, _| Ok(Vec::new())),
    }
}

/// One run of the daemon, as far as the recorder is concerned.
struct Rig {
    inbox: Arc<Inbox>,
    recorder: Recorder,
    writer: JoinHandle<()>,
    kills: Metric<u64>,
}

impl Rig {
    fn new(dir: &Path, on: bool, host: Host) -> Self {
        let inbox = Arc::new(Inbox::default());
        inbox.enable(on);
        let (recorder, writer) = start_with(dir.to_owned(), inbox.clone(), host).unwrap();
        Self {
            inbox,
            recorder,
            writer,
            kills: Metric::Value(5),
        }
    }

    fn sample(&mut self, ms: u64, level: Level, figures: Option<&Arc<Figures>>) {
        let s = Sample {
            collected_at: Duration::from_millis(ms),
            data: SystemMetrics {
                physical_total_bytes: Metric::Value(16 << 30),
                available_bytes: Metric::Value(900 * MIB),
                oom_kills_total: self.kills,
                ..Default::default()
            },
        };
        self.recorder
            .observe(&s, level, level >= Level::High, || figures.cloned());
    }

    /// Wait until the writer has taken in everything sent so far.
    fn settle(&self) {
        let (done, wait) = channel();
        self.recorder.tx.send(Message::Settle(done)).unwrap();
        wait.recv().unwrap();
    }

    fn stop(self) {
        self.recorder.finish();
        self.writer.join().unwrap();
    }

    /// The daemon is gone without a normal stop.
    fn killed(self) {
        drop(self.recorder);
        self.writer.join().unwrap();
    }
}

fn records(dir: &Path) -> Vec<Vec<Line>> {
    let files = storage::incidents(dir).unwrap();
    files
        .iter()
        .map(|f| parse(&fs::read(&f.path).unwrap()))
        .collect()
}

fn only(dir: &Path) -> Vec<Line> {
    let mut all = records(dir);
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

fn ends(lines: &[Line]) -> Vec<How> {
    lines
        .iter()
        .filter_map(|l| match l {
            Line::End(e) => Some(e.how),
            _ => None,
        })
        .collect()
}

fn samples(lines: &[Line]) -> Vec<Level> {
    lines
        .iter()
        .filter_map(|l| match l {
            Line::Sample(s) => Some(s.level),
            _ => None,
        })
        .collect()
}

fn kills(lines: &[Line]) -> Vec<(u64, bool)> {
    lines
        .iter()
        .filter_map(|l| match l {
            Line::KernelKills(k) => Some((k.count, k.while_down)),
            _ => None,
        })
        .collect()
}

fn count(lines: &[Line], f: impl Fn(&Line) -> bool) -> usize {
    lines.iter().filter(|l| f(l)).count()
}

const EXE: &str = "/home/me/secret-project/bin/editor";
const UNIT: &str = "app-niri-fuzzel-4242.scope";

/// A scan with one app, whose processes have private details.
fn batch(mib: u64) -> Batch {
    let mut row = ProcessMetrics::new(4243);
    row.start_ticks = Metric::Value(7);
    row.name = Metric::Value("helper".into());
    row.executable = Metric::Value(EXE.into());
    row.app = Metric::Value(0);
    Batch {
        at: Some(Duration::from_secs(1)),
        rows: vec![Sample {
            collected_at: Duration::ZERO,
            data: row,
        }],
        apps: AppList {
            apps: vec![App {
                name: Metric::Value("editor".into()),
                unit: Some(UNIT.into()),
                app_bytes: Metric::Value(mib * MIB),
                swap_bytes: Metric::Value(0),
                ..Default::default()
            }],
            ..Default::default()
        },
        ..Default::default()
    }
}

fn guard(kill: bool, outcome: nerocore_ipc::Outcome) -> Record {
    Record {
        unix_seconds: timestamp(),
        event: Event::Guard {
            target: ProcessIdentity {
                pid: 4243,
                start_ticks: 7,
            },
            kill,
            outcome,
            processes: 3,
        },
        level: Level::Emergency,
        before_bytes: None,
        available_bytes: None,
        utilization_bps: None,
    }
}

#[test]
fn a_shortage_is_recorded_from_high_until_a_minute_after_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("incidents");
    let mut rig = Rig::new(&dir, true, host(A));
    rig.sample(0, Level::Elevated, None);
    let first = rig.inbox.figures(&batch(100)).unwrap();
    let mut next = batch(700);
    next.at = Some(Duration::from_secs(16));
    let second = rig.inbox.figures(&next).unwrap();
    // Samples come four times a second for 20 seconds, scans every 15.
    for i in 0..80 {
        let figures = if i < 60 { &first } else { &second };
        rig.sample(1000 + i * 250, Level::High, Some(figures));
    }
    // A rise is written at once.
    rig.sample(21_000, Level::Critical, Some(&second));
    rig.sample(21_250, Level::Critical, Some(&second));
    // The pressure comes back after 40 seconds.
    for s in (22..=60).chain(105..=160) {
        rig.sample(s * 1000, Level::Elevated, Some(&second));
        if s == 60 {
            rig.sample(61_000, Level::High, Some(&second));
        }
    }
    rig.sample(166_000, Level::Normal, Some(&second));
    rig.stop();

    let lines = only(&dir);
    let Line::Start(start) = &lines[0] else {
        panic!("{lines:?}")
    };
    assert_eq!(start.cause, Cause::Pressure);
    assert_eq!(start.boot_id.as_deref(), Some(A));
    assert_eq!(start.total_bytes, Metric::Value(16 << 30));
    let levels = samples(&lines);
    // 0, 5, 10 and 15 seconds, then the rise.
    assert_eq!(
        levels[..5],
        [vec![Level::High; 4], vec![Level::Critical]].concat()
    );
    assert!((20..35).contains(&levels.len()), "{}", levels.len());
    // Each scan is stored once, and the second shows the growth.
    let apps: Vec<_> = lines
        .iter()
        .filter_map(|l| match l {
            Line::Apps(f) => Some(f),
            _ => None,
        })
        .collect();
    assert_eq!(apps, [&*first, &*second]);
    assert_eq!(apps[1].growing[0].grown_bytes, 600 * MIB);
    assert_eq!(ends(&lines), [How::Recovered]);
    assert_eq!(lines.last(), Some(&Line::Journal(Journal { error: None })));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        for entry in fs::read_dir(&dir).unwrap() {
            assert_eq!(mode(&entry.unwrap().path()), 0o600);
        }
    }
}

#[test]
fn low_confidence_and_normal_levels_record_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(tmp.path(), true, host(A));
    for s in 0..100 {
        rig.sample(s * 1000, Level::Elevated, None);
    }
    let data = Sample {
        collected_at: Duration::from_secs(200),
        data: SystemMetrics::default(),
    };
    rig.recorder
        .observe(&data, Level::Emergency, false, || None);
    rig.stop();
    assert!(records(tmp.path()).is_empty());
}

#[test]
fn a_normal_stop_and_turning_it_off_finish_the_record() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("incidents");
    let mut rig = Rig::new(&dir, true, host(A));
    rig.sample(0, Level::High, None);
    rig.stop();
    let lines = only(&dir);
    assert_eq!(ends(&lines), [How::DaemonStopped]);
    // Stopping does not wait for the journal.
    let error = Some(Unavailable::NotCollected);
    assert_eq!(lines.last(), Some(&Line::Journal(Journal { error })));
    storage::delete_incidents(&dir).unwrap();

    let mut rig = Rig::new(&dir, true, host(A));
    rig.sample(0, Level::High, None);
    rig.settle();
    assert!(dir.join(STATE).exists());
    rig.inbox.enable(false);
    for s in 1..50 {
        rig.sample(s * 1000, Level::Critical, None);
        assert!(rig.inbox.figures(&batch(1)).is_none());
        rig.inbox
            .acted(&guard(true, nerocore_ipc::Outcome::Succeeded), || None);
    }
    rig.stop();
    let lines = only(&dir);
    assert_eq!(samples(&lines), [Level::High]);
    assert_eq!(ends(&lines), [How::RecordingOff]);
    assert!(!dir.join(STATE).exists());
}

#[test]
fn while_off_nothing_is_created() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("incidents");
    let mut rig = Rig::new(&dir, false, host(A));
    for s in 0..100 {
        rig.sample(s * 1000, Level::Emergency, None);
    }
    rig.stop();
    assert!(!dir.exists());
}

#[test]
fn a_lost_daemon_gets_one_verdict_and_the_kills_it_missed() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(tmp.path(), true, host(A));
    rig.sample(0, Level::High, None);
    // Seen and written while the daemon runs.
    rig.kills = Metric::Value(7);
    rig.sample(5000, Level::Critical, None);
    rig.killed();
    assert_eq!(ends(&only(tmp.path())), []);
    assert_eq!(kills(&only(tmp.path())), [(2, false)]);

    // The kernel ended the daemon and another process.
    let mut rig = Rig::new(tmp.path(), true, host(A));
    rig.kills = Metric::Value(9);
    rig.sample(0, Level::Normal, None);
    rig.stop();
    let lines = only(tmp.path());
    assert_eq!(ends(&lines), [How::DaemonLost]);
    assert_eq!(kills(&lines), [(2, false), (2, true)]);
    assert_eq!(lines.last(), Some(&Line::Journal(Journal { error: None })));

    // Neither the next daemon nor another boot judges it again.
    for boot in [A, B] {
        let mut rig = Rig::new(tmp.path(), true, host(boot));
        rig.kills = Metric::Value(if boot == A { 9 } else { 0 });
        rig.sample(0, Level::Normal, None);
        rig.stop();
        assert_eq!(only(tmp.path()), lines);
    }
}

#[test]
fn a_restarted_computer_is_told_apart_and_a_half_written_line_is_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(tmp.path(), true, host(A));
    rig.sample(0, Level::High, None);
    rig.sample(5000, Level::Emergency, None);
    rig.killed();
    let path = &storage::incidents(tmp.path()).unwrap()[0].path;
    let whole = fs::read(path).unwrap();
    fs::write(path, &whole[..whole.len() - 9]).unwrap();

    // The verdict does not depend on whether recording is still on.
    let mut rig = Rig::new(tmp.path(), false, host(B));
    rig.sample(0, Level::Normal, None);
    rig.stop();
    let lines = only(tmp.path());
    assert_eq!(samples(&lines), [Level::High]);
    assert_eq!(ends(&lines), [How::Restarted]);
    let text = fs::read_to_string(path).unwrap();
    assert_eq!(text.lines().last().unwrap().find("{\"end\""), Some(0));
}

#[test]
fn a_file_without_any_line_is_deleted_at_the_start() {
    let tmp = tempfile::tempdir().unwrap();
    let now = timestamp();
    fs::write(incident_path(tmp.path(), now), "").unwrap();
    fs::write(incident_path(tmp.path(), now - 5), "{\"start\":{\"for").unwrap();
    fs::write(tmp.path().join(".tmpX"), "x").unwrap();
    Rig::new(tmp.path(), true, host(A)).stop();
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[test]
fn kills_without_a_record_get_their_own() {
    let tmp = tempfile::tempdir().unwrap();
    let run = |boot, total, on| {
        let mut rig = Rig::new(tmp.path(), on, host(boot));
        rig.kills = Metric::Value(total);
        rig.sample(0, Level::Normal, None);
        rig.stop();
    };
    // The first total is only a starting point.
    run(A, 5, true);
    run(A, 5, true);
    assert!(records(tmp.path()).is_empty());
    run(A, 8, true);
    let lines = only(tmp.path());
    assert!(matches!(&lines[0], Line::Start(s) if s.cause == Cause::MissedKills));
    assert_eq!(kills(&lines), [(3, true)]);
    assert_eq!(ends(&lines), [How::NotWatched]);
    // The counter starts again with a new boot.
    run(B, 1, true);
    assert_eq!(kills(&records(tmp.path())[1]), [(1, true)]);
    // Kills while recording was off are not reported later.
    run(B, 1, false);
    run(B, 6, true);
    assert_eq!(records(tmp.path()).len(), 2);
}

#[test]
fn kills_and_guard_actions_just_before_the_start_are_included() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(tmp.path(), true, host(A));
    rig.sample(0, Level::Normal, None);
    rig.kills = Metric::Value(6);
    rig.sample(1000, Level::Normal, None);
    // More than a minute later, the kill has nothing to do with it.
    rig.sample(70_000, Level::Normal, None);
    rig.kills = Metric::Value(9);
    rig.sample(71_000, Level::Normal, None);
    rig.sample(80_000, Level::High, None);
    rig.stop();
    assert_eq!(kills(&only(tmp.path())), [(3, false)]);
}

#[test]
fn a_guard_action_starts_a_record_with_the_name_of_the_app() {
    use nerocore_ipc::Outcome as Result;
    let tmp = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(tmp.path(), true, host(A));
    let scan = Arc::new(batch(100));
    let act = |rig: &Rig, record| rig.inbox.acted(&record, || Some(scan.clone()));
    rig.sample(0, Level::Normal, None);
    for ignored in [Result::Preview, Result::Attempt, Result::Failed] {
        act(&rig, guard(true, ignored));
        rig.sample(1000, Level::Normal, None);
        assert!(rig.recorder.open.is_none(), "{ignored:?}");
    }
    act(&rig, guard(true, Result::Succeeded));
    rig.sample(2000, Level::Normal, None);
    let mut recovery = guard(false, Result::Succeeded);
    recovery.event = Event::Recovery {
        target: ProcessIdentity {
            pid: 1,
            start_ticks: 1,
        },
        action: Some(Action::Pause),
        outcome: Result::Succeeded,
    };
    act(&rig, recovery);
    rig.sample(2100, Level::Normal, None);
    rig.stop();
    let lines = only(tmp.path());
    assert!(matches!(&lines[0], Line::Start(s) if s.cause == Cause::Guard));
    let actions: Vec<_> = lines
        .iter()
        .filter_map(|l| match l {
            Line::Action(a) => Some((a.by, a.name.as_deref(), a.action, a.outcome, a.processes)),
            _ => None,
        })
        .collect();
    let editor = Some("editor");
    assert_eq!(
        actions,
        [
            (Actor::Guard, editor, Action::Terminate, Outcome::Failed, 3),
            (Actor::Guard, editor, Action::Terminate, Outcome::Ended, 3),
            // Not in the last scan, so the name is unknown.
            (Actor::Recovery, None, Action::Pause, Outcome::Requested, 1),
        ]
    );
}

#[test]
fn only_display_names_reach_the_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = host(A);
    let group = format!("/user.slice/user-1000.slice/user@1000.service/app.slice/{UNIT}");
    h.journal = Box::new(move |_, _, _| {
        let line = |transport: &str, text: Value| {
            serde_json::json!({
                "__REALTIME_TIMESTAMP": "1800000000123456",
                "__CURSOR": "secret-cursor",
                "_TRANSPORT": transport,
                "MESSAGE": text,
            })
            .to_string()
        };
        let kernel = format!("Out of memory: Killed process 4243 ({EXE}) total-vm:1kB");
        let oomd = |group: &str| format!("Killed {group} due to memory used (1) / total (2)");
        let lines = [
            line("kernel", kernel.as_bytes().into()),
            line("journal", oomd(&group).into()),
            line("journal", oomd("/user.slice/secret-other.scope").into()),
            line("kernel", "secret-unrelated".into()),
            "{\"cut".into(),
        ];
        Ok(lines.join("\n").into_bytes())
    });
    let mut rig = Rig::new(tmp.path(), true, h);
    let figures = rig.inbox.figures(&batch(100)).unwrap();
    rig.sample(0, Level::High, Some(&figures));
    let scan = Arc::new(batch(100));
    rig.inbox
        .acted(&guard(true, nerocore_ipc::Outcome::Succeeded), || {
            Some(scan)
        });
    for s in [5, 70, 131] {
        rig.sample(s * 1000, Level::Normal, Some(&figures));
    }
    rig.stop();

    let lines = only(tmp.path());
    let found: Vec<_> = lines
        .iter()
        .filter_map(|l| match l {
            Line::Message(m) => Some((m.by, m.name.as_deref(), m.unix_seconds)),
            _ => None,
        })
        .collect();
    assert_eq!(
        found,
        [
            (Reporter::Kernel, Some("editor"), 1_800_000_000),
            (Reporter::SystemdOomd, Some("editor"), 1_800_000_000),
            (Reporter::SystemdOomd, None, 1_800_000_000),
        ]
    );
    for entry in fs::read_dir(tmp.path()).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap();
        for private in ["secret", "fuzzel", "scope", "slice", "/", "4242", "4243"] {
            assert!(!text.contains(private), "{private} in {text}");
        }
    }
}

#[test]
fn an_unreadable_journal_is_named_as_the_reason() {
    for (boot, error) in [
        (Some(A), Unavailable::PermissionDenied),
        (Some(A), Unavailable::TimedOut),
        (None, Unavailable::Unsupported),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = host(A);
        h.boot_id = boot.map(Into::into);
        h.journal = Box::new(move |_, _, _| Err(error));
        let mut rig = Rig::new(tmp.path(), true, h);
        rig.sample(0, Level::High, None);
        rig.sample(1000, Level::Normal, None);
        rig.sample(61_000, Level::Normal, None);
        rig.stop();
        let lines = only(tmp.path());
        assert_eq!(ends(&lines), [How::Recovered]);
        let error = Some(error);
        assert_eq!(lines.last(), Some(&Line::Journal(Journal { error })));
    }
}

#[test]
fn a_full_disk_drops_figures_but_keeps_the_story() {
    let tmp = tempfile::tempdir().unwrap();
    let full = Arc::new(AtomicBool::new(true));
    let mut h = host(A);
    let disk = full.clone();
    h.append = Box::new(move |path, data| {
        if disk.load(Ordering::Acquire) {
            // The last free bytes take a part of a line.
            append(path, &data[..data.len().min(30)])?;
            return Err(io::ErrorKind::StorageFull.into());
        }
        append(path, data)
    });
    let mut rig = Rig::new(tmp.path(), true, h);
    let figures = rig.inbox.figures(&batch(100)).unwrap();
    rig.sample(0, Level::High, Some(&figures));
    rig.sample(5000, Level::High, None);
    rig.kills = Metric::Value(6);
    rig.sample(10_000, Level::High, None);
    rig.settle();
    full.store(false, Ordering::Release);
    rig.sample(15_000, Level::Critical, None);
    rig.stop();
    let lines = only(tmp.path());
    assert!(matches!(lines[0], Line::Start(_)), "{lines:?}");
    assert_eq!(lines[1], Line::Lost { entries: 3 });
    assert_eq!(kills(&lines), [(1, false)]);
    assert_eq!(samples(&lines), [Level::Critical]);
    assert_eq!(ends(&lines), [How::DaemonStopped]);
    assert_eq!(count(&lines, |l| matches!(l, Line::Lost { .. })), 1);
}

#[test]
fn the_kernels_total_is_saved_once_the_folder_is_writable() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("incidents");
    fs::write(&dir, "in the way").unwrap();
    let mut rig = Rig::new(&dir, true, host(A));
    rig.sample(0, Level::Normal, None);
    rig.settle();
    fs::remove_file(&dir).unwrap();
    rig.settle();
    let known: Known = serde_json::from_slice(&fs::read(dir.join(STATE)).unwrap()).unwrap();
    assert_eq!((known.boot_id.as_deref(), known.kills_total), (Some(A), 5));
    rig.stop();
}

/// Run `work` and fail instead of hanging if it never returns.
fn within(limit: Duration, work: impl FnOnce() + Send + 'static) {
    let (done, wait) = channel();
    let worker = thread::spawn(move || {
        work();
        let _ = done.send(());
    });
    match wait.recv_timeout(limit) {
        Ok(()) => worker.join().unwrap(),
        Err(_) if worker.is_finished() => worker.join().unwrap(),
        Err(_) => panic!("still blocked after {limit:?}"),
    }
}

/// A disk that hangs until `Sender` is used.
fn stalled(boot: &str) -> (Host, Sender<()>, Receiver<()>) {
    let (release, wait) = channel::<()>();
    let (reached, hangs) = channel();
    let mut h = host(boot);
    h.append = Box::new(move |path, data| {
        let _ = reached.send(());
        let _ = wait.recv();
        append(path, data)
    });
    (h, release, hangs)
}

#[test]
fn a_blocked_writer_does_not_delay_sampling() {
    within(Duration::from_secs(20), || {
        let tmp = tempfile::tempdir().unwrap();
        let (h, release, hangs) = stalled(A);
        let mut rig = Rig::new(tmp.path(), true, h);
        let figures = rig.inbox.figures(&batch(100)).unwrap();
        rig.sample(0, Level::High, Some(&figures));
        hangs.recv().unwrap();
        // Ten hours of samples and a kernel kill, with the disk hanging.
        let mut slowest = Duration::ZERO;
        for s in 1..=36_000 {
            if s == 30_000 {
                rig.kills = Metric::Value(6);
            }
            let started = Instant::now();
            rig.sample(s * 1000, Level::Critical, Some(&figures));
            slowest = slowest.max(started.elapsed());
        }
        assert!(slowest < Duration::from_millis(200), "{slowest:?}");
        assert!(rig.recorder.lost.load(Ordering::Relaxed) > 7000);
        assert!(rig.recorder.backlog.len() <= MAX_BACKLOG);
        // The disk answers again.
        drop(release);
        rig.settle();
        rig.sample(36_010_000, Level::Critical, Some(&figures));
        rig.stop();
        let lines = only(tmp.path());
        assert!(
            count(
                &lines,
                |l| matches!(l, Line::Lost { entries } if *entries > 7000)
            ) == 1
        );
        // The kill was not dropped.
        assert_eq!(kills(&lines), [(1, false)]);
        assert_eq!(ends(&lines), [How::DaemonStopped]);
    });
}

#[test]
fn a_busy_scan_or_worker_does_not_delay_sampling() {
    within(Duration::from_secs(20), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut rig = Rig::new(tmp.path(), true, host(A));
        let inbox = rig.inbox.clone();
        let tracker = inbox.tracker.lock().unwrap();
        let actions = inbox.actions.lock().unwrap();
        for s in 0..20 {
            rig.sample(s * 1000, Level::High, None);
        }
        drop((tracker, actions));
        rig.stop();
        assert_eq!(samples(&only(tmp.path())).len(), 4);
    });
}

#[test]
fn a_record_the_user_deleted_stays_deleted() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(tmp.path(), true, host(A));
    rig.sample(0, Level::High, None);
    rig.settle();
    assert_eq!(storage::delete_incidents(tmp.path()).unwrap(), 1);
    for s in 1..100 {
        rig.sample(s * 1000, Level::Critical, None);
    }
    rig.settle();
    assert!(records(tmp.path()).is_empty());
    // It ends, and the next shortage is recorded again.
    rig.sample(101_000, Level::Normal, None);
    rig.sample(161_000, Level::Normal, None);
    rig.sample(170_000, Level::High, None);
    rig.stop();
    assert_eq!(samples(&only(tmp.path())), [Level::High]);
}

#[test]
fn count_size_and_age_are_limited() {
    let ids = |dir: &Path| -> Vec<u64> {
        let files = storage::incidents(dir).unwrap();
        files.iter().map(|f| f.id).collect()
    };
    let now = 100 * 86400;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let put = |id, bytes| fs::write(incident_path(dir, id), vec![b' '; bytes]).unwrap();
    // A month old, and just younger.
    put(now - MAX_AGE, 1);
    put(now - MAX_AGE + 1, 1);
    clean(dir, now, None).unwrap();
    assert_eq!(ids(dir), [now - MAX_AGE + 1]);
    // Room for one more within the count.
    for i in 1..=25 {
        put(now - i, 1);
    }
    clean(dir, now, None).unwrap();
    assert_eq!(
        ids(dir),
        (1..=19).rev().map(|i| now - i).collect::<Vec<_>>()
    );
    // Within the size.
    put(now - 18, (MAX_TOTAL - MAX_FILE) as usize - 2);
    clean(dir, now, None).unwrap();
    assert_eq!(ids(dir).len(), 17);
    // Records from the future do not push out others.
    for i in 1..=25 {
        put(now * 2 + i, 1);
    }
    clean(dir, now, None).unwrap();
    assert_eq!(
        ids(dir)[..17],
        (1..=17).rev().map(|i| now - i).collect::<Vec<_>>()
    );
    assert_eq!(ids(dir).len(), 19);
    // The current record is never deleted.
    let current = incident_path(dir, 5);
    put(5, 1);
    clean(dir, now, Some(&current)).unwrap();
    assert!(current.exists());
}

#[test]
fn a_long_record_keeps_its_start_and_its_latest_minutes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = host(A);
    // Leave out the flush. This writes a day of samples.
    h.append = Box::new(|path, data| {
        fs::OpenOptions::new()
            .append(true)
            .open(path)?
            .write_all(data)
    });
    let mut rig = Rig::new(tmp.path(), true, h);
    let mut figures = rig.inbox.figures(&batch(100)).unwrap();
    for i in 0..24 * 720 {
        if i % 3 == 0 {
            figures = rig.inbox.figures(&batch(100 + i)).unwrap();
        }
        // The kernel ends something every few minutes.
        rig.kills = Metric::Value(5 + i / 50);
        let level = if i < 5 { Level::Emergency } else { Level::High };
        rig.sample(i * 5000, level, Some(&figures));
        if i % 16 == 0 {
            rig.settle();
        }
        if i % 720 == 0 {
            let size = storage::incidents(tmp.path()).unwrap()[0].bytes;
            assert!(size <= MAX_FILE, "{size}");
        }
    }
    rig.stop();
    let file = &storage::incidents(tmp.path()).unwrap()[0];
    assert!((MAX_FILE / 3..=MAX_FILE).contains(&file.bytes), "{file:?}");
    let lines = only(tmp.path());
    assert!(matches!(lines[0], Line::Start(_)));
    assert_eq!(samples(&lines)[0], Level::Emergency);
    assert_eq!(count(&lines, |l| matches!(l, Line::Lost { .. })), 0);
    // Kills are not figures, and none was thinned out.
    let total: u64 = kills(&lines).iter().map(|k| k.0).sum();
    assert_eq!(total, (24 * 720 - 1) / 50);
    assert_eq!(ends(&lines), [How::DaemonStopped]);
}

#[test]
fn thinning_can_always_make_room() {
    let line = b"{\"kernel_kills\":{}}\n";
    let data = line.repeat(1000);
    assert_eq!(thin(&data, false).len(), data.len());
    let small = thin(&data, true);
    assert!(small.len() < data.len() * 2 / 3, "{}", small.len());
    // A torn last line does not swallow the next one.
    assert!(thin(b"{\"start\":1}\n{\"sam", false).ends_with(b"{\"sam\n"));
    assert!(thin(b"", true).is_empty());
}

#[test]
fn an_unfinished_record_is_told_once_and_a_finished_one_never() {
    let run = |dir: &Path, boot, stop_first: bool| {
        let mut rig = Rig::new(dir, true, host(A));
        rig.sample(0, Level::High, None);
        if stop_first {
            rig.stop();
        } else {
            rig.killed();
        }
        let next = |boot| {
            let mut rig = Rig::new(dir, true, host(boot));
            rig.sample(0, Level::Normal, None);
            rig.settle();
            let told = rig.inbox.take_unfinished();
            assert!(rig.inbox.take_unfinished().is_none());
            rig.stop();
            told
        };
        (next(boot), next(boot))
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = |n: &str| tmp.path().join(n);
    let (first, second) = run(&dir("restart"), B, false);
    let (_, text) = first.expect("the PC restarted");
    assert!(text.contains("the PC restarted"), "{text}");
    assert_eq!(second, None);
    let (first, second) = run(&dir("lost"), A, false);
    assert!(first.unwrap().1.contains("stopped unexpectedly"));
    assert_eq!(second, None);
    assert_eq!(run(&dir("stopped"), B, true), (None, None));

    // The daemon was killed in the calm minute after the shortage.
    let calm = dir("calm");
    let mut rig = Rig::new(&calm, true, host(A));
    rig.sample(0, Level::High, None);
    rig.sample(6000, Level::Normal, None);
    rig.killed();
    let rig = Rig::new(&calm, true, host(B));
    rig.settle();
    assert_eq!(rig.inbox.take_unfinished(), None);
    rig.stop();
    assert_eq!(ends(&only(&calm)), [How::Recovered]);
}
