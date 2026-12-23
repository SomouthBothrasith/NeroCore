//! Decides and acts. See the parent module.
use super::Plan;
use crate::history::timestamp;
use nerocore_engine::{
    pressure::Level,
    rules::{Policy, installed_path},
    snapshot::full_name,
};
use nerocore_ipc::{Event, Outcome, Record};
use nerocore_platform::control::{GuardCandidate, GuardMemory, GuardSystem, GuardUsage};
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    path::Path,
    time::Duration,
};

/// How often memory and the target are checked while waiting.
const POLL: Duration = Duration::from_millis(100);
/// The longest wait for a killed process to exit.
const EXIT_WAIT: Duration = Duration::from_secs(2);
/// The longest wait for the kernel to return an ended process's memory.
const RELEASE_WAIT: Duration = Duration::from_secs(1);
/// The least rise in usable memory, from just before the signal to the last
/// reading after the application ended, that counts as help. This is a
/// net change: memory that other applications took meanwhile counts against
/// it, so the guard stops rather than end more applications without a
/// visible gain.
const HELPED_BYTES: u64 = 64 << 20;

/// The longest time to look at every process after a close request, so that
/// the wait for the application goes on, and at any other time.
const LOOK_QUICK: Duration = POLL;
const LOOK: Duration = Duration::from_secs(1);
/// Memory that stays above the threshold this long ends a shortage. A program
/// that takes what the guard freed needs a moment, in which memory looks fine.
const CALM: Duration = Duration::from_secs(60);

/// Why the guard halts when the application ended but memory did not rise enough.
pub const NO_GAIN: &str = "Available memory did not rise enough after the freeze guard ended an application. The guard will not end another until available memory recovers. Memory may be held by temporary files in RAM (tmpfs) or shared memory, or other applications may be using it up.";
/// Why the guard halts when the application did not end.
pub const STILL_RUNNING: &str = "The application the freeze guard tried to end is still running. The guard will not end another until available memory recovers.";

/// What one evaluation did, for the audit, status and the desktop.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub records: Vec<Record>,
    /// Shown to the user as a desktop notification.
    pub notice: Option<String>,
    /// Why the guard is holding back during this shortage, if it is.
    pub stopped: Option<String>,
}

/// The memory of all processes with the same name and user.
#[derive(Clone, Copy, Default)]
struct Program {
    uid: u32,
    name: [u8; 16],
    /// Together, and of those alone that the guard may not end.
    all: u64,
    beyond: u64,
}

/// Add up `rows` by program, sorted. `endable` are the sorted PIDs of the
/// processes that the guard may end. Processes can report the same shared
/// memory, so only the largest figure counts.
fn programs(rows: &mut [GuardUsage], endable: &[u32], out: &mut Vec<Program>) {
    out.clear();
    rows.sort_unstable_by_key(|r| (r.uid, r.name));
    for group in rows.chunk_by(|a, b| (a.uid, a.name) == (b.uid, b.name)) {
        let sum = |beyond: bool| {
            let rows = || {
                group
                    .iter()
                    .filter(|r| !beyond || endable.binary_search(&r.pid).is_err())
            };
            let private = rows().fold(0u64, |n, r| n.saturating_add(r.private_bytes));
            private.saturating_add(rows().map(|r| r.shared_bytes).max().unwrap_or(0))
        };
        out.push(Program {
            uid: group[0].uid,
            name: group[0].name,
            all: sum(false),
            beyond: sum(true),
        });
    }
}

/// What the guard remembers of its last action, also when memory recovers
/// for a moment.
struct After {
    /// Available memory just before the signal, and the most it rose since.
    before: u64,
    rise: u64,
    /// Every program's memory just after the signal was read.
    known: bool,
    /// Since when memory is no longer low.
    calm: Option<Duration>,
    /// The user was told that another program takes the memory.
    told: bool,
}

