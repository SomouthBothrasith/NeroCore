//! Every test uses a simulated system. No real process is signalled.
use super::*;
use crate::{monitor::Shared, warnings::GuardNotices};
use nerocore_engine::{config::Guard, snapshot::ProcessIdentity};
use nerocore_platform::control::{GuardAncestor, GuardUsage};
use std::{
    sync::{Arc, Mutex, atomic::Ordering},
    time::Instant,
};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
/// On 16 GiB the defaults close below 655 MiB and kill below 327 MiB.
const TOTAL: u64 = 16 * GIB;

fn app(pid: u32, exe: &str, rss_mib: u64, oom: u32) -> GuardCandidate {
    GuardCandidate {
        identity: ProcessIdentity {
            pid,
            start_ticks: u64::from(pid) * 10,
        },
        parent_pid: Some(1),
        // As the kernel cuts it.
        name: exe.rsplit('/').next().unwrap().chars().take(15).collect(),
        executable: exe.into(),
        resident_bytes: rss_mib * MIB,
        oom_score: oom,
        scope: None,
    }
}

#[test]
fn the_notification_has_the_whole_name() {
    let named = |exe| describe(&app(7, exe, 1, 1));
    assert_eq!(
        named("/usr/bin/gnome-calculator"),
        "gnome-calculator (PID 7)"
    );
    assert_eq!(named("/usr/bin/a<b>"), "ab (PID 7)");
}

/// The same process in an application scope.
fn scoped(c: GuardCandidate, scope: &str) -> GuardCandidate {
    GuardCandidate {
        scope: Some(scope.into()),
        ..c
    }
}

/// How a simulated process answers the guard's signals.
#[derive(Clone, Copy)]
enum Answer {
    /// Exits this long after SIGTERM.
    Closes(Duration),
    /// Ignores SIGTERM.
    Ignores,
    /// Outlives even SIGKILL, as in an uninterruptible wait.
    Survives,
}

#[derive(Default)]
struct World {
    clock: Duration,
    available: u64,
    swap_total: u64,
    swap_free: u64,
    /// Values returned by the next memory reads, before `available`.
    script: VecDeque<u64>,
    candidates: Vec<GuardCandidate>,
    answers: HashMap<u32, Answer>,
    /// Memory each process returns when it exits.
    frees: HashMap<u32, u64>,
    /// Memory each process returns that is not counted as available yet.
    listed: HashMap<u32, u64>,
    uncounted: u64,
    exits: HashMap<u32, Duration>,
    exited: Vec<u32>,
    signals: Vec<(Duration, u32, bool)>,
    /// The process changed identity after it was listed.
    stale: bool,
    /// When the first signal arrived, in real time.
    signalled: Option<Instant>,
    /// The guard's memory is locked, or why locking is refused.
    locked: bool,
    lock_refused: Option<String>,
    /// Candidate listings, each with the capacity of the list it filled.
    listings: Vec<usize>,
    /// Processes in a scope that are not candidates, such as a session
    /// service.
    unlisted: Vec<(String, u32)>,
    /// Processes that are not candidates, such as a service.
    others: HashMap<u32, GuardAncestor>,
    /// Processes out of the guard's reach: PID, name and MiB.
    beyond: Vec<(u32, &'static [u8], u64)>,
    /// The next readings of every process that miss some, and when each was.
    unreadable: usize,
    looked: Vec<Duration>,
    /// Runs once, right after the first signal.
    after_signal: Option<Box<dyn FnOnce() + Send>>,
    /// The final check of a scope fails, as if a process in it changed.
    scope_refused: bool,
}

impl World {
    /// Schedule how a process answers a signal.
    fn answer(&mut self, pid: u32, kill: bool) {
        let now = self.clock;
        self.signalled.get_or_insert_with(Instant::now);
        self.signals.push((now, pid, kill));
        let at = match (kill, self.answers.get(&pid).copied()) {
            (_, Some(Answer::Survives)) => None,
            (true, _) => Some(now + Duration::from_millis(50)),
            (false, Some(Answer::Closes(after))) => Some(now + after),
            (false, _) => None,
        };
        if let Some(at) = at {
            let sooner = self.exits.get(&pid).map_or(at, |old| at.min(*old));
            self.exits.insert(pid, sooner);
        }
    }

    fn members(&self, scope: &str) -> Vec<u32> {
        let listed = self
            .candidates
            .iter()
            .filter(|c| c.scope.as_deref() == Some(scope))
            .map(|c| c.identity.pid);
        let unlisted = self
            .unlisted
            .iter()
            .filter(|(s, _)| s == scope)
            .map(|(_, pid)| *pid);
        listed.chain(unlisted).collect()
    }

    fn settle(&mut self) {
        let now = self.clock;
        let due: Vec<u32> = self
            .exits
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(pid, _)| *pid)
            .collect();
        for pid in due {
            self.exits.remove(&pid);
            self.exited.push(pid);
            self.candidates.retain(|c| c.identity.pid != pid);
            self.available += self.frees.get(&pid).copied().unwrap_or(0);
            self.uncounted += self.listed.get(&pid).copied().unwrap_or(0);
        }
    }
}

#[derive(Clone, Default)]
struct Mock(Arc<Mutex<World>>);

impl Mock {
    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }
}

