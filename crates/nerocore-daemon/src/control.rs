//! Serialized action admission and audit. No sampling thread waits on this lock.
use crate::{
    history::{HistoryView, Journal, timestamp},
    monitor::Shared,
};
use nerocore_engine::{
    config::Config,
    metrics::Metric,
    prediction::critical_reserve,
    pressure::Level,
    recovery::{Candidate, Decision, Evidence, Intent, Planner},
    rules::{Action, Policy, Rule, valid_path},
    snapshot::ProcessIdentity,
};
use nerocore_ipc::{Event, GuardStatus, Operation, Outcome, Record, Response};
use nerocore_platform::{
    control::{Backend, GuardSupport},
    native::{Control, now},
    storage::{self, Paths},
};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::Ordering},
    thread,
    time::Duration,
};

pub type Handle = Arc<Mutex<Controller>>;
pub struct Controller {
    pub config: Config,
    /// The rules in effect: those of `config`, with protected links followed.
    pub policy: Policy,
    links: Links,
    // Sampler and classifier settings are fixed for the daemon session.
    active_monitor: nerocore_engine::config::Monitor,
    active_critical_percent: u8,
    config_path: PathBuf,
    backend: Box<dyn Backend>,
    planner: Planner,
    audit: HistoryView,
    journal: Journal,
    pending: Option<Record>,
    cursor: usize,
    /// The last decision the automatic worker recorded for each target, so a
    /// long shortage cannot push actions out of the capped audit.
    noted: HashMap<ProcessIdentity, Event>,
    /// When it was last checked whether the guard could act, and the answer.
    guard_checked: Option<Duration>,
    guard_support: GuardSupport,
}

/// Where protected links lead. Linux names a running program by its real path,
/// so a protected link alone would protect nothing.
#[derive(Default)]
struct Links {
    /// The policy that `found` belongs to.
    source: Policy,
    checked: Option<Duration>,
    /// Real paths for each protected path. Earlier ones stay, because an
    /// update can move a link while the old program still runs.
    found: HashMap<PathBuf, Vec<PathBuf>>,
}

/// How often links are followed again, and the most targets kept for one.
const LINK_RECHECK: Duration = Duration::from_secs(60);
const MAX_LINKED: usize = 8;

impl Links {
    fn protected(policy: &Policy) -> impl Iterator<Item = &PathBuf> {
        let rules = policy.rules.iter().filter(|r| r.protected);
        policy
            .protected
            .iter()
            .chain(rules.flat_map(|r| &r.executables))
    }

    /// Whether [`Links::follow`] has to be called.
    fn outdated(&self, policy: &Policy, at: Duration) -> bool {
        self.source != *policy
            || self
                .checked
                .is_none_or(|t| at.saturating_sub(t) >= LINK_RECHECK)
    }

    /// The policy with the real path of every protected link. This only ever
    /// adds protection. An approval still needs the exact path.
    fn follow(&mut self, policy: &Policy, at: Duration) -> Policy {
        self.found
            .retain(|path, _| Self::protected(policy).any(|p| p == path));
        for path in Self::protected(policy) {
            if let Ok(real) = std::fs::canonicalize(path)
                && real != *path
                && valid_path(&real)
            {
                let known = self.found.entry(path.clone()).or_default();
                if !known.contains(&real) {
                    known.truncate(MAX_LINKED - 1);
                    known.insert(0, real);
                }
            }
        }
        self.source = policy.clone();
        self.checked = Some(at);
        let real = |path: &PathBuf| self.found.get(path).into_iter().flatten().cloned();
        let mut all = policy.clone();
        all.protected.extend(policy.protected.iter().flat_map(real));
        for rule in all.rules.iter_mut().filter(|r| r.protected) {
            let more: Vec<_> = rule.executables.iter().flat_map(real).collect();
            rule.executables.extend(more);
        }
        all
    }
}

/// How often it is checked whether the freeze guard could act.
const GUARD_RECHECK: Duration = Duration::from_secs(10);
/// The same while the guard is off or can never act here.
const GUARD_RECHECK_SLOW: Duration = Duration::from_secs(60);
/// The most targets whose last decision is remembered.
const MAX_NOTED: usize = 4096;

impl Controller {
    pub fn owner(&self) -> String {
        self.backend.owner()
    }
    pub fn native(paths: &Paths, config: Config) -> Handle {
        Arc::new(Mutex::new(Self::new(
            paths,
            config,
            Box::new(Control {
                runtime: paths.runtime.clone(),
            }),
        )))
    }

    fn new(paths: &Paths, config: Config, backend: Box<dyn Backend>) -> Self {
        let audit = HistoryView::default();
        let journal = Journal::recovery(paths.logs.join("recovery"));
        if paths.logs.join("recovery").exists() && journal.restore(timestamp(), &audit).is_err() {
            audit.failed();
        }
        let mut links = Links::default();
        Self {
            policy: links.follow(&config.policy, now()),
            links,
            active_monitor: config.monitor.clone(),
            active_critical_percent: config.pressure.critical_percent,
            config,
            config_path: paths.config.clone(),
            backend,
            planner: Planner::default(),
            audit,
            journal,
            pending: None,
            cursor: 0,
            noted: HashMap::new(),
            guard_checked: None,
            guard_support: GuardSupport::Ready,
        }
    }

    fn evidence(&self, shared: &Shared) -> Result<Evidence, String> {
        let state = shared.state.lock().map_err(|_| "sampler unavailable")?;
        let at = now();
        let sample = state.history.back().ok_or("no pressure sample")?;
        let p = state.pressure.as_ref().ok_or("no pressure assessment")?;
        let monitor = &self.active_monitor;
        let interval = [
            monitor.normal_interval_ms,
            monitor.elevated_interval_ms,
            monitor.high_interval_ms,
            monitor.critical_interval_ms,
            monitor.emergency_interval_ms,
        ][p.level as usize];
        let age = Duration::from_millis(interval * 2);
        let available = match sample.data.available_bytes {
            Metric::Value(n) => Some(n),
            _ => None,
        };
        let reserve = match sample.data.physical_total_bytes {
            Metric::Value(n) => critical_reserve(n, self.active_critical_percent),
            _ => 0,
        };
        let warning = Duration::from_millis(state.warned_ms);
        let warned = state.incident.is_some_and(|start| {
            state.warned_ms != 0
                && warning >= start
                && at.saturating_sub(warning)
                    >= Duration::from_secs(self.config.automation.grace_seconds)
        });
        Ok(Evidence {
            now: at,
            sampled: sample.collected_at,
            level: p.level,
            confidence: p.confidence,
            available,
            reserve,
            warned,
            fresh: sample.current(at, age).is_ok()
                && state.error.is_none()
                && !shared.stop.load(Ordering::Acquire),
        })
    }