/// Below the threshold, and swap is nearly full or ignored.
fn low(m: &GuardMemory, threshold: u64, swap_percent: u8) -> bool {
    m.available < threshold
        && (swap_percent >= 100
            || m.swap_total == 0
            || u128::from(m.swap_free) * 100 <= u128::from(m.swap_total) * u128::from(swap_percent))
}

/// The preferred target: workloads that rules mark disposable, then the
/// highest kernel OOM score, then the largest resident set. Protected
/// executables are skipped, and so are descendants of a protected rule that
/// tracks children.
pub fn choose<'a>(candidates: &'a [GuardCandidate], policy: &Policy) -> Option<&'a GuardCandidate> {
    let allowed = allowed(candidates, policy);
    let disposable = |exe: &Path| {
        policy
            .rules
            .iter()
            .any(|r| r.disposable && r.executables.iter().any(|p| p == exe))
    };
    candidates
        .iter()
        .filter(|c| allowed(c))
        .max_by_key(|c| (disposable(&c.executable), c.oom_score, c.resident_bytes))
}

/// Whether rules allow the guard to end a candidate: its executable is not
/// protected, and it does not descend from a protected rule that tracks
/// children.
fn allowed<'a>(
    candidates: &'a [GuardCandidate],
    policy: &'a Policy,
) -> impl Fn(&GuardCandidate) -> bool + 'a {
    let by_pid: HashMap<u32, &GuardCandidate> =
        candidates.iter().map(|c| (c.identity.pid, c)).collect();
    let tracked = |exe: &Path| {
        let exe = installed_path(exe);
        policy
            .rules
            .iter()
            .any(|r| r.protected && r.track_children && r.executables.iter().any(|p| p == exe))
    };
    move |c| {
        if policy.protected_path(&c.executable) {
            return false;
        }
        let mut parent = c.parent_pid;
        for _ in 0..32 {
            let Some(p) = parent.and_then(|pid| by_pid.get(&pid)) else {
                break;
            };
            if tracked(&p.executable) {
                return false;
            }
            parent = p.parent_pid;
        }
        true
    }
}

/// The target's application scope, when the guard ends it as one unit.
struct Unit {
    scope: String,
    processes: usize,
}

pub struct Engine<S> {
    system: S,
    /// Reused for every listing, so its storage is ready before a shortage.
    list: Vec<GuardCandidate>,
    /// Times of recent actions, for the allowance.
    actions: VecDeque<Duration>,
    /// Why the last action did not help. Hold back until memory recovers.
    halted: Option<Cow<'static, str>>,
    after: Option<After>,
    /// Every program just after the last signal, and now. Reused, as are the
    /// rows they are made from and the PIDs that the guard may end.
    then: Vec<Program>,
    programs: Vec<Program>,
    rows: Vec<GuardUsage>,
    endable: Vec<u32>,
    /// The guard already ended something in this shortage. Part of the memory
    /// that returned may not be counted as available yet, so look for it
    /// before ending anything else.
    acted: bool,
    /// A dry run was recorded, or a reason for holding back was reported,
    /// for the current shortage.
    previewed: bool,
    reported: bool,
}

impl<S: GuardSystem> Engine<S> {
    pub fn new(system: S) -> Self {
        Self {
            system,
            list: Vec::with_capacity(256),
            actions: VecDeque::new(),
            halted: None,
            after: None,
            then: Vec::with_capacity(512),
            programs: Vec::with_capacity(512),
            rows: Vec::with_capacity(1024),
            endable: Vec::with_capacity(256),
            acted: false,
            previewed: false,
            reported: false,
        }
    }

    /// Get ready to act once the guard is armed: keep its code and buffers
    /// in RAM, and list candidates once so their storage already exists.
    /// Returns the bytes locked, or why nothing could be.
    pub fn prepare(&mut self) -> Result<u64, String> {
        self.system.uncounted();
        let locked = self.system.lock();
        let _ = self.system.candidates(&mut self.list);
        self.list.clear();
        locked
    }