impl GuardSystem for Mock {
    fn now(&self) -> Duration {
        self.world().clock
    }
    fn sleep(&mut self, duration: Duration) {
        let mut w = self.world();
        w.clock += duration;
        w.settle();
    }
    fn memory(&mut self) -> Result<GuardMemory, String> {
        let mut w = self.world();
        w.settle();
        let available = w.script.pop_front().unwrap_or(w.available);
        Ok(GuardMemory {
            total: TOTAL,
            available,
            swap_total: w.swap_total,
            swap_free: w.swap_free,
        })
    }
    fn uncounted(&mut self) -> u64 {
        self.world().uncounted
    }
    fn candidates(&mut self, out: &mut Vec<GuardCandidate>) -> Result<(), String> {
        let mut w = self.world();
        w.settle();
        out.clone_from(&w.candidates);
        w.listings.push(out.capacity());
        Ok(())
    }
    fn usage(&mut self, out: &mut Vec<GuardUsage>, _: Duration) -> bool {
        let mut w = self.world();
        w.settle();
        let now = w.clock;
        w.looked.push(now);
        let row = |pid, uid, name: &[u8], private_bytes| {
            let mut fixed = [0; 16];
            fixed[..name.len()].copy_from_slice(name);
            GuardUsage {
                pid,
                uid,
                name: fixed,
                private_bytes,
                shared_bytes: 0,
            }
        };
        out.clear();
        for c in &w.candidates {
            let name = c.name.as_bytes();
            out.push(row(c.identity.pid, 1000, name, c.resident_bytes));
        }
        out.extend(w.beyond.iter().map(|b| row(b.0, 0, b.1, b.2 * MIB)));
        let missing = w.unreadable > 0;
        w.unreadable = w.unreadable.saturating_sub(1);
        !missing
    }
    fn ancestor(&mut self, pid: u32) -> Result<Option<GuardAncestor>, String> {
        let w = self.world();
        if pid <= 1 {
            return Ok(None);
        }
        let listed = w.candidates.iter().find(|c| c.identity.pid == pid);
        listed
            .map(|c| GuardAncestor {
                executable: c.executable.clone(),
                parent_pid: c.parent_pid.unwrap_or(1),
                start_ticks: c.identity.start_ticks,
            })
            .or_else(|| w.others.get(&pid).cloned())
            .map(Some)
            .ok_or("unknown".into())
    }
    fn lock(&mut self) -> Result<u64, String> {
        let mut w = self.world();
        match w.lock_refused.clone() {
            Some(why) => Err(why),
            None => {
                w.locked = true;
                Ok(4 * MIB)
            }
        }
    }
    fn unlock(&mut self) {
        self.world().locked = false;
    }
    fn signal(&mut self, target: &GuardCandidate, kill: bool) -> Result<(), String> {
        let mut w = self.world();
        if w.stale || w.exited.contains(&target.identity.pid) {
            return Err("final identity or eligibility check failed".into());
        }
        w.answer(target.identity.pid, kill);
        if let Some(then) = w.after_signal.take() {
            then();
        }
        Ok(())
    }
    fn scope_members(&mut self, scope: &str) -> Result<Vec<u32>, String> {
        let mut w = self.world();
        w.settle();
        Ok(w.members(scope))
    }
    fn signal_scope(
        &mut self,
        scope: &str,
        executable: &std::path::Path,
        kill: bool,
    ) -> Result<usize, String> {
        let mut w = self.world();
        w.settle();
        let members = w.members(scope);
        let eligible = members.iter().all(|pid| {
            w.candidates
                .iter()
                .any(|c| c.identity.pid == *pid && c.executable == executable)
        });
        if w.scope_refused || !eligible || members.is_empty() {
            return Err("a process in the application scope is not eligible".into());
        }
        for pid in &members {
            w.answer(*pid, kill);
        }
        Ok(members.len())
    }
    fn scope_running(&mut self, scope: &str) -> bool {
        let mut w = self.world();
        w.settle();
        !w.members(scope).is_empty()
    }
    fn running(&mut self, id: ProcessIdentity) -> bool {
        let mut w = self.world();
        w.settle();
        !w.exited.contains(&id.pid)
    }
}

fn plan() -> Plan {
    Plan {
        guard: Guard {
            enabled: true,
            ..Guard::default()
        },
        paused: false,
        policy: Policy::default(),
    }
}

/// A shortage with two applications. The larger one frees `frees` when it ends.
fn shortage(available: u64, answer: Answer, frees: u64) -> Mock {
    let mock = Mock::default();
    {
        let mut w = mock.world();
        w.available = available;
        w.candidates = vec![
            app(100, "/usr/bin/small", 200, 300),
            app(200, "/usr/bin/big", 3000, 700),
        ];
        w.answers.insert(200, answer);
        w.frees.insert(200, frees);
    }
    mock
}

const YES: &dyn Fn() -> bool = &|| true;

fn outcomes(r: &Report) -> Vec<(bool, Outcome)> {
    r.records
        .iter()
        .map(|r| match r.event {
            Event::Guard { kill, outcome, .. } => (kill, outcome),
            _ => panic!("unexpected event"),
        })
        .collect()
}

#[test]
fn no_action_above_the_thresholds_while_paused_or_in_dry_run() {
    let mock = shortage(GIB, Answer::Closes(Duration::ZERO), GIB);
    let mut engine = Engine::new(mock.clone());
    assert_eq!(
        engine.evaluate(&plan(), Level::Critical, YES),
        Report::default()
    );

    mock.world().available = 300 * MIB;
    let paused = Plan {
        paused: true,
        ..plan()
    };
    assert_eq!(
        engine.evaluate(&paused, Level::Emergency, YES),
        Report::default()
    );
    assert_eq!(
        engine.evaluate(&plan(), Level::Emergency, &|| false),
        Report::default()
    );
    let mut off = plan();
    off.guard.enabled = false;
    assert_eq!(
        engine.evaluate(&off, Level::Emergency, YES),
        Report::default()
    );

    // Swap that is not nearly full holds the guard back unless swap is ignored.
    {
        let mut w = mock.world();
        w.swap_total = 4 * GIB;
        w.swap_free = 2 * GIB;
    }
    assert_eq!(
        engine.evaluate(&plan(), Level::Emergency, YES),
        Report::default()
    );

    // A dry run records once per shortage and signals nothing.
    let mut dry = plan();
    dry.guard.dry_run = true;
    dry.guard.swap_percent = 100;
    let first = engine.evaluate(&dry, Level::Emergency, YES);
    assert_eq!(outcomes(&first), [(true, Outcome::Preview)]);
    assert!(
        first
            .notice
            .unwrap()
            .starts_with("Dry run: the freeze guard would kill big (PID 200)")
    );
    let listed = mock.world().listings.len();
    assert!(
        engine
            .evaluate(&dry, Level::Emergency, YES)
            .records
            .is_empty()
    );
    // Later checks in the same shortage do not list processes again.
    assert_eq!(mock.world().listings.len(), listed);
    assert!(mock.world().signals.is_empty());
}

/// A browser-like application: a main process and four renderers in one
/// scope, 2.4 GiB in all. The guard targets a renderer, the highest OOM
/// score, which holds only 500 MiB.
const BROWSER: &str = "user.slice/user-1000.slice/user@1000.service/app.slice/app-browser-7.scope";

fn browser(answer: Answer) -> Mock {
    let mock = Mock::default();
    {
        let mut w = mock.world();
        // Between the kill and close thresholds, so SIGTERM comes first.
        w.available = 500 * MIB;
        w.candidates = vec![scoped(app(300, "/opt/browser/browser", 400, 300), BROWSER)];
        for pid in 301..305 {
            w.candidates.push(scoped(
                GuardCandidate {
                    parent_pid: Some(300),
                    ..app(pid, "/opt/browser/browser", 500, 600 + pid)
                },
                BROWSER,
            ));
            w.answers.insert(pid, answer);
            w.frees.insert(pid, 500 * MIB);
        }
        w.answers.insert(300, answer);
        w.frees.insert(300, 400 * MIB);
    }
    mock
}

fn processes(report: &Report) -> Vec<u32> {
    report
        .records
        .iter()
        .map(|r| match r.event {
            Event::Guard { processes, .. } => processes,
            _ => unreachable!(),
        })
        .collect()
}