    fn refresh_policy(&mut self) {
        let at = now();
        if self.links.outdated(&self.config.policy, at) {
            self.policy = self.links.follow(&self.config.policy, at);
        }
    }

    /// Publish the guard's settings, support and thresholds for status.
    fn refresh_guard(&mut self, shared: &Shared) {
        self.refresh_policy();
        let at = now();
        // Apps come and go. What the system lacks does not change.
        let wait = match self.guard_support {
            GuardSupport::Missing(_) => GUARD_RECHECK_SLOW,
            _ if !self.config.guard.enabled => GUARD_RECHECK_SLOW,
            _ => GUARD_RECHECK,
        };
        if self
            .guard_checked
            .is_none_or(|t| at.saturating_sub(t) >= wait)
        {
            self.guard_support = self.backend.guard_support(&self.policy);
            self.guard_checked = Some(at);
        }
        let total = shared.state.lock().ok().and_then(|s| {
            s.history
                .back()
                .and_then(|x| match x.data.physical_total_bytes {
                    Metric::Value(n) => Some(n),
                    _ => None,
                })
        });
        let g = &self.config.guard;
        let thresholds = total.map(|t| g.thresholds(t));
        if let Ok(mut status) = shared.guard.lock() {
            *status = GuardStatus {
                enabled: g.enabled,
                dry_run: g.dry_run,
                paused: self.config.automation.paused,
                unavailable: self.guard_support.problem().map(Into::into),
                idle: matches!(self.guard_support, GuardSupport::Idle(_)),
                term_bytes: thresholds.map(|t| t.0),
                kill_bytes: thresholds.map(|t| t.1),
                swap_percent: g.swap_percent,
                stopped: status.stopped.take(),
                last: status.last,
                locked_bytes: status.locked_bytes,
                lock_warning: status.lock_warning.take(),
            };
        }
        let plan = crate::guard::Plan {
            guard: g.clone(),
            paused: self.config.automation.paused,
            policy: self.policy.clone(),
        };
        // A guard that can never act needs no early wake and no faster
        // sampling. One without a target does, because an app can open and
        // fill the memory before the next check.
        let missing = matches!(self.guard_support, GuardSupport::Missing(_));
        let trigger = match thresholds {
            Some((term, _)) if plan.armed() && !missing => term,
            _ => 0,
        };
        shared.guard_trigger.store(trigger, Ordering::Release);
        if let Ok(mut published) = shared.guard_plan.lock()
            && published.as_ref() != Some(&plan)
        {
            *published = Some(plan);
            drop(published);
            // Act on a new setting, such as a pause, without waiting.
            if let Some(guard) = shared.guard_thread.get() {
                guard.unpark();
            }
        }
    }

    /// Write the guard's actions to the recovery audit.
    fn audit_guard(&mut self, shared: &Shared) {
        let records = match shared.guard_records.lock() {
            Ok(mut pending) if !pending.is_empty() => std::mem::take(&mut *pending),
            _ => return,
        };
        for record in records {
            Self::note_incident(shared, &record);
            let _ = self.save_event(record);
        }
    }

    fn note_incident(shared: &Shared, record: &Record) {
        shared
            .incidents
            .acted(record, || Some(shared.processes.lock().ok()?.clone()));
    }

    fn save_event(&mut self, event: Record) -> Result<(), String> {
        self.audit.add(event);
        if self
            .journal
            .append(timestamp(), [event].into_iter())
            .is_err()
        {
            self.audit.failed();
            return Err("recovery audit unavailable".into());
        }
        Ok(())
    }

    /// Record a decision not to act. The automatic worker decides every
    /// second, so it records a target again only when the decision changes.
    fn note(&mut self, id: ProcessIdentity, record: Record, automatic: bool) -> Result<(), String> {
        if automatic {
            if self.noted.get(&id) == Some(&record.event) {
                return Ok(());
            }
            if self.noted.len() >= MAX_NOTED {
                self.noted.clear();
            }
            self.noted.insert(id, record.event);
        }
        self.save_event(record)
    }

    fn record(d: &Decision, outcome: Outcome) -> Record {
        Record {
            unix_seconds: timestamp(),
            event: Event::Recovery {
                target: d.target,
                action: d.action,
                outcome,
            },
            level: d.level,
            before_bytes: d.available_bytes,
            available_bytes: None,
            utilization_bps: None,
        }
    }

    fn log(&mut self, d: &Decision, outcome: Outcome) -> Result<(), String> {
        let record = Self::record(d, outcome);
        if matches!(outcome, Outcome::Succeeded | Outcome::Failed) {
            self.pending = Some(record);
        }
        self.save_event(record)
    }

    fn check_config(&self) -> Result<(), String> {
        let disk =
            storage::load(&self.config_path).map_err(|_| "configuration unreadable or invalid")?;
        if disk != self.config {
            return Err("configuration changed on disk. Restart to reload".into());
        }
        Ok(())
    }

    fn assess(
        &mut self,
        id: ProcessIdentity,
        expected: &Path,
        intent: Intent,
        shared: &Shared,
    ) -> Result<(Decision, Option<Rule>), String> {
        self.refresh_policy();
        let mut info = self.backend.inspect(id)?;
        if info.row.identity() != Ok(id)
            || info.row.executable != Metric::Value(expected.to_owned())
        {
            return Err("target changed since scan".into());
        }
        let matched = self
            .policy
            .resolve(&info.target(id), &self.backend.owner(), timestamp());
        let limit = matched
            .ok()
            .filter(|_| intent.requested == Some(Action::Enforce))
            .map(|r| self.backend.budget(id, Some(r)));
        if limit.as_ref().is_some_and(|b| {
            matches!(
                b.mode,
                nerocore_engine::budget::Mode::Eligible | nerocore_engine::budget::Mode::Partial
            )
        }) {
            info.supported.push(Action::Enforce);
        }
        let rss = match info.row.resident_bytes {
            Metric::Value(n) => Some(n),
            _ => None,
        };
        self.check_config()?;
        let e = self.evidence(shared)?;
        self.planner.observe(e);
        let mut decision = self.planner.plan(
            &self.config.automation,
            e,
            Candidate {
                id,
                rss,
                matched,
                supported: &info.supported,
            },
            intent,
        );
        if self.pending.is_some() && decision.eligible {
            decision.eligible = false;
            decision.reason = "Waiting for the previous action's follow-up measurement".into();
        }
        if let Some(report) = limit
            && !info.supported.contains(&Action::Enforce)
        {
            decision.reason = report.reason;
        }
        Ok((decision, matched.ok().cloned()))
    }