    pub fn release(&mut self) {
        self.system.unlock();
    }

    /// End the target's whole application scope instead of one process
    /// when the scope runs only the target's program, rules allow ending
    /// every process in it, nothing else runs there, and the target holds
    /// less than half of the scope's resident memory. A terminal's scope,
    /// with a shell and other programs, is never ended as a whole.
    fn unit(&mut self, target: &GuardCandidate, policy: &Policy) -> Option<Unit> {
        let scope = target.scope.as_deref()?;
        let allowed = allowed(&self.list, policy);
        let members: Vec<&GuardCandidate> = self
            .list
            .iter()
            .filter(|c| c.scope.as_deref() == Some(scope))
            .collect();
        let total: u64 = members.iter().map(|c| c.resident_bytes).sum();
        if target.resident_bytes.saturating_mul(2) >= total
            || members
                .iter()
                .any(|c| c.executable != target.executable || !allowed(c))
        {
            return None;
        }
        let mut listed: Vec<u32> = members.iter().map(|c| c.identity.pid).collect();
        let mut present = self.system.scope_members(scope).ok()?;
        listed.sort_unstable();
        present.sort_unstable();
        (listed == present).then(|| Unit {
            scope: scope.to_owned(),
            processes: listed.len(),
        })
    }

    /// Signal the unit, or the target alone if its scope can no longer be
    /// ended as a whole. Returns the processes signalled.
    fn send(
        &mut self,
        target: &GuardCandidate,
        unit: &mut Option<Unit>,
        kill: bool,
    ) -> Result<usize, String> {
        if let Some(u) = unit {
            match self.system.signal_scope(&u.scope, &target.executable, kill) {
                Ok(n) => {
                    u.processes = n;
                    return Ok(n);
                }
                Err(_) => *unit = None,
            }
        }
        self.system.signal(target, kill).map(|()| 1)
    }

    fn running(&mut self, target: &GuardCandidate, unit: &Option<Unit>) -> bool {
        match unit {
            Some(u) => self.system.scope_running(&u.scope),
            None => self.system.running(target.identity),
        }
    }

    /// Take descendants of a protected rule that tracks children off the list.
    /// Their protected ancestor may not be a candidate itself, for example a
    /// service or a program of a text login. One whose ancestors are unknown
    /// goes, too.
    fn drop_tracked(&mut self, policy: &Policy) {
        let tracked: Vec<&Path> = policy
            .rules
            .iter()
            .filter(|r| r.protected && r.track_children)
            .flat_map(|r| r.executables.iter().map(|p| p.as_path()))
            .collect();
        if tracked.is_empty() {
            return;
        }
        let mut known = HashMap::new();
        let mut shielded = |system: &mut S, c: &GuardCandidate| {
            let (mut parent, mut born) = (c.parent_pid, c.identity.start_ticks);
            for _ in 0..32 {
                let Some(pid) = parent else { return true };
                match known.entry(pid).or_insert_with(|| system.ancestor(pid)) {
                    Ok(None) => return false,
                    // A parent is never younger, unless its PID was reused.
                    Ok(Some(p)) if p.start_ticks <= born => {
                        if tracked.contains(&installed_path(&p.executable)) {
                            return true;
                        }
                        (parent, born) = (Some(p.parent_pid), p.start_ticks);
                    }
                    _ => return true,
                }
            }
            true
        };
        let system = &mut self.system;
        self.list.retain(|c| !shielded(system, c));
    }

    /// The figures with free memory that is not counted as available yet.
    fn usable(&mut self, m: GuardMemory) -> GuardMemory {
        GuardMemory {
            available: m.available.saturating_add(self.system.uncounted()),
            ..m
        }
    }

    fn recovered(&mut self) {
        self.halted = None;
        self.acted = false;
        self.previewed = false;
        self.reported = false;
    }