#[test]
fn whole_applications_end_as_one_unit() {
    // The scope runs one program, and the target holds a fifth of it: the
    // whole application closes together.
    let mock = browser(Answer::Closes(Duration::from_millis(300)));
    let mut engine = Engine::new(mock.clone());
    let report = engine.evaluate(&plan(), Level::Emergency, YES);
    let signalled: Vec<u32> = mock.world().signals.iter().map(|s| s.1).collect();
    assert_eq!(signalled, [300, 301, 302, 303, 304]);
    assert!(mock.world().signals.iter().all(|s| !s.2), "only SIGTERM");
    assert_eq!(
        outcomes(&report),
        [(false, Outcome::Attempt), (false, Outcome::Succeeded)]
    );
    assert_eq!(processes(&report), [5, 5]);
    let notice = report.notice.unwrap();
    assert!(
        notice.contains("closed browser (PID 304) and the other 4 processes of its application"),
        "{notice}"
    );

    // Ignoring SIGTERM, the whole scope is killed after the wait.
    let mock = browser(Answer::Ignores);
    let mut engine = Engine::new(mock.clone());
    let report = engine.evaluate(&plan(), Level::Emergency, YES);
    let kills = mock.world().signals.iter().filter(|s| s.2).count();
    assert_eq!(kills, 5);
    assert_eq!(
        outcomes(&report),
        [
            (false, Outcome::Attempt),
            (true, Outcome::Attempt),
            (true, Outcome::Succeeded)
        ]
    );
    assert_eq!(processes(&report), [5, 5, 5]);

    // A dry run names the whole application.
    let mock = browser(Answer::Ignores);
    let mut dry = plan();
    dry.guard.dry_run = true;
    let report = Engine::new(mock.clone()).evaluate(&dry, Level::Emergency, YES);
    assert_eq!(processes(&report), [5]);
    assert!(report.notice.unwrap().contains("and the other 4 processes"));
    assert!(mock.world().signals.is_empty());
}

#[test]
fn only_the_process_ends_unless_the_scope_is_one_eligible_application() {
    let only_target = |mock: &Mock| {
        let report = Engine::new(mock.clone()).evaluate(&plan(), Level::Emergency, YES);
        let signalled: Vec<u32> = mock.world().signals.iter().map(|s| s.1).collect();
        (signalled, processes(&report))
    };
    // The target holds most of the scope's memory.
    let mock = browser(Answer::Closes(Duration::ZERO));
    for c in &mut mock.world().candidates {
        if c.identity.pid == 304 {
            c.resident_bytes = 3 * GIB;
        }
    }
    assert_eq!(only_target(&mock), (vec![304], vec![1, 1]));

    // Another program runs in the scope, as in a terminal.
    let mock = browser(Answer::Closes(Duration::ZERO));
    mock.world().candidates[0].executable = "/usr/bin/zsh".into();
    assert_eq!(only_target(&mock), (vec![304], vec![1, 1]));

    // A process that is not a candidate, such as a session service.
    let mock = browser(Answer::Closes(Duration::ZERO));
    mock.world().unlisted.push((BROWSER.into(), 399));
    assert_eq!(only_target(&mock), (vec![304], vec![1, 1]));

    // A rule protects the children of the process that started one member.
    let mock = browser(Answer::Closes(Duration::ZERO));
    {
        let mut w = mock.world();
        w.candidates.push(app(50, "/usr/bin/launcher", 10, 0));
        w.candidates[2].parent_pid = Some(50);
    }
    let rules: Policy = serde_json::from_value(serde_json::json!({
        "rules": [{
            "name": "launcher",
            "executables": ["/usr/bin/launcher"],
            "protected": true,
            "track_children": true
        }]
    }))
    .unwrap();
    let report = Engine::new(mock.clone()).evaluate(
        &Plan {
            policy: rules,
            ..plan()
        },
        Level::Emergency,
        YES,
    );
    assert_eq!(processes(&report), [1, 1]);
    assert_eq!(mock.world().signals.len(), 1);

    // The scope changed before the signal: fall back to the target alone.
    let mock = browser(Answer::Closes(Duration::ZERO));
    mock.world().scope_refused = true;
    assert_eq!(only_target(&mock), (vec![304], vec![1, 1]));
}

#[test]
fn memory_that_recovers_before_the_signal_prevents_the_action() {
    let mock = shortage(300 * MIB, Answer::Closes(Duration::ZERO), GIB);
    mock.world().script = [300 * MIB, 2 * GIB].into();
    let mut engine = Engine::new(mock.clone());
    assert_eq!(
        engine.evaluate(&plan(), Level::Emergency, YES),
        Report::default()
    );
    assert!(mock.world().signals.is_empty());
}

#[test]
fn an_identity_change_before_the_signal_denies_the_action() {
    let mock = shortage(300 * MIB, Answer::Closes(Duration::ZERO), GIB);
    mock.world().stale = true;
    let mut engine = Engine::new(mock.clone());
    let report = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(outcomes(&report), [(true, Outcome::Failed)]);
    assert!(mock.world().signals.is_empty());
}

#[test]
fn targets_follow_rules_scores_and_protection() {
    let mut policy: Policy = serde_json::from_value(serde_json::json!({
        "protected": ["/usr/bin/editor"],
        "rules": [
            {"name": "builds", "executables": ["/usr/bin/cc"], "disposable": true, "actions": ["pause"]},
            {"name": "ide", "executables": ["/usr/bin/ide"], "protected": true, "track_children": true},
        ],
    }))
    .unwrap();
    let mut server = app(30, "/usr/bin/lsp", 900, 990);
    server.parent_pid = Some(20);
    let mut list = vec![
        app(10, "/usr/bin/editor", 5000, 999),
        app(20, "/usr/bin/ide", 100, 100),
        server,
        app(40, "/usr/bin/browser", 4000, 800),
        app(50, "/usr/bin/player", 3000, 800),
    ];
    // Protected paths and children of a protected tracking rule are skipped.
    // Equal OOM scores fall back to the larger resident set.
    assert_eq!(choose(&list, &policy).unwrap().identity.pid, 40);
    list.push(app(60, "/usr/bin/cc", 10, 1));
    assert_eq!(
        choose(&list, &policy).unwrap().identity.pid,
        60,
        "disposable first"
    );
    // Upgrading protected programs while they run keeps them protected.
    list.pop();
    for c in &mut list[..2] {
        c.executable = format!("{} (deleted)", c.executable.display()).into();
    }
    assert_eq!(choose(&list, &policy).unwrap().identity.pid, 40);
    assert!(choose(&list[..3], &policy).is_none());
    policy.rules.clear();
    policy.protected.clear();
    assert_eq!(choose(&list, &policy).unwrap().identity.pid, 10);
    assert!(choose(&[], &policy).is_none());
}