    /// A client's request. Every one is recorded.
    fn request(
        &mut self,
        shared: &Shared,
        id: ProcessIdentity,
        path: &Path,
        requested: Option<Action>,
        preview: bool,
    ) -> Result<Decision, String> {
        self.submit(shared, id, path, requested, preview, false)
    }

    /// Both clients and the automatic worker pass through the same final checks.
    fn submit(
        &mut self,
        shared: &Shared,
        id: ProcessIdentity,
        path: &Path,
        requested: Option<Action>,
        preview: bool,
        automatic: bool,
    ) -> Result<Decision, String> {
        self.check_config()?;
        let intent = Intent {
            requested,
            preview,
            paused: self.config.automation.paused,
        };
        let (mut d, rule) = match self.assess(id, path, intent, shared) {
            Ok(result) => result,
            Err(error) => {
                if let Ok(e) = self.evidence(shared) {
                    let record = Record {
                        unix_seconds: timestamp(),
                        event: Event::Recovery {
                            target: id,
                            action: requested,
                            outcome: Outcome::Skipped,
                        },
                        level: e.level,
                        before_bytes: e.available,
                        available_bytes: None,
                        utilization_bps: None,
                    };
                    self.note(id, record, automatic)?;
                }
                return Err(error);
            }
        };
        if !d.eligible || d.dry_run {
            let outcome = if d.eligible {
                Outcome::Preview
            } else {
                Outcome::Skipped
            };
            self.note(id, Self::record(&d, outcome), automatic)?;
            return Ok(d);
        }
        let action = d.action.ok_or("no action")?;
        let rule = rule.ok_or("no authorization")?;
        self.noted.remove(&id);
        self.log(&d, Outcome::Attempt)?;
        let mut verify = || -> Result<(), String> {
            let (check, authorization) = self.assess(id, path, intent, shared)?;
            if !check.eligible
                || check.dry_run
                || check.action != Some(action)
                || authorization.as_ref() != Some(&rule)
            {
                return Err(format!("final check denied: {}", check.reason));
            }
            Ok(())
        };
        if let Err(err) = verify() {
            self.log(&d, Outcome::Skipped)?;
            return Err(err);
        }
        let result = self.backend.execute(id, path, &self.policy, &rule, action);
        self.planner
            .attempted(&self.config.automation, &d, now(), result.is_ok());
        let outcome = if result.is_ok() {
            Outcome::Succeeded
        } else {
            Outcome::Failed
        };
        Self::note_incident(shared, &Self::record(&d, outcome));
        self.log(&d, outcome)?;
        result?;
        d.reason = "Native request accepted. Awaiting a fresh pressure sample.".into();
        Ok(d)
    }

    fn rules(&self) -> Response {
        Response::Rules {
            policy: self.config.policy.clone(),
            automation: self.config.automation.clone(),
        }
    }
    fn save(&mut self, updated: Config) -> Result<Response, String> {
        updated.validate()?;
        self.check_config()?;
        storage::save(&self.config_path, &updated).map_err(|e| e.to_string())?;
        self.config = updated;
        Ok(self.rules())
    }

    pub fn handle(&mut self, shared: &Shared, operation: Operation) -> Result<Response, String> {
        let result = self.dispatch(shared, operation);
        self.refresh_guard(shared);
        shared.incidents.enable(self.config.incidents.enabled);
        result
    }

    fn dispatch(&mut self, shared: &Shared, operation: Operation) -> Result<Response, String> {
        match operation {
            Operation::Settings => Ok(Response::Settings(Box::new(self.config.clone()))),
            Operation::List => Ok(self.rules()),
            Operation::Audit => {
                let mut page = self.audit.get().map_err(|e| e.to_string())?;
                page.enabled = true;
                page.events
                    .retain(|r| timestamp().saturating_sub(r.unix_seconds) < 30 * 86400);
                Ok(Response::History(page))
            }
            Operation::Add { rule, confirmed } => {
                rule.validate()?;
                if !rule.actions.is_empty() && !confirmed {
                    return Err("Action approval requires confirmation".into());
                }
                let mut cfg = self.config.clone();
                cfg.policy.rules.push(rule);
                self.save(cfg)
            }
            Operation::Protect {
                path,
                protected,
                confirmed,
            } => {
                if !nerocore_engine::rules::valid_path(&path) {
                    return Err("Invalid protection path".into());
                }
                let mut cfg = self.config.clone();
                if protected {
                    if !cfg.policy.protected.contains(&path) {
                        cfg.policy.protected.push(path);
                    }
                } else {
                    if !confirmed {
                        return Err("Removing protection requires confirmation".into());
                    }
                    cfg.policy.protected.retain(|p| p != &path);
                    let mut links = Links::default();
                    if links.follow(&cfg.policy, now()).protected_path(&path) {
                        return Err("A rule or a link to this program still protects it".into());
                    }
                }
                self.save(cfg)
            }
            Operation::Pause { paused, confirmed } => {
                if !paused && !confirmed {
                    return Err("Resuming requires confirmation".into());
                }
                let mut cfg = self.config.clone();
                cfg.automation.paused = paused;
                let result = self.save(cfg);
                if paused && result.is_err() {
                    self.config.automation.paused = true;
                    return Err(
                        "Paused in memory only. Check configuration and restart before resuming"
                            .into(),
                    );
                }
                result
            }
            Operation::Budget { target } => {
                self.check_config()?;
                let id = target.identity;
                let info = self.backend.inspect(id)?;
                if info.row.identity() != Ok(id)
                    || info.row.executable != Metric::Value(target.executable)
                {
                    return Err("stale target".into());
                }
                let report = match self
                    .policy
                    .resolve(&info.target(id), &self.owner(), timestamp())
                {
                    Ok(rule) => self.backend.budget(id, Some(rule)),
                    Err(reason) => nerocore_engine::budget::Report {
                        reason: format!("No eligible policy ({reason:?})"),
                        ..self.backend.budget(id, None)
                    },
                };
                Ok(Response::Budget(report))
            }
            Operation::Preview => {
                self.check_config()?;
                let batch = shared
                    .processes
                    .lock()
                    .map_err(|_| "scanner unavailable")?
                    .clone();
                if batch.at.is_none() || batch.error.is_some() || batch.truncated {
                    return Err("Waiting for a complete process scan".into());
                }
                let mut results = Vec::new();
                let mut failure = None;
                for row in &batch.rows {
                    let (Ok(id), Metric::Value(path)) = (row.data.identity(), &row.data.executable)
                    else {
                        continue;
                    };
                    if self
                        .config
                        .policy
                        .rules
                        .iter()
                        .any(|r| r.executables.contains(path))
                    {
                        // A process that exited or changed since the scan is skipped
                        // (and audited as skipped) instead of failing the whole preview.
                        match self.request(shared, id, path, None, true) {
                            Ok(d) => results.push(d),
                            Err(e) => {
                                failure.get_or_insert(e);
                            }
                        }
                        if results.len() == 32 {
                            break;
                        }
                    }
                }
                match failure {
                    Some(e) if results.is_empty() => Err(e),
                    _ => Ok(Response::Decisions(results)),
                }
            }
            Operation::Recover {
                target,
                action,
                preview,
                confirmed,
            } => {
                if !preview && (!confirmed || action.is_none()) {
                    return Err("An explicit action and confirmation are required".into());
                }
                let decision =
                    self.request(shared, target.identity, &target.executable, action, preview)?;
                if !preview && (!decision.eligible || decision.dry_run) {
                    return Err(format!("Action was not executed. {}", decision.reason));
                }
                Ok(Response::Decisions(vec![decision]))
            }
            Operation::Update {
                config,
                base,
                confirmed,
            } => {
                if self.config.fingerprint() != base {
                    return Err("Settings changed elsewhere. Reload and try again".into());
                }
                config.validate()?;
                let changes = config.loosened(&self.config);
                if !changes.is_empty() && !confirmed {
                    return Err(format!("Confirmation required: {}", changes.join("; ")));
                }
                self.save(*config)?;
                Ok(Response::Settings(Box::new(self.config.clone())))
            }
            Operation::Run => self.run_now(shared).map(Response::Decisions),
        }
    }