    /// Remember every program's memory, once the signal is on its way.
    fn remember(&mut self, before: u64, until: Duration) {
        let known = self.system.usage(&mut self.rows, until);
        programs(&mut self.rows, &[], &mut self.then);
        self.after = Some(After {
            before,
            rise: 0,
            known,
            calm: None,
            told: false,
        });
    }

    /// A program that the guard may not end and that took at least half of
    /// what the last action gave back. Ending more applications only feeds
    /// it. Its growth decides, not its size. Unknown figures never count.
    fn taker(&mut self, policy: &Policy) -> Option<[u8; 16]> {
        let after = self.after.as_ref().filter(|a| a.known)?;
        let until = self.system.now() + LOOK;
        // Processes that are missing here only make a program look smaller.
        self.system.usage(&mut self.rows, until);
        self.endable.clear();
        let allowed = allowed(&self.list, policy);
        let endable = self.list.iter().filter(|c| allowed(c));
        self.endable.extend(endable.map(|c| c.identity.pid));
        self.endable.sort_unstable();
        programs(&mut self.rows, &self.endable, &mut self.programs);
        let mut grown = 0u64;
        let mut most: Option<(u64, [u8; 16])> = None;
        for p in &self.programs {
            let old = self
                .then
                .binary_search_by_key(&(p.uid, p.name), |o| (o.uid, o.name))
                .map_or(0, |i| self.then[i].all);
            grown = grown.saturating_add(p.all.saturating_sub(old));
            let beyond = p.beyond.saturating_sub(old);
            if most.is_none_or(|m| beyond > m.0) {
                most = Some((beyond, p.name));
            }
        }
        // The rise alone can be too small: the wait ends as soon as enough is
        // available, and the memory can be taken before it is seen.
        let given = after.rise.max(grown);
        most.filter(|(n, _)| *n >= HELPED_BYTES && n.saturating_mul(2) >= given)
            .map(|(_, name)| name)
    }

    /// Report a reason for holding back, notifying once per shortage.
    fn hold(&mut self, report: &mut Report, reason: String) {
        if !self.reported {
            self.reported = true;
            report.notice = Some(reason.clone());
        }
        report.stopped = Some(reason);
    }