#[test]
fn children_stay_protected_when_their_parent_is_not_a_candidate() {
    let mut plan = plan();
    plan.policy = serde_json::from_value(serde_json::json!({"rules": [{
        "name": "ide", "executables": ["/usr/bin/ide"],
        "protected": true, "track_children": true,
    }]}))
    .unwrap();
    let service = |executable: &str, parent_pid, start_ticks| GuardAncestor {
        executable: executable.into(),
        parent_pid,
        start_ticks,
    };
    let targets_with = |others: Vec<(u32, GuardAncestor)>| {
        let mock = shortage(300 * MIB, Answer::Closes(Duration::ZERO), 4 * GIB);
        mock.world().candidates[1].parent_pid = Some(150);
        mock.world().others = others.into_iter().collect();
        Engine::new(mock.clone()).evaluate(&plan, Level::Emergency, YES);
        targets(&mock)
    };
    // The IDE runs as a service, and a shell of it started the large process.
    let shell = (150, service("/usr/bin/sh", 140, 2));
    let ide = |exe| (140, service(exe, 1, 1));
    assert_eq!(
        targets_with(vec![shell.clone(), ide("/usr/bin/ide")]),
        [100]
    );
    let upgraded = ide("/usr/bin/ide (deleted)");
    assert_eq!(targets_with(vec![shell.clone(), upgraded]), [100]);
    // Unknown ancestors, or a PID that was used again, protect as well.
    assert_eq!(targets_with(vec![shell.clone()]), [100]);
    let reused = (150, service("/usr/bin/sh", 1, 9999));
    assert_eq!(targets_with(vec![reused]), [100]);
    // Another parent does not.
    assert_eq!(targets_with(vec![shell, ide("/usr/bin/other")]), [200]);
}

#[test]
fn close_then_kill_timing() {
    let wait = Duration::from_secs(Guard::default().term_wait_seconds);
    // Closes within the wait: one SIGTERM and no kill.
    let mock = shortage(600 * MIB, Answer::Closes(Duration::from_millis(1500)), GIB);
    let report = Engine::new(mock.clone()).evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(
        outcomes(&report),
        [(false, Outcome::Attempt), (false, Outcome::Succeeded)]
    );
    assert_eq!(mock.world().signals, [(Duration::ZERO, 200, false)]);
    let last = report.records.last().unwrap();
    assert_eq!(
        (last.before_bytes, last.available_bytes),
        (Some(600 * MIB), Some(600 * MIB + GIB))
    );
    assert!(report.notice.unwrap().contains("closed big (PID 200)"));

    // Ignores SIGTERM: killed once the wait ends.
    let mock = shortage(600 * MIB, Answer::Ignores, GIB);
    let report = Engine::new(mock.clone()).evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(
        outcomes(&report),
        [
            (false, Outcome::Attempt),
            (true, Outcome::Attempt),
            (true, Outcome::Succeeded)
        ]
    );
    let signals = mock.world().signals.clone();
    assert_eq!(signals.len(), 2);
    assert!(
        signals[1].0 >= wait && signals[1].0 <= wait + POLL,
        "{signals:?}"
    );

    // Memory falls below the kill threshold during the wait: killed at once.
    let mock = shortage(600 * MIB, Answer::Ignores, GIB);
    mock.world().script = [600 * MIB, 600 * MIB, 600 * MIB, 200 * MIB].into();
    Engine::new(mock.clone()).evaluate(&plan(), Level::Emergency, YES);
    let signals = mock.world().signals.clone();
    assert_eq!(
        signals.iter().map(|s| s.2).collect::<Vec<_>>(),
        [false, true]
    );
    assert!(signals[1].0 < Duration::from_secs(1), "{signals:?}");

    // Already below the kill threshold: no SIGTERM first.
    let mock = shortage(200 * MIB, Answer::Ignores, GIB);
    let report = Engine::new(mock.clone()).evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(
        outcomes(&report),
        [(true, Outcome::Attempt), (true, Outcome::Succeeded)]
    );

    // Headroom returns while the application closes: no kill.
    let mock = shortage(600 * MIB, Answer::Ignores, GIB);
    mock.world().script = [600 * MIB, 600 * MIB, GIB].into();
    let report = Engine::new(mock.clone()).evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(
        outcomes(&report),
        [(false, Outcome::Attempt), (false, Outcome::Rechecked)]
    );
    assert_eq!(mock.world().signals.len(), 1);

    // A pause during the wait prevents the kill.
    let mock = shortage(600 * MIB, Answer::Ignores, GIB);
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let armed = || calls.fetch_add(1, Ordering::Relaxed) < 2;
    Engine::new(mock.clone()).evaluate(&plan(), Level::Emergency, &armed);
    assert_eq!(mock.world().signals.len(), 1);
}

#[test]
fn the_allowance_and_too_little_freed_memory_stop_further_actions() {
    let mut p = plan();
    p.guard.max_actions = 2;
    let mock = shortage(300 * MIB, Answer::Closes(Duration::ZERO), GIB);
    mock.world()
        .answers
        .insert(100, Answer::Closes(Duration::ZERO));
    mock.world().frees.insert(100, GIB);
    let mut engine = Engine::new(mock.clone());
    for _ in 0..2 {
        assert_eq!(engine.evaluate(&p, Level::Emergency, YES).stopped, None);
        // Something else allocates the memory again.
        mock.world().available = 300 * MIB;
        mock.world()
            .candidates
            .push(app(300, "/usr/bin/again", 100, 100));
    }
    let held = engine.evaluate(&p, Level::Emergency, YES);
    assert!(
        held.stopped
            .as_ref()
            .unwrap()
            .contains("limit of 2 actions in 600 seconds")
    );
    assert!(held.notice.is_some());
    let again = engine.evaluate(&p, Level::Emergency, YES);
    assert!(
        again.stopped.is_some() && again.notice.is_none(),
        "notified once"
    );
    assert_eq!(mock.world().signals.len(), 2);
    // The window passes.
    mock.world().clock += Duration::from_secs(600);
    engine.evaluate(&p, Level::Emergency, YES);
    assert_eq!(mock.world().signals.len(), 3);

    // Ending the target frees too little, as with tmpfs: stop and report.
    let mock = shortage(300 * MIB, Answer::Closes(Duration::ZERO), 10 * MIB);
    let mut engine = Engine::new(mock.clone());
    let report = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(report.stopped.as_deref(), Some(NO_GAIN));
    assert!(report.notice.unwrap().contains("tmpfs"));
    for _ in 0..3 {
        assert_eq!(
            engine
                .evaluate(&plan(), Level::Emergency, YES)
                .stopped
                .as_deref(),
            Some(NO_GAIN)
        );
    }
    assert_eq!(mock.world().signals.len(), 1);
    // Recovery clears the stop. The next shortage acts again.
    mock.world().available = 2 * GIB;
    assert_eq!(
        engine.evaluate(&plan(), Level::Emergency, YES),
        Report::default()
    );
    mock.world().available = 300 * MIB;
    engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(mock.world().signals.len(), 2);
}