    fn tick(&mut self, shared: &Shared) -> Result<(), String> {
        self.refresh_guard(shared);
        self.audit_guard(shared);
        let a = &self.config.automation;
        if self.pending.is_none() && (!a.enabled || a.paused) {
            self.noted.clear();
            return Ok(());
        }
        let evidence = self.evidence(shared)?;
        self.planner.observe(evidence);
        // The next shortage records its decisions again. Levels fall slowly,
        // so memory hovering at the reserve does not repeat them.
        if evidence.fresh && evidence.level < Level::High {
            self.noted.clear();
        }
        if let Some(record) = self.pending {
            if !evidence.fresh || !self.planner.rechecked(evidence.sampled) {
                return Ok(());
            }
            if let Event::Recovery { target, action, .. } = record.event {
                self.save_event(Record {
                    event: Event::Recovery {
                        target,
                        action,
                        outcome: Outcome::Rechecked,
                    },
                    unix_seconds: timestamp(),
                    level: evidence.level,
                    available_bytes: evidence.available,
                    ..record
                })?;
            }
            self.pending = None;
            return Ok(());
        }
        if !evidence.shortage() || !evidence.warned {
            return Ok(());
        }
        self.pass(shared, evidence, true).map(|_| ())
    }

    /// Select the next running instance of an approved rule and submit it to
    /// the same admission path as every other request.
    fn pass(
        &mut self,
        shared: &Shared,
        evidence: Evidence,
        automatic: bool,
    ) -> Result<Option<Decision>, String> {
        let batch = shared
            .processes
            .lock()
            .map_err(|_| "scanner unavailable")?
            .clone();
        if batch.error.is_some()
            || batch.truncated
            || batch.at.is_none_or(|t| {
                evidence.now.saturating_sub(t)
                    > Duration::from_millis(self.active_monitor.process_interval_ms * 2)
            })
        {
            return Err("Waiting for a complete, current process scan".into());
        }
        let rows = &batch.rows;
        for _ in 0..rows.len() {
            self.cursor = (self.cursor + 1) % rows.len();
            let r = &rows[self.cursor].data;
            let (Ok(id), Metric::Value(path)) = (r.identity(), &r.executable) else {
                continue;
            };
            if self.config.policy.rules.iter().any(|rule| {
                rule.executables.contains(path)
                    && rule.actions.iter().any(|a| *a != Action::Enforce)
            }) {
                return self
                    .submit(shared, id, path, None, false, automatic)
                    .map(Some);
            }
        }
        Ok(None)
    }

    /// A manual trigger from the tray or hotkey. It only removes the wait for
    /// the next worker tick; every automatic precondition still applies.
    fn run_now(&mut self, shared: &Shared) -> Result<Vec<Decision>, String> {
        self.check_config()?;
        let a = &self.config.automation;
        if !a.enabled || a.paused {
            return Err("Automation is paused or globally disabled. Nothing was attempted".into());
        }
        if self.pending.is_some() {
            return Err("Waiting for the previous action's follow-up measurement".into());
        }
        let evidence = self.evidence(shared)?;
        self.planner.observe(evidence);
        if !evidence.shortage() {
            return Err("No confident memory shortage. Configured recovery needs High pressure or above with the reserve exhausted".into());
        }
        if !evidence.warned {
            return Err("Waiting for a delivered pressure warning and its grace period".into());
        }
        match self.pass(shared, evidence, false)? {
            Some(d) => Ok(vec![d]),
            None => Err("No running application matches a rule with an approved action".into()),
        }
    }
}