    /// Check memory and act if it is nearly exhausted. `armed` says whether
    /// `plan` is still in effect. It is asked again before every signal, so a
    /// pause and changed settings take effect mid-action.
    pub fn evaluate(&mut self, plan: &Plan, level: Level, armed: &dyn Fn() -> bool) -> Report {
        let mut report = Report::default();
        if !plan.armed() || !armed() {
            self.recovered();
            self.after = None;
            return report;
        }
        let g = &plan.guard;
        let Ok(mem) = self.system.memory() else {
            return report;
        };
        let (term, kill) = g.thresholds(mem.total);
        let now = self.system.now();
        let short = low(&mem, term, g.swap_percent);
        if let Some(after) = &mut self.after {
            after.rise = after.rise.max(mem.available.saturating_sub(after.before));
            if !short {
                after.calm.get_or_insert(now);
            } else if after
                .calm
                .take()
                .is_some_and(|t| now.saturating_sub(t) >= CALM)
            {
                self.after = None;
            }
        }
        if !short {
            self.recovered();
            return report;
        }
        if let Some(reason) = &self.halted {
            report.stopped = Some(reason.clone().into_owned());
            return report;
        }
        if self.acted && !low(&self.usable(mem), term, g.swap_percent) {
            return report;
        }
        let window = Duration::from_secs(g.window_seconds);
        while self
            .actions
            .front()
            .is_some_and(|t| now.saturating_sub(*t) >= window)
        {
            self.actions.pop_front();
        }
        if self.actions.len() >= g.max_actions {
            let reason = format!(
                "The freeze guard reached its limit of {} actions in {} seconds and will not end another application yet.",
                g.max_actions, g.window_seconds
            );
            self.hold(&mut report, reason);
            return report;
        }
        // A dry run reports once per shortage and has nothing more to list.
        if g.dry_run && self.previewed {
            return report;
        }
        if self.system.candidates(&mut self.list).is_err() {
            return report;
        }
        self.drop_tracked(&plan.policy);
        let Some(target) = choose(&self.list, &plan.policy).cloned() else {
            self.hold(
                &mut report,
                "Memory is nearly exhausted, but the freeze guard found no application it may end."
                    .into(),
            );
            return report;
        };
        let mut unit = self.unit(&target, &plan.policy);
        let record = |kill, outcome, before, after, processes: usize| Record {
            unix_seconds: timestamp(),
            event: Event::Guard {
                target: target.identity,
                kill,
                outcome,
                processes: u32::try_from(processes).unwrap_or(u32::MAX),
            },
            level,
            before_bytes: before,
            available_bytes: after,
            utilization_bps: None,
        };
        let name = |unit: &Option<Unit>| match unit {
            Some(u) if u.processes > 1 => format!(
                "{} and the other {} processes of its application",
                describe(&target),
                u.processes - 1
            ),
            _ => describe(&target),
        };
        if g.dry_run {
            if !self.previewed {
                self.previewed = true;
                let kill_now = mem.available < kill;
                let n = unit.as_ref().map_or(1, |u| u.processes);
                report.records.push(record(
                    kill_now,
                    Outcome::Preview,
                    Some(mem.available),
                    None,
                    n,
                ));
                report.notice = Some(format!(
                    "Dry run: the freeze guard would {} {}. {} MiB of memory is available.",
                    if kill_now { "kill" } else { "close" },
                    name(&unit),
                    mem.available >> 20
                ));
            }
            return report;
        }
        if let Some(name) = self.taker(&plan.policy) {
            let reason = taken_by(&name);
            if let Some(after) = &mut self.after
                && !std::mem::replace(&mut after.told, true)
            {
                report.notice = Some(reason.clone());
            }
            report.stopped = Some(reason.clone());
            self.halted = Some(reason.into());
            return report;
        }
        // Read memory again immediately before the signal.
        let Ok(mem) = self.system.memory() else {
            return report;
        };
        let usable = self.usable(mem);
        let deciding = if self.acted { usable } else { mem };
        if !low(&deciding, term, g.swap_percent) || !armed() {
            return report;
        }
        let before = mem.available;
        let mut killed = deciding.available < kill;
        self.actions.push_back(now);
        let mut processes = match self.send(&target, &mut unit, killed) {
            Ok(n) => n,
            Err(_) => {
                report
                    .records
                    .push(record(killed, Outcome::Failed, Some(before), None, 1));
                return report;
            }
        };
        let repeated = std::mem::replace(&mut self.acted, true);
        report.records.push(record(
            killed,
            Outcome::Attempt,
            Some(before),
            None,
            processes,
        ));
        let mut deadline = self.system.now()
            + if killed {
                EXIT_WAIT
            } else {
                Duration::from_secs(g.term_wait_seconds)
            };
        let look = if killed { LOOK } else { LOOK_QUICK };
        let until = self.system.now() + look;
        self.remember(before, until);
        let mut latest = mem;
        let mut settled = usable;
        let mut ended = false;
        let mut outdated = false;
        loop {
            if !self.running(&target, &unit) {
                ended = true;
                break;
            }
            if let Ok(m) = self.system.memory() {
                latest = m;
            }
            // Judge a later action by the same figures that led to it.
            let seen = if repeated && !killed {
                self.usable(latest)
            } else {
                latest
            };
            // Headroom returned while the application closes on its own.
            if !killed && !low(&seen, term, g.swap_percent) {
                break;
            }
            let now = self.system.now();
            if !killed && (seen.available < kill || now >= deadline) {
                if !armed() {
                    outdated = true;
                    break;
                }
                match self.send(&target, &mut unit, true) {
                    Ok(n) => processes = n,
                    Err(_) => {
                        // It may already be exiting after the close request.
                        let until = now + EXIT_WAIT;
                        while self.running(&target, &unit) && self.system.now() < until {
                            self.system.sleep(POLL);
                        }
                        ended = !self.running(&target, &unit);
                        if !ended {
                            report.records.push(record(
                                true,
                                Outcome::Failed,
                                Some(latest.available),
                                None,
                                processes,
                            ));
                        }
                        break;
                    }
                }
                killed = true;
                report.records.push(record(
                    true,
                    Outcome::Attempt,
                    Some(latest.available),
                    None,
                    processes,
                ));
                deadline = now + EXIT_WAIT;
                continue;
            }
            if killed && now >= deadline {
                break;
            }
            self.system.sleep(POLL);
        }
        if ended {
            let until = self.system.now() + RELEASE_WAIT;
            while self.system.now() < until {
                if let Ok(m) = self.system.memory() {
                    latest = m;
                    settled = self.usable(m);
                    if !low(&settled, term, g.swap_percent) {
                        break;
                    }
                }
                self.system.sleep(POLL);
            }
        }
        if self.after.as_ref().is_some_and(|a| !a.known) {
            // There was too little time after the signal. Later is better
            // than never, although growth until now is missed.
            let until = self.system.now() + LOOK;
            self.remember(before, until);
        }
        if let Some(after) = &mut self.after {
            let rise = settled.available.saturating_sub(usable.available);
            let seen = latest.available.saturating_sub(before);
            after.rise = after.rise.max(rise).max(seen);
        }
        let outcome = match (ended, killed) {
            (true, _) => Outcome::Succeeded,
            (false, true) => Outcome::Failed,
            (false, false) => Outcome::Rechecked,
        };
        report.records.push(record(
            killed,
            outcome,
            Some(before),
            Some(latest.available),
            processes,
        ));
        let verb = match (ended, killed) {
            (true, true) => "killed",
            (true, false) => "closed",
            (false, true) => "could not kill",
            (false, false) => "asked to close",
        };
        let mut notice = format!(
            "The freeze guard {verb} {} because memory was nearly exhausted. Available memory: {} MiB before, {} MiB now.",
            name(&unit),
            before >> 20,
            latest.available >> 20
        );
        if low(&latest, term, g.swap_percent) && (!ended || low(&settled, term, g.swap_percent)) {
            let helped = settled.available.saturating_sub(usable.available) >= HELPED_BYTES;
            self.halted = match (ended, helped) {
                // The next evaluation decides with the new settings.
                _ if outdated => None,
                (false, _) => Some(STILL_RUNNING.into()),
                (true, false) => Some(NO_GAIN.into()),
                (true, true) => None,
            };
            report.stopped = self.halted.clone().map(Into::into);
            // After a helpful action the next evaluation may act again. If the
            // allowance is used up, that evaluation reports the limit.
            notice.push(' ');
            notice.push_str(match self.halted.as_deref() {
                Some(reason) => reason,
                None if outdated => "The guard stopped there because its settings changed.",
                None if self.actions.len() < g.max_actions => {
                    "Memory is still low, so the guard may end another application."
                }
                None => "Memory is still low.",
            });
        }
        report.notice = Some(notice);
        report
    }
}