/// The processes signalled so far, without repeats.
fn targets(mock: &Mock) -> Vec<u32> {
    let mut pids: Vec<u32> = mock.world().signals.iter().map(|s| s.1).collect();
    pids.dedup();
    pids
}

#[test]
fn a_helpful_action_that_leaves_memory_low_allows_another() {
    // 300 MiB rises to 600, still below the 655 MiB close threshold.
    let mock = shortage(300 * MIB, Answer::Ignores, 300 * MIB);
    mock.world().frees.insert(100, GIB);
    let mut engine = Engine::new(mock.clone());
    let first = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(first.stopped, None);
    let notice = first.notice.unwrap();
    assert!(notice.contains("300 MiB before, 600 MiB now"), "{notice}");
    assert!(
        notice.ends_with("Memory is still low, so the guard may end another application."),
        "{notice}"
    );
    assert_eq!(targets(&mock), [200]);

    let second = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(targets(&mock), [200, 100]);
    assert_eq!(second.stopped, None);
    // Memory recovered, so nothing more is announced.
    let notice = second.notice.unwrap();
    assert!(notice.ends_with("1624 MiB now."), "{notice}");
}

#[test]
fn a_pause_after_a_helpful_action_prevents_the_next() {
    let mock = shortage(300 * MIB, Answer::Ignores, 300 * MIB);
    let mut engine = Engine::new(mock.clone());
    engine.evaluate(&plan(), Level::Emergency, YES);
    // The pause arrives after the target was chosen, before the signal.
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let armed = || calls.fetch_add(1, Ordering::Relaxed) < 1;
    assert_eq!(
        engine.evaluate(&plan(), Level::Emergency, &armed),
        Report::default()
    );
    let paused = Plan {
        paused: true,
        ..plan()
    };
    assert_eq!(
        engine.evaluate(&paused, Level::Emergency, YES),
        Report::default()
    );
    assert_eq!(targets(&mock), [200]);
    engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(targets(&mock), [200, 100], "only the pause held it back");
}

#[test]
fn the_allowance_stops_a_chain_of_helpful_actions() {
    let mut p = plan();
    p.guard.max_actions = 2;
    let mock = shortage(100 * MIB, Answer::Ignores, 100 * MIB);
    {
        let mut w = mock.world();
        w.candidates.push(app(300, "/usr/bin/third", 100, 100));
        w.frees.insert(100, 100 * MIB);
        w.frees.insert(300, GIB);
    }
    let mut engine = Engine::new(mock.clone());
    let first = engine.evaluate(&p, Level::Emergency, YES);
    assert!(first.notice.unwrap().contains("may end another"));
    let second = engine.evaluate(&p, Level::Emergency, YES);
    assert_eq!(second.stopped, None);
    // The allowance is used up: do not announce another action.
    let notice = second.notice.unwrap();
    assert!(notice.ends_with("Memory is still low."), "{notice}");
    for _ in 0..3 {
        let held = engine.evaluate(&p, Level::Emergency, YES);
        assert!(held.stopped.unwrap().contains("limit of 2 actions"));
    }
    assert_eq!(targets(&mock), [200, 100]);
}

#[test]
fn a_target_that_does_not_end_halts_the_guard() {
    let mock = shortage(300 * MIB, Answer::Survives, GIB);
    let mut engine = Engine::new(mock.clone());
    let report = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(
        outcomes(&report),
        [(true, Outcome::Attempt), (true, Outcome::Failed)]
    );
    assert_eq!(report.stopped.as_deref(), Some(STILL_RUNNING));
    let notice = report.notice.unwrap();
    assert!(notice.contains("could not kill big (PID 200)"), "{notice}");
    assert!(notice.ends_with(STILL_RUNNING), "{notice}");
    // It halts even if memory rose meanwhile for another reason.
    mock.world().available = 500 * MIB;
    let held = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(held.stopped.as_deref(), Some(STILL_RUNNING));
    assert_eq!(targets(&mock), [200]);
}

#[test]
fn only_a_net_rise_counts_as_help() {
    let halted = |frees: u64| {
        let mock = shortage(300 * MIB, Answer::Ignores, frees);
        Engine::new(mock)
            .evaluate(&plan(), Level::Emergency, YES)
            .stopped
    };
    assert_eq!(halted(HELPED_BYTES - 1).as_deref(), Some(NO_GAIN));
    assert_eq!(halted(HELPED_BYTES), None);

    // The target frees 300 MiB, but others take 280 MiB in the meantime.
    let mock = shortage(300 * MIB, Answer::Ignores, 300 * MIB);
    let world = mock.clone();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let armed = || {
        // Asked for the second time after the last reading before the signal.
        if calls.fetch_add(1, Ordering::Relaxed) == 1 {
            world.world().available = 20 * MIB;
        }
        true
    };
    let mut engine = Engine::new(mock.clone());
    let report = engine.evaluate(&plan(), Level::Emergency, &armed);
    assert_eq!(report.stopped.as_deref(), Some(NO_GAIN));
    engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(targets(&mock), [200]);
}

#[test]
fn freed_memory_that_is_not_counted_yet_still_counts_as_help() {
    // As seen in a guest: 220 MiB returned, but only 38 became available.
    let mock = shortage(300 * MIB, Answer::Ignores, 38 * MIB);
    {
        let mut w = mock.world();
        w.uncounted = 30 * MIB;
        w.listed.insert(200, 182 * MIB);
        w.frees.insert(100, GIB);
    }
    let mut engine = Engine::new(mock.clone());
    // 338 + 212 MiB is still below the 655 MiB threshold.
    let report = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(report.stopped, None);
    assert!(report.notice.unwrap().contains("may end another"));
    engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(targets(&mock), [200, 100]);
    // Free lists that were already full before the action are no gain.
    let mock = shortage(300 * MIB, Answer::Ignores, 38 * MIB);
    mock.world().uncounted = 200 * MIB;
    let report = Engine::new(mock).evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(report.stopped.as_deref(), Some(NO_GAIN));
}

#[test]
fn nothing_more_ends_while_enough_memory_is_free_but_not_counted() {
    let mock = shortage(300 * MIB, Answer::Ignores, 38 * MIB);
    mock.world().listed.insert(200, 500 * MIB);
    let mut engine = Engine::new(mock.clone());
    let report = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(report.stopped, None);
    assert!(!report.notice.unwrap().contains("still low"));
    for _ in 0..3 {
        assert_eq!(
            engine.evaluate(&plan(), Level::Emergency, YES),
            Report::default()
        );
    }
    assert_eq!(targets(&mock), [200]);
    // Applications use it up: the shortage is real again.
    mock.world().uncounted = 0;
    engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(targets(&mock), [200, 100]);
}