pub fn spawn(control: Handle, shared: Shared) -> io::Result<thread::JoinHandle<()>> {
    // Before the first sample, so that no status says that the guard is off
    // while it is on.
    if let Ok(mut controller) = control.lock() {
        controller.refresh_guard(&shared);
    }
    thread::Builder::new()
        .name("recovery".into())
        .spawn(move || {
            let _ = shared.recovery.set(thread::current());
            while !shared.stop.load(Ordering::Acquire) {
                if let Ok(mut controller) = control.lock() {
                    let _ = controller.tick(&shared);
                }
                thread::park_timeout(Duration::from_secs(1));
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nerocore_engine::{
        metrics::Sample,
        pressure::{Assessment, Confidence},
        snapshot::{ProcessMetrics, Protection, SystemMetrics},
    };
    use nerocore_platform::control::Inspection;
    use std::sync::atomic::AtomicUsize;

    /// Records the audit view keeps.
    const RECENT: usize = 256;

    const ID: ProcessIdentity = ProcessIdentity {
        pid: 42,
        start_ticks: 400,
    };
    const EXE: &str = if cfg!(windows) {
        "C:/apps/editor.exe"
    } else {
        "/apps/editor"
    };
    struct Mock {
        change: &'static str,
        checks: usize,
        calls: Arc<AtomicUsize>,
        config: PathBuf,
        shared: Shared,
    }
    impl Backend for Mock {
        fn owner(&self) -> String {
            "1000".into()
        }
        fn guard_support(&self, _: &nerocore_engine::rules::Policy) -> GuardSupport {
            match self.change {
                "no target" => GuardSupport::Idle("nothing to end".into()),
                "target" => GuardSupport::Ready,
                _ => GuardSupport::Missing("The freeze guard is available on Linux only.".into()),
            }
        }
        fn inspect(&mut self, id: ProcessIdentity) -> Result<Inspection, String> {
            self.checks += 1;
            let mut row = ProcessMetrics::new(id.pid);
            row.start_ticks = Metric::Value(ID.start_ticks);
            row.owner_id = Metric::Value(self.owner());
            row.executable = Metric::Value(EXE.into());
            row.resident_bytes = Metric::Value(1024);
            row.protection = Metric::Value(Protection::Unprotected);
            let mut supported = vec![Action::Close];
            if self.checks == 2 {
                match self.change {
                    "disable" | "policy" => {
                        let mut cfg = storage::load(&self.config).unwrap();
                        if self.change == "disable" {
                            cfg.automation.enabled = false;
                        } else {
                            cfg.policy.rules.clear();
                        }
                        storage::save(&self.config, &cfg).unwrap();
                    }
                    "recovered" => sample(&self.shared, 4096),
                    "pid" => row.pid += 1,
                    "reused" => row.start_ticks = Metric::Value(ID.start_ticks + 1),
                    "exec" => row.executable = Metric::Value("/different/editor".into()),
                    "owner" => row.owner_id = Metric::Value("2000".into()),
                    "critical" => row.protection = Metric::Value(Protection::System),
                    "self" => row.protection = Metric::Value(Protection::NeroCore),
                    "permission" => supported.clear(),
                    "gone" => return Err("target gone".into()),
                    _ => {}
                }
            }
            Ok(Inspection {
                row,
                parents: vec![],
                complete: true,
                supported,
            })
        }
        fn execute(
            &mut self,
            _: ProcessIdentity,
            _: &Path,
            _: &nerocore_engine::rules::Policy,
            _: &Rule,
            _: Action,
        ) -> Result<(), String> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if self.change == "timeout" {
                Err("timeout".into())
            } else {
                Ok(())
            }
        }
    }
    fn sample(shared: &Shared, mib: u64) {
        let mut s = shared.state.lock().unwrap();
        s.history.push_back(Sample {
            collected_at: now(),
            data: SystemMetrics {
                physical_total_bytes: Metric::Value(8 << 30),
                available_bytes: Metric::Value(mib << 20),
                ..Default::default()
            },
        });
        s.pressure = Some(Assessment {
            level: Level::Emergency,
            confidence: Confidence::High,
            reason: String::new(),
            suggestion: String::new(),
            changed: false,
        });
        s.incident = Some(Duration::ZERO);
        s.warned_ms = 1;
    }
    /// Wait for the clock to move. A sample taken in the same tick as an action
    /// does not count as later, and Windows ticks last about 16 ms.
    fn next_tick() {
        let start = now();
        while now() == start {
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn setup(change: &'static str) -> (tempfile::TempDir, Controller, Shared, Arc<AtomicUsize>) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: tmp.path().join("config.toml"),
            runtime: tmp.path().into(),
            logs: tmp.path().into(),
            history: tmp.path().into(),
            incidents: tmp.path().into(),
        };
        let mut config = Config::default();
        config.automation.enabled = true;
        config.automation.dry_run = false;
        config.automation.grace_seconds = 1;
        config.policy.rules.push(
            serde_json::from_value(
                serde_json::json!({"name":"editor","executables":[EXE],"actions":["close"]}),
            )
            .unwrap(),
        );
        storage::save(&paths.config, &config).unwrap();
        let shared = Shared::default();
        sample(&shared, 10);
        let calls = Arc::new(AtomicUsize::new(0));
        let backend = Mock {
            change,
            checks: 0,
            calls: calls.clone(),
            config: paths.config.clone(),
            shared: shared.clone(),
        };
        let mut controller = Controller::new(&paths, config, Box::new(backend));
        // The one sample stays fresh for ten seconds, not half a second. A busy
        // computer can take that long to save the settings.
        controller.active_monitor.emergency_interval_ms = 5000;
        (tmp, controller, shared, calls)
    }
    #[test]
    fn invalidated_requests_never_dispatch() {
        for why in [
            "pid",
            "reused",
            "exec",
            "owner",
            "permission",
            "critical",
            "self",
            "gone",
            "disable",
            "policy",
            "recovered",
        ] {
            let (_dir, mut c, s, calls) = setup(why);
            assert!(
                c.request(&s, ID, Path::new(EXE), Some(Action::Close), false)
                    .is_err(),
                "{why}"
            );
            assert_eq!(calls.load(Ordering::Relaxed), 0);
            assert!(matches!(
                c.audit.get().unwrap().events.back().unwrap().event,
                Event::Recovery {
                    outcome: Outcome::Skipped,
                    ..
                }
            ));
        }
    }
    #[test]
    fn no_client_needed_and_only_new_sample_reports_headroom() {
        for change in ["timeout", "ok"] {
            let (_dir, mut c, s, calls) = setup(change);
            assert!(
                c.request(&s, ID, Path::new(EXE), None, true)
                    .unwrap()
                    .eligible
            );
            assert_eq!(calls.load(Ordering::Relaxed), 0);
            assert_eq!(
                c.request(&s, ID, Path::new(EXE), None, false).is_err(),
                change == "timeout"
            );
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            c.tick(&s).unwrap();
            let last = c.pending.unwrap();
            assert_eq!(last.available_bytes, None);
            assert!(
                matches!(
                    last.event,
                    Event::Recovery {
                        outcome: Outcome::Failed,
                        ..
                    }
                ) == (change == "timeout")
            );
            next_tick();
            sample(&s, 4096);
            c.tick(&s).unwrap();
            assert!(c.pending.is_none());
            assert_eq!(
                c.audit
                    .get()
                    .unwrap()
                    .events
                    .back()
                    .unwrap()
                    .available_bytes,
                Some(4096 << 20)
            );
            assert_eq!(calls.load(Ordering::Relaxed), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_protected_link_protects_the_program_it_leads_to() {
        use std::os::unix::fs::symlink;
        let (tmp, mut c, shared, _calls) = setup("ok");
        let root = tmp.path().canonicalize().unwrap();
        let program = |name: &str| {
            let path = root.join(name);
            std::fs::write(&path, "").unwrap();
            path
        };
        let (old, new, other) = (program("app-1"), program("app-2"), program("other"));
        let link = root.join("app");
        symlink(&old, &link).unwrap();
        let protect = |path: &Path, protected| Operation::Protect {
            path: path.into(),
            protected,
            confirmed: true,
        };
        let guard = |path: &Path| {
            let plan = shared.guard_plan.lock().unwrap();
            plan.as_ref().unwrap().policy.protected_path(path)
        };
        c.handle(&shared, protect(&link, true)).unwrap();
        assert!(guard(&link) && guard(&old) && !guard(&new) && !guard(&other));
        // The file keeps what the user wrote.
        assert_eq!(
            storage::load(&c.config_path).unwrap().policy.protected,
            std::slice::from_ref(&link)
        );
        // An update moves the link while the old program still runs.
        std::fs::remove_file(&link).unwrap();
        symlink(&new, &link).unwrap();
        c.links.checked = None;
        c.refresh_guard(&shared);
        assert!(guard(&old) && guard(&new));
        // The link still protects it, so this must not look like a success.
        assert!(c.handle(&shared, protect(&new, false)).is_err());
        c.handle(&shared, protect(&link, false)).unwrap();
        assert!(!guard(&link) && !guard(&old) && !guard(&new));

        // A protected rule works the same way. An approval never follows links.
        let rule = |name: &str, extra: serde_json::Value| {
            let mut rule = serde_json::json!({"name": name, "executables": [link]});
            rule.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            Operation::Add {
                rule: serde_json::from_value(rule).unwrap(),
                confirmed: true,
            }
        };
        c.handle(
            &shared,
            rule("close", serde_json::json!({"actions": ["close"]})),
        )
        .unwrap();
        let close = |c: &Controller| c.policy.rules.iter().find(|r| r.name == "close").cloned();
        assert_eq!(close(&c).unwrap().executables, std::slice::from_ref(&link));
        assert!(!guard(&new));
        c.handle(
            &shared,
            rule("keep", serde_json::json!({"protected": true})),
        )
        .unwrap();
        assert!(guard(&new));
    }

    #[test]
    fn client_controls_are_checked_in_the_daemon() {
        let (_tmp, mut c, shared, calls) = setup("ok");
        let recover = |preview, confirmed, ticks| Operation::Recover {
            target: nerocore_ipc::Target {
                identity: ProcessIdentity {
                    start_ticks: ticks,
                    ..ID
                },
                executable: EXE.into(),
            },
            action: Some(Action::Close),
            preview,
            confirmed,
        };
        let before = c.config.clone();
        let mut malformed = before.policy.rules[0].clone();
        assert!(
            c.handle(
                &shared,
                Operation::Add {
                    rule: malformed.clone(),
                    confirmed: false
                }
            )
            .is_err()
        );
        malformed.executables.clear();
        assert!(
            c.handle(
                &shared,
                Operation::Add {
                    rule: malformed,
                    confirmed: true
                }
            )
            .is_err()
        );
        assert!(c.handle(&shared, recover(false, false, 400)).is_err());
        assert!(c.handle(&shared, recover(false, true, 401)).is_err());
        assert_eq!(storage::load(&c.config_path).unwrap(), before);
        for protected in [true, false] {
            if !protected {
                assert!(
                    c.handle(
                        &shared,
                        Operation::Protect {
                            path: EXE.into(),
                            protected,
                            confirmed: false
                        }
                    )
                    .is_err()
                );
            }
            c.handle(
                &shared,
                Operation::Protect {
                    path: EXE.into(),
                    protected,
                    confirmed: true,
                },
            )
            .unwrap();
            let Response::Decisions(d) = c.handle(&shared, recover(true, false, 400)).unwrap()
            else {
                panic!()
            };
            assert_eq!(d[0].eligible, !protected);
            if protected {
                assert!(c.handle(&shared, recover(false, true, 400)).is_err());
            }
        }
        c.handle(
            &shared,
            Operation::Pause {
                paused: true,
                confirmed: false,
            },
        )
        .unwrap();
        assert!(c.handle(&shared, recover(false, true, 400)).is_err());
        assert!(
            c.handle(
                &shared,
                Operation::Pause {
                    paused: false,
                    confirmed: false
                }
            )
            .is_err()
        );
        assert!(!shared.stop.load(Ordering::Acquire));
        assert!(storage::load(&c.config_path).unwrap().automation.paused);
        c.handle(
            &shared,
            Operation::Pause {
                paused: false,
                confirmed: true,
            },
        )
        .unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        c.handle(&shared, recover(false, true, 400)).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let Response::History(audit) = c.handle(&shared, Operation::Audit).unwrap() else {
            panic!()
        };
        assert!(audit.enabled && !audit.events.is_empty());
    }

    // Start in a warned High incident with ample headroom. Measure from
    // publishing Critical until the mocked backend sees the approved decision.
    // Keep sampling while the worker sleeps so a stale reading cannot qualify.
    #[test]
    fn critical_decision_without_gui() {
        use std::time::Instant;
        let mut times = Vec::new();
        for delay in [50, 150, 250, 350, 450, 550, 650, 750, 850, 950] {
            let (_tmp, c, shared, calls) = setup("ok");
            scanned(&shared);
            sample(&shared, 4096);
            let (mut reading, mut pressure) = {
                let mut s = shared.state.lock().unwrap();
                let p = s.pressure.as_mut().unwrap();
                p.level = Level::High;
                (
                    s.history.back().copied().unwrap(),
                    s.pressure.clone().unwrap(),
                )
            };
            let worker = spawn(Arc::new(Mutex::new(c)), shared.clone()).unwrap();
            thread::sleep(Duration::from_millis(delay));
            reading.data.available_bytes = Metric::Value(512 << 20);
            pressure.level = Level::Critical;
            let start = Instant::now();
            loop {
                reading.collected_at = now();
                shared.publish(
                    reading.collected_at,
                    Ok(reading),
                    false,
                    Default::default(),
                    Some(pressure.clone()),
                    Duration::from_secs(4),
                );
                let next = Instant::now() + Duration::from_millis(250);
                while Instant::now() < next && calls.load(Ordering::Acquire) == 0 {
                    thread::sleep(Duration::from_micros(100));
                }
                if calls.load(Ordering::Acquire) > 0 || start.elapsed() > Duration::from_secs(3) {
                    break;
                }
            }
            times.push(start.elapsed());
            shared.stop.store(true, Ordering::Release);
            worker.thread().unpark();
            worker.join().unwrap();
            assert_eq!(calls.load(Ordering::Acquire), 1);
        }
        eprintln!("Critical to mock dispatch {times:?}");
        assert!(times.iter().all(|t| *t < Duration::from_millis(500)));
    }

    #[test]
    fn stale_warning_cannot_authorize_recovery_after_sleep() {
        let (_tmp, mut controller, shared, calls) = setup("ok");
        scanned(&shared);
        let (reading, pressure) = {
            let mut state = shared.state.lock().unwrap();
            let reading = *state.history.back().unwrap();
            state.history.back_mut().unwrap().collected_at = Duration::ZERO;
            (reading, state.pressure.clone())
        };
        shared.publish(
            reading.collected_at,
            Ok(reading),
            false,
            Default::default(),
            pressure,
            Duration::from_secs(1),
        );
        assert!(!controller.evidence(&shared).unwrap().warned);
        controller.tick(&shared).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    fn scanned(shared: &Shared) {
        let mut row = nerocore_engine::snapshot::ProcessMetrics::new(ID.pid);
        row.start_ticks = Metric::Value(ID.start_ticks);
        row.executable = Metric::Value(EXE.into());
        *shared.processes.lock().unwrap() = Arc::new(crate::monitor::Batch {
            at: Some(now()),
            rows: vec![Sample {
                collected_at: now(),
                data: row,
            }],
            ..Default::default()
        });
    }

    #[test]
    fn settings_updates_are_validated_and_confirmed() {
        let (_tmp, mut c, shared, calls) = setup("ok");
        let base = c.config.fingerprint();
        let update = |config: &Config, base, confirmed| Operation::Update {
            config: Box::new(config.clone()),
            base,
            confirmed,
        };
        let before = c.config.clone();
        let mut next = before.clone();
        next.ui.theme = nerocore_engine::config::Theme::Light;
        assert!(c.handle(&shared, update(&next, base ^ 1, true)).is_err());
        let mut bad = next.clone();
        bad.pressure.high_percent = 99;
        assert!(c.handle(&shared, update(&bad, base, true)).is_err());
        let mut loose = next.clone();
        loose.automation.allow_termination = true;
        let err = c.handle(&shared, update(&loose, base, false)).unwrap_err();
        assert!(err.contains("termination"), "{err}");
        assert_eq!(storage::load(&c.config_path).unwrap(), before);
        let Response::Settings(saved) = c.handle(&shared, update(&next, base, false)).unwrap()
        else {
            panic!()
        };
        assert_eq!(*saved, next);
        assert_eq!(storage::load(&c.config_path).unwrap(), next);
        assert!(c.handle(&shared, update(&loose, base, true)).is_err());
        c.handle(&shared, update(&loose, next.fingerprint(), true))
            .unwrap();
        assert!(
            storage::load(&c.config_path)
                .unwrap()
                .automation
                .allow_termination
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn guard_needs_confirmation_and_stops_with_pause() {
        let (_tmp, mut c, shared, calls) = setup("ok");
        let status = |shared: &Shared| shared.guard.lock().unwrap().clone();
        // Before any request, the worker's first tick publishes the defaults.
        c.tick(&shared).ok();
        let off = status(&shared);
        assert!(!off.enabled && !off.dry_run && !off.paused && off.last.is_none());
        // 4% and 2% of the 8 GiB sample.
        assert_eq!(off.term_bytes, Some((8 << 30) / 25));
        assert_eq!(off.kill_bytes, Some((8 << 30) / 50));
        assert_eq!(off.swap_percent, 10);
        // The mock is not a Linux backend, so the guard reports why it cannot act.
        assert!(off.unavailable.unwrap().contains("Linux only"));

        let mut on = c.config.clone();
        on.guard.enabled = true;
        let update = |config: &Config, base: u64, confirmed| Operation::Update {
            config: Box::new(config.clone()),
            base,
            confirmed,
        };
        let err = c
            .handle(&shared, update(&on, c.config.fingerprint(), false))
            .unwrap_err();
        assert!(
            err.contains("freeze guard") && err.contains("unsaved work"),
            "{err}"
        );
        assert!(!storage::load(&c.config_path).unwrap().guard.enabled);
        assert!(!status(&shared).enabled);
        c.handle(&shared, update(&on, c.config.fingerprint(), true))
            .unwrap();
        assert!(storage::load(&c.config_path).unwrap().guard.enabled);
        let armed = status(&shared);
        assert!(armed.enabled && !armed.paused);
        assert!(c.config.guard.armed(&c.config.automation));

        // Pause stops the guard at once, and resuming needs confirmation.
        c.handle(
            &shared,
            Operation::Pause {
                paused: true,
                confirmed: false,
            },
        )
        .unwrap();
        assert!(status(&shared).paused);
        assert!(!c.config.guard.armed(&c.config.automation));
        let mut resumed = c.config.clone();
        resumed.automation.paused = false;
        let err = c
            .handle(&shared, update(&resumed, c.config.fingerprint(), false))
            .unwrap_err();
        assert!(
            err.contains("Resume paused automation and the freeze guard"),
            "{err}"
        );

        // Thresholds that would act before the Critical warning are rejected.
        let mut early = c.config.clone();
        early.guard.term_percent = 9;
        early.guard.kill_percent = 3;
        let err = c
            .handle(&shared, update(&early, c.config.fingerprint(), true))
            .unwrap_err();
        assert!(err.contains("Critical"), "{err}");
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    /// Without a target the guard is not shown as ready, but it still watches
    /// closely, because an app can open and fill the memory at once.
    #[test]
    fn a_guard_without_a_target_is_not_ready_but_stays_alert() {
        for (change, shown, alert) in [
            ("target", None, true),
            ("no target", Some("nothing to end"), true),
            ("ok", Some("Linux only"), false),
        ] {
            let (_tmp, mut c, shared, _) = setup(change);
            c.config.guard.enabled = true;
            c.refresh_guard(&shared);
            let status = shared.guard.lock().unwrap().clone();
            match (shown, &status.unavailable) {
                (None, None) => (),
                (Some(want), Some(why)) => assert!(why.contains(want), "{why}"),
                other => panic!("{other:?}"),
            }
            assert_eq!(status.idle, change == "no target");
            let trigger = shared.guard_trigger.load(Ordering::Acquire);
            assert_eq!(trigger > 0, alert, "{change}");
        }
    }

    #[test]
    fn manual_run_keeps_every_automatic_check() {
        let (_tmp, mut c, shared, calls) = setup("ok");
        scanned(&shared);
        sample(&shared, 4096);
        assert!(
            c.handle(&shared, Operation::Run)
                .unwrap_err()
                .contains("shortage")
        );
        sample(&shared, 10);
        c.handle(
            &shared,
            Operation::Pause {
                paused: true,
                confirmed: false,
            },
        )
        .unwrap();
        assert!(c.handle(&shared, Operation::Run).is_err());
        c.handle(
            &shared,
            Operation::Pause {
                paused: false,
                confirmed: true,
            },
        )
        .unwrap();
        *shared.processes.lock().unwrap() = Default::default();
        assert!(
            c.handle(&shared, Operation::Run)
                .unwrap_err()
                .contains("scan")
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        scanned(&shared);
        let Response::Decisions(d) = c.handle(&shared, Operation::Run).unwrap() else {
            panic!()
        };
        assert!(d[0].eligible && !d[0].dry_run);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(
            c.handle(&shared, Operation::Run)
                .unwrap_err()
                .contains("follow-up")
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn manual_run_respects_dry_run() {
        let (_tmp, mut c, shared, calls) = setup("ok");
        scanned(&shared);
        let mut dry = c.config.clone();
        dry.automation.dry_run = true;
        c.handle(
            &shared,
            Operation::Update {
                config: Box::new(dry),
                base: c.config.fingerprint(),
                confirmed: false,
            },
        )
        .unwrap();
        let Response::Decisions(d) = c.handle(&shared, Operation::Run).unwrap() else {
            panic!()
        };
        assert!(d[0].dry_run);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn the_guard_is_reported_before_the_first_check() {
        let (_tmp, mut c, shared, _) = setup("none");
        c.config.guard.enabled = true;
        // The worker ends at once, so that only the start can report it.
        shared.stop.store(true, Ordering::Release);
        spawn(Arc::new(Mutex::new(c)), shared.clone())
            .unwrap()
            .join()
            .unwrap();
        assert!(shared.guard.lock().unwrap().enabled);
    }

    #[test]
    fn a_long_shortage_cannot_push_actions_out_of_the_audit() {
        for dry_run in [false, true] {
            let (_tmp, mut c, shared, calls) = setup("ok");
            c.config.automation.dry_run = dry_run;
            storage::save(&c.config_path, &c.config).unwrap();
            c.save_event(Record {
                unix_seconds: timestamp(),
                event: Event::Guard {
                    target: ID,
                    kill: true,
                    outcome: Outcome::Succeeded,
                    processes: 1,
                },
                level: Level::Emergency,
                before_bytes: None,
                available_bytes: None,
                utilization_bps: None,
            })
            .unwrap();
            let outcomes = |c: &Controller| -> Vec<Outcome> {
                let page = c.audit.get().unwrap();
                page.events
                    .iter()
                    .map(|r| match r.event {
                        Event::Recovery { outcome, .. } | Event::Guard { outcome, .. } => outcome,
                        _ => panic!("unexpected event"),
                    })
                    .collect()
            };
            // More seconds of shortage than the audit view has room for.
            for _ in 0..RECENT + 10 {
                if c.pending.is_some() {
                    next_tick();
                }
                sample(&shared, 10);
                scanned(&shared);
                c.tick(&shared).unwrap();
            }
            use Outcome::*;
            let mut expected = if dry_run {
                vec![Succeeded, Preview]
            } else {
                // Acts once, then waits out the cooldown.
                vec![Succeeded, Attempt, Succeeded, Rechecked, Skipped]
            };
            assert_eq!(outcomes(&c), expected);
            assert_eq!(calls.load(Ordering::Relaxed), usize::from(!dry_run));
            // A new shortage is recorded again.
            sample(&shared, 4096);
            shared
                .state
                .lock()
                .unwrap()
                .pressure
                .as_mut()
                .unwrap()
                .level = Level::Normal;
            c.tick(&shared).unwrap();
            sample(&shared, 10);
            c.tick(&shared).unwrap();
            expected.push(*expected.last().unwrap());
            assert_eq!(outcomes(&c), expected);
            // Every request from the user is recorded.
            for _ in 0..2 {
                let _ = c.handle(&shared, Operation::Run);
                expected.push(*expected.last().unwrap());
            }
            assert_eq!(outcomes(&c), expected);
        }
    }

    #[test]
    fn preview_skips_processes_that_changed_since_the_scan() {
        let (_tmp, mut c, shared, calls) = setup("ok");
        scanned(&shared);
        let mut batch = shared.processes.lock().unwrap().rows.clone();
        let mut gone = batch[0].clone();
        gone.data.start_ticks = Metric::Value(ID.start_ticks + 1);
        batch.insert(0, gone.clone());
        set_rows(&shared, batch);
        let Response::Decisions(d) = c.handle(&shared, Operation::Preview).unwrap() else {
            panic!()
        };
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].target, ID);
        set_rows(&shared, vec![gone]);
        assert!(c.handle(&shared, Operation::Preview).is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    fn set_rows(shared: &Shared, rows: Vec<nerocore_engine::snapshot::ProcessSnapshot>) {
        *shared.processes.lock().unwrap() = Arc::new(crate::monitor::Batch {
            at: Some(now()),
            rows,
            ..Default::default()
        });
    }
}