/// A name that any program can choose, as text for people.
fn clean(name: &str) -> String {
    name.chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, '<' | '>' | '&'))
        .take(40)
        .collect()
}

/// Why the guard halts when a program beyond its reach takes the memory.
fn taken_by(name: &[u8]) -> String {
    let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    // The kernel can cut a name inside a character.
    let name = String::from_utf8_lossy(&name[..end]).replace('\u{fffd}', "");
    let name = clean(&name);
    let name = match name.trim() {
        "" => "Another program",
        name => name,
    };
    format!(
        "{name} took most of the memory that the freeze guard freed, and NeroCore may not end it. The guard will not end another application until available memory recovers."
    )
}

/// The process name for the notification, as untrusted text.
fn describe(c: &GuardCandidate) -> String {
    let name = clean(full_name(&c.name, &c.executable).unwrap_or(&c.name));
    format!(
        "{} (PID {})",
        if name.is_empty() {
            "an application"
        } else {
            &name
        },
        c.identity.pid
    )
}

mod worker {
    use super::*;
    use crate::{monitor::Shared, warnings::GuardNotices};
    use std::{
        io,
        sync::atomic::Ordering,
        thread::{self, JoinHandle},
    };

    /// Records waiting for the controller to write them to the audit.
    const MAX_PENDING: usize = 64;