#[test]
fn a_later_close_request_is_not_cut_short_by_uncounted_memory() {
    // 100 MiB is below the 327 MiB kill threshold. After the first action
    // only 138 MiB is available, but 438 is usable.
    let mock = shortage(100 * MIB, Answer::Ignores, 38 * MIB);
    {
        let mut w = mock.world();
        w.listed.insert(200, 300 * MIB);
        w.frees.insert(100, GIB);
        w.answers
            .insert(100, Answer::Closes(Duration::from_millis(500)));
    }
    let mut engine = Engine::new(mock.clone());
    engine.evaluate(&plan(), Level::Emergency, YES);
    let second = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(
        outcomes(&second),
        [(false, Outcome::Attempt), (false, Outcome::Succeeded)]
    );
}

#[test]
fn a_kill_that_arrives_while_the_application_exits_is_not_a_failure() {
    let mock = shortage(
        400 * MIB,
        Answer::Closes(Duration::from_millis(300)),
        100 * MIB,
    );
    // Memory falls below the kill threshold after the close request.
    mock.world().script = [400, 400, 300].map(|n| n * MIB).into();
    let world = mock.clone();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let armed = || {
        // The third question precedes the kill, which is then refused.
        if calls.fetch_add(1, Ordering::Relaxed) == 2 {
            world.world().stale = true;
        }
        true
    };
    let report = Engine::new(mock.clone()).evaluate(&plan(), Level::Emergency, &armed);
    assert!(calls.load(Ordering::Relaxed) > 2, "no kill was tried");
    assert_eq!(
        outcomes(&report),
        [(false, Outcome::Attempt), (false, Outcome::Succeeded)]
    );
    assert_eq!(report.stopped, None);
}

#[test]
fn free_lists_never_delay_the_first_action() {
    let mock = shortage(300 * MIB, Answer::Ignores, GIB);
    mock.world().uncounted = GIB;
    Engine::new(mock.clone()).evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(targets(&mock), [200]);
}