    #[cfg(target_os = "linux")]
    pub fn spawn(shared: Shared, notices: GuardNotices) -> io::Result<JoinHandle<()>> {
        spawn_with(
            shared,
            notices,
            nerocore_platform::native::control::Guard::default(),
        )
    }

    /// Evaluate at least every second while armed, and at once when the
    /// sampler sees available memory below the close threshold.
    pub fn spawn_with<S: GuardSystem + 'static>(
        shared: Shared,
        notices: GuardNotices,
        system: S,
    ) -> io::Result<JoinHandle<()>> {
        thread::Builder::new()
            .name("freeze-guard".into())
            .spawn(move || {
                let _ = shared.guard_thread.set(thread::current());
                let mut engine = Engine::new(system);
                let mut plan: Option<Plan> = None;
                let mut prepared = false;
                while !shared.stop.load(Ordering::Acquire) {
                    // Copy the settings only when they change, so a check
                    // while memory is plentiful allocates nothing.
                    if let Ok(published) = shared.guard_plan.lock()
                        && *published != plan
                    {
                        plan.clone_from(&published);
                    }
                    if let Some(plan) = plan.as_ref().filter(|p| p.armed()) {
                        if !prepared && shared.guard.lock().is_ok_and(|s| s.unavailable.is_none()) {
                            prepared = true;
                            let locked = engine.prepare();
                            if let Err(why) = &locked {
                                eprintln!("freeze guard: {why}");
                            }
                            if let Ok(mut status) = shared.guard.lock() {
                                status.locked_bytes = locked.as_ref().ok().copied();
                                status.lock_warning = locked.err();
                            }
                        }
                        let level = shared
                            .state
                            .lock()
                            .ok()
                            .and_then(|s| s.pressure.as_ref().map(|p| p.level))
                            .unwrap_or(Level::Emergency);
                        // Not only a pause ends an action. A dry run or a new
                        // protection must not wait for the next one either.
                        let armed = || {
                            !shared.stop.load(Ordering::Acquire)
                                && shared
                                    .guard_plan
                                    .lock()
                                    .is_ok_and(|p| p.as_ref() == Some(plan))
                        };
                        let report = engine.evaluate(plan, level, &armed);
                        publish(&shared, &report);
                        if let Some(text) = report.notice {
                            notices.send(level, text);
                        }
                    } else {
                        if prepared {
                            prepared = false;
                            engine.release();
                        }
                        if let Ok(mut status) = shared.guard.lock() {
                            status.stopped = None;
                            status.locked_bytes = None;
                            status.lock_warning = None;
                        }
                    }
                    thread::park_timeout(Duration::from_secs(1));
                }
                engine.release();
            })
    }

    fn publish(shared: &Shared, report: &Report) {
        if let Ok(mut status) = shared.guard.lock() {
            status.stopped.clone_from(&report.stopped);
            if let Some(last) = report.records.last() {
                status.last = Some(*last);
            }
        }
        if report.records.is_empty() {
            return;
        }
        if let Ok(mut pending) = shared.guard_records.lock() {
            let room = MAX_PENDING.saturating_sub(pending.len());
            pending.extend(report.records.iter().take(room));
        }
        // The recovery worker writes the audit.
        if let Some(worker) = shared.recovery.get() {
            worker.unpark();
        }
    }
}
#[cfg(target_os = "linux")]
pub use worker::spawn;
#[cfg(test)]
use worker::spawn_with;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