#[test]
fn a_low_sample_wakes_the_guard_without_any_client() {
    // No GUI, no notification service and no request: only the sampler.
    let shared = Shared::default();
    let mock = shortage(GIB, Answer::Closes(Duration::ZERO), GIB);
    let (term, _) = Guard::default().thresholds(TOTAL);
    // Before the thread starts. It would otherwise find no plan and sleep.
    *shared.guard_plan.lock().unwrap() = Some(plan());
    shared.guard_trigger.store(term, Ordering::Release);
    let worker = spawn_with(shared.clone(), GuardNotices::default(), mock.clone()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while shared.guard.lock().unwrap().locked_bytes.is_none() {
        assert!(Instant::now() < deadline, "the guard was not armed");
        std::thread::sleep(Duration::from_millis(1));
    }
    // Let the first evaluation finish above the threshold, then publish a low sample.
    std::thread::sleep(Duration::from_millis(50));
    assert!(mock.world().signals.is_empty());
    // Arming locked the guard's memory and listed candidates once, ahead of need.
    assert!(mock.world().locked);
    assert_eq!(mock.world().listings, [256]);
    assert_eq!(shared.guard.lock().unwrap().locked_bytes, Some(4 * MIB));
    mock.world().available = 300 * MIB;
    let sample = nerocore_engine::metrics::Sample {
        collected_at: nerocore_platform::native::now(),
        data: nerocore_engine::snapshot::SystemMetrics {
            physical_total_bytes: nerocore_engine::metrics::Metric::Value(TOTAL),
            available_bytes: nerocore_engine::metrics::Metric::Value(300 * MIB),
            ..Default::default()
        },
    };
    let published = Instant::now();
    shared.publish(
        nerocore_platform::native::now(),
        Ok(sample),
        false,
        Default::default(),
        None,
        Duration::from_secs(4),
    );
    let deadline = published + Duration::from_millis(500);
    while mock.world().signalled.is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_micros(100));
    }
    let latency = mock.world().signalled.map(|t| t.duration_since(published));
    // The guard thread otherwise wakes only once a second.
    assert!(
        latency.is_some_and(|l| l < Duration::from_millis(500)),
        "{latency:?}"
    );
    eprintln!("decision latency from sample to signal: {latency:?}");
    while shared.guard_records.lock().unwrap().len() < 2 {
        std::thread::sleep(Duration::from_millis(1));
    }
    let status = shared.guard.lock().unwrap().clone();
    assert!(matches!(
        status.last.unwrap().event,
        Event::Guard {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    // The shortage listing reused the storage prepared when the guard was armed.
    assert!(mock.world().listings.iter().all(|c| *c == 256));
    shared.stop.store(true, Ordering::Release);
    worker.thread().unpark();
    worker.join().unwrap();
    assert!(!mock.world().locked);
}

#[test]
fn a_refused_lock_is_reported_and_the_guard_still_acts() {
    let shared = Shared::default();
    let mock = shortage(GIB, Answer::Closes(Duration::ZERO), GIB);
    mock.world().lock_refused = Some("The memory lock limit is 64 KiB".into());
    let worker = spawn_with(shared.clone(), GuardNotices::default(), mock.clone()).unwrap();
    *shared.guard_plan.lock().unwrap() = Some(plan());
    let wait = |done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    wait(&|| shared.guard.lock().unwrap().lock_warning.is_some());
    assert_eq!(shared.guard.lock().unwrap().locked_bytes, None);
    mock.world().available = 300 * MIB;
    worker.thread().unpark();
    wait(&|| !mock.world().signals.is_empty());
    // Turning the guard off releases its memory and clears the report.
    mock.world().lock_refused = None;
    *shared.guard_plan.lock().unwrap() = None;
    worker.thread().unpark();
    wait(&|| shared.guard.lock().unwrap().lock_warning.is_none());
    *shared.guard_plan.lock().unwrap() = Some(plan());
    worker.thread().unpark();
    wait(&|| shared.guard.lock().unwrap().locked_bytes == Some(4 * MIB));
    *shared.guard_plan.lock().unwrap() = Some(Plan {
        paused: true,
        ..plan()
    });
    worker.thread().unpark();
    wait(&|| shared.guard.lock().unwrap().locked_bytes.is_none());
    assert!(!mock.world().locked);
    shared.stop.store(true, Ordering::Release);
    worker.thread().unpark();
    worker.join().unwrap();
}

#[test]
fn settings_that_change_during_the_wait_prevent_the_kill() {
    let mut dry = plan();
    dry.guard.dry_run = true;
    let mut protected = plan();
    protected.policy.protected = vec!["/usr/bin/big".into(), "/usr/bin/small".into()];
    let mut off = plan();
    off.guard.enabled = false;
    for (name, next) in [("dry run", dry), ("protected", protected), ("off", off)] {
        let shared = Shared::default();
        // Between the thresholds, and the target ignores the request to close.
        let mock = shortage(500 * MIB, Answer::Ignores, GIB);
        *shared.guard_plan.lock().unwrap() = Some(plan());
        let published = shared.guard_plan.clone();
        mock.world().after_signal = Some(Box::new(move || {
            *published.lock().unwrap() = Some(next);
        }));
        let worker = spawn_with(shared.clone(), GuardNotices::default(), mock.clone()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while shared.guard_records.lock().unwrap().len() < 2 {
            assert!(Instant::now() < deadline, "{name}");
            std::thread::sleep(Duration::from_millis(1));
        }
        // The next check uses the new settings.
        worker.thread().unpark();
        std::thread::sleep(Duration::from_millis(100));
        let signals: Vec<(u32, bool)> = mock.world().signals.iter().map(|s| (s.1, s.2)).collect();
        assert_eq!(signals, [(200, false)], "{name}");
        shared.stop.store(true, Ordering::Release);
        worker.thread().unpark();
        worker.join().unwrap();
    }
}

#[test]
fn changed_settings_do_not_hold_the_guard_back() {
    let mock = shortage(500 * MIB, Answer::Ignores, 4 * GIB);
    let mut engine = Engine::new(mock.clone());
    let changed = std::cell::Cell::new(false);
    let same = || mock.world().signals.is_empty() || changed.get();
    let report = engine.evaluate(&plan(), Level::Emergency, &same);
    assert_eq!(
        outcomes(&report),
        [(false, Outcome::Attempt), (false, Outcome::Rechecked)]
    );
    assert_eq!(report.stopped, None);
    changed.set(true);
    let report = engine.evaluate(&plan(), Level::Emergency, &same);
    assert!(outcomes(&report).contains(&(true, Outcome::Succeeded)));
}

#[test]
fn sampling_speeds_up_near_the_threshold() {
    use nerocore_engine::{metrics::Metric, snapshot::SystemMetrics};
    let g = Guard {
        enabled: true,
        ..Guard::default()
    };
    let (term, _) = g.thresholds(TOTAL);
    let at = |available: u64, swap_total: u64, swap_used: u64| {
        crate::guard::interval(
            &g,
            &SystemMetrics {
                physical_total_bytes: Metric::Value(TOTAL),
                available_bytes: Metric::Value(available),
                swap_total_bytes: Metric::Value(swap_total),
                swap_used_bytes: Metric::Value(swap_used),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let ms = Duration::from_millis;
    // Without swap: 4 GiB of headroom lasts a second at 4 GiB a second.
    assert_eq!(at(term + 4 * GIB, 0, 0), ms(1000));
    assert_eq!(at(term + GIB, 0, 0), ms(250));
    assert_eq!(at(term + 400 * MIB, 0, 0), ms(100));
    assert_eq!(at(term, 0, 0), ms(100));
    assert_eq!(at(term / 2, 0, 0), ms(100));
    // Free swap above the guard's 10% condition is headroom too.
    assert_eq!(at(term, 10 * GIB, 5 * GIB), ms(1000));
    assert_eq!(at(term, 10 * GIB, 9 * GIB), ms(100));
    // With swap ignored, only memory counts.
    let ignored = Guard {
        swap_percent: 100,
        ..g.clone()
    };
    let m = SystemMetrics {
        physical_total_bytes: Metric::Value(TOTAL),
        available_bytes: Metric::Value(term),
        swap_total_bytes: Metric::Value(10 * GIB),
        swap_used_bytes: Metric::Value(0),
        ..Default::default()
    };
    assert_eq!(crate::guard::interval(&ignored, &m), Some(ms(100)));
    // Unknown swap counts as none; unknown memory gives no interval.
    let unknown = SystemMetrics {
        swap_used_bytes: Metric::Missing(nerocore_engine::metrics::Unavailable::NotCollected),
        ..m
    };
    assert_eq!(crate::guard::interval(&g, &unknown), Some(ms(100)));
    let blind = SystemMetrics {
        available_bytes: Metric::Missing(nerocore_engine::metrics::Unavailable::NotCollected),
        ..m
    };
    assert_eq!(crate::guard::interval(&g, &blind), None);
    // Far from the threshold, the pressure level's own interval applies.
    assert!(at(TOTAL - GIB, 4 * GIB, 0) > ms(2000));
}

/// 300 MiB are available. Ending `big` gives back 1 GiB, more than the 655 MiB
/// that end the shortage, and another application is left to end.
fn fed(beyond: &[(u32, &'static [u8], u64)]) -> (Mock, Engine<Mock>) {
    let mock = shortage(300 * MIB, Answer::Ignores, GIB);
    {
        let mut w = mock.world();
        w.beyond = beyond.to_vec();
        w.frees.insert(100, GIB);
    }
    let mut engine = Engine::new(mock.clone());
    let first = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(first.stopped, None);
    assert_eq!(targets(&mock), [200]);
    (mock, engine)
}

/// The memory is used up again, and `beyond` is out of the guard's reach now.
fn low_again(
    mock: &Mock,
    engine: &mut Engine<Mock>,
    beyond: &[(u32, &'static [u8], u64)],
) -> Report {
    {
        let mut w = mock.world();
        w.beyond = beyond.to_vec();
        w.available = 300 * MIB;
        w.clock += Duration::from_secs(1);
    }
    engine.evaluate(&plan(), Level::Emergency, YES)
}

#[test]
fn no_more_applications_end_for_a_program_out_of_reach() {
    let (mock, mut engine) = fed(&[(50, b"filler", 5000)]);
    // As in a KDE guest: memory looks fine for a moment, which clears the rest.
    let calm = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!(calm, Report::default());
    let held = low_again(&mock, &mut engine, &[(50, b"filler", 6000)]);
    let why = held.stopped.unwrap();
    assert!(
        why.starts_with("filler took most") && why.contains("NeroCore may not end it"),
        "{why}"
    );
    assert_eq!(held.notice.as_ref(), Some(&why));
    assert!(held.records.is_empty());
    // It holds, and says so once, also when memory goes up and down.
    let still = engine.evaluate(&plan(), Level::Emergency, YES);
    assert_eq!((still.stopped, still.notice), (Some(why.clone()), None));
    for _ in 0..5 {
        mock.world().available = GIB;
        let fine = engine.evaluate(&plan(), Level::Emergency, YES);
        assert_eq!(fine, Report::default());
        let again = low_again(&mock, &mut engine, &[(50, b"filler", 6100)]);
        assert_eq!((again.stopped, again.notice), (Some(why.clone()), None));
    }
    assert_eq!(targets(&mock), [200]);
}

#[test]
fn growth_of_several_processes_of_one_program_counts_together() {
    let (mock, mut engine) = fed(&[(50, b"filler", 10)]);
    // One was there before, two are new. None alone took half of it.
    let now: [(u32, &[u8], u64); 3] = [
        (50, b"filler", 310),
        (51, b"filler", 300),
        (52, b"filler", 300),
    ];
    assert!(low_again(&mock, &mut engine, &now).stopped.is_some());
    assert_eq!(targets(&mock), [200]);
    // Three different programs are not one that can be named.
    let (mock, mut engine) = fed(&[]);
    let now: [(u32, &[u8], u64); 3] = [(50, b"a", 300), (51, b"b", 300), (52, b"c", 300)];
    assert_eq!(low_again(&mock, &mut engine, &now).stopped, None);
    assert_eq!(targets(&mock), [200, 100]);
}

#[test]
fn a_large_program_out_of_reach_that_does_not_grow_changes_nothing() {
    let machine: [(u32, &[u8], u64); 1] = [(50, b"qemu", 9000)];
    let (mock, mut engine) = fed(&machine);
    assert_eq!(low_again(&mock, &mut engine, &machine).stopped, None);
    assert_eq!(targets(&mock), [200, 100]);
    // Nor does one that grew by less than half of what came back.
    let (mock, mut engine) = fed(&machine);
    let now = [(50, machine[0].1, 9400)];
    assert_eq!(low_again(&mock, &mut engine, &now).stopped, None);
    assert_eq!(targets(&mock), [200, 100]);
}

#[test]
fn a_second_leaking_application_in_reach_still_ends() {
    let (mock, mut engine) = fed(&[(50, b"service", 1000)]);
    // It took most of the memory, and a service some of it.
    mock.world().candidates[0].resident_bytes += 700 * MIB;
    let held = low_again(&mock, &mut engine, &[(50, b"service", 1300)]);
    assert_eq!(held.stopped, None);
    assert_eq!(targets(&mock), [200, 100]);
}

/// An application can free far more than the guard sees while it waits. A
/// small program that grows a little must then not hold the guard back.
#[test]
fn a_little_growth_is_not_compared_with_a_rise_that_was_seen_too_early() {
    let (mock, mut engine) = fed(&[(50, b"updater", 100)]);
    mock.world().available = 5 * GIB;
    engine.evaluate(&plan(), Level::Emergency, YES);
    let held = low_again(&mock, &mut engine, &[(50, b"updater", 700)]);
    assert_eq!(held.stopped, None);
    assert_eq!(targets(&mock), [200, 100]);
}

/// The wait ends as soon as enough is available, here after 400 MiB. The rest
/// of what the application held can go to others before it is ever seen.
#[test]
fn growth_in_reach_counts_although_the_rise_that_was_seen_is_small() {
    let mock = shortage(300 * MIB, Answer::Ignores, 400 * MIB);
    mock.world().frees.insert(100, GIB);
    mock.world().beyond = vec![(50, b"service", 1000)];
    let mut engine = Engine::new(mock.clone());
    engine.evaluate(&plan(), Level::Emergency, YES);
    mock.world().candidates[0].resident_bytes += 2 * GIB;
    let held = low_again(&mock, &mut engine, &[(50, b"service", 1300)]);
    assert_eq!(held.stopped, None);
    assert_eq!(targets(&mock), [200, 100]);
}

#[test]
fn unknown_figures_never_hold_the_guard_back() {
    // Two looks follow an action, the second only if the first was cut short.
    for (missing, ended) in [(2, &[200, 100][..]), (1, &[200])] {
        let mock = shortage(300 * MIB, Answer::Ignores, GIB);
        mock.world().frees.insert(100, GIB);
        mock.world().unreadable = missing;
        let mut engine = Engine::new(mock.clone());
        engine.evaluate(&plan(), Level::Emergency, YES);
        assert_eq!(mock.world().looked.len(), 2);
        // Without a figure from before, it may have been there all along.
        low_again(&mock, &mut engine, &[(50, b"filler", 6000)]);
        assert_eq!(targets(&mock), ended);
    }
}

#[test]
fn the_name_of_the_other_program_is_untrusted() {
    for (name, text) in [
        (&b"<b>a\x1b[2J&\n"[..], "ba[2J took most"),
        (b"", "Another program took most"),
        (b"\x01\x02", "Another program took most"),
        // Cut by the kernel inside a character.
        (b"caf\xc3", "caf took most"),
    ] {
        let (mock, mut engine) = fed(&[]);
        let why = low_again(&mock, &mut engine, &[(50, name, 2000)])
            .stopped
            .unwrap();
        assert!(why.starts_with(text), "{why:?}");
    }
}

/// Another program can be large and growing before the first action, and long
/// after the last one. Neither may cost the user that action.
#[test]
fn the_first_action_of_a_shortage_is_never_held_back() {
    let (mock, mut engine) = fed(&[(50, b"qemu", 100)]);
    // The first look at the other processes comes after the signal.
    let (looked, signalled) = {
        let w = mock.world();
        (w.looked.clone(), w.signals[0].0)
    };
    assert_eq!(looked.len(), 1);
    assert!(signalled <= looked[0]);
    engine.evaluate(&plan(), Level::Normal, YES);
    mock.world().clock += CALM;
    let next = low_again(&mock, &mut engine, &[(50, b"qemu", 9000)]);
    assert_eq!(next.stopped, None);
    assert_eq!(targets(&mock), [200, 100]);
}

#[test]
fn a_pause_forgets_the_program_that_took_the_memory() {
    let (mock, mut engine) = fed(&[(50, b"filler", 100)]);
    let now: [(u32, &[u8], u64); 1] = [(50, b"filler", 2000)];
    assert!(low_again(&mock, &mut engine, &now).stopped.is_some());
    let paused = Plan {
        paused: true,
        ..plan()
    };
    assert_eq!(
        engine.evaluate(&paused, Level::Emergency, YES),
        Report::default()
    );
    // The user turned it on again: a new start, as after every pause.
    assert_eq!(
        engine.evaluate(&plan(), Level::Emergency, YES).stopped,
        None
    );
    assert_eq!(targets(&mock), [200, 100]);

    // A change of settings alone does not make the program go away.
    let (mock, mut engine) = fed(&[(50, b"filler", 100)]);
    low_again(&mock, &mut engine, &now);
    let mut wider = plan();
    wider.guard.max_actions = 9;
    assert!(
        engine
            .evaluate(&wider, Level::Emergency, YES)
            .stopped
            .is_some()
    );
    assert_eq!(targets(&mock), [200]);
}
