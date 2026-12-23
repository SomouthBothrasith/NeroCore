use crate::{
    history::{self, HistoryView, Recorder},
    incidents,
    warnings::{Fresh, Observer},
};
use nerocore_engine::{
    config::{Config, Growth, Monitor},
    growth::{GrowthFinding, GrowthTracker},
    incidents::{Figures, Tracker},
    killers::Killer,
    metrics::{Metric, Unavailable},
    prediction::{Contributor, Forecast, Predictor, leaders},
    pressure::{Assessment, Classifier},
    snapshot::{PressureSignal, ProcessSnapshot, SystemSnapshot},
};
use nerocore_ipc::{Event, Record};
use nerocore_platform::{
    ProcessScanner, SystemSampler,
    native::{Processes, System, Trigger, now},
};
use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

const MAX_HISTORY: usize = 256;
const KEEP: Duration = Duration::from_secs(300);
const MAX_ROWS: usize = 4096;
const WAKE: Duration = Duration::from_millis(250);

#[derive(Default)]
pub struct State {
    pub incident: Option<Duration>,
    pub warned_ms: u64,
    /// Kills by the kernel since the daemon started, and when the last was seen.
    pub kernel_kills: (Metric<u64>, Option<u64>),
    pub pressure: Option<Assessment>,
    pub forecast: Forecast,
    pub history: VecDeque<SystemSnapshot>,
    pub error: Option<Unavailable>,
    pub sequence: u64,
    pub native_events: bool,
}

impl State {
    fn publish(&mut self, at: Duration, result: Result<SystemSnapshot, Unavailable>) {
        self.sequence = self.sequence.wrapping_add(1);
        while self.history.len() >= MAX_HISTORY
            || self
                .history
                .front()
                .is_some_and(|s| at.saturating_sub(s.collected_at) > KEEP)
        {
            self.history.pop_front();
        }
        self.error = result.err();
        if let Ok(snapshot) = result {
            self.history.push_back(snapshot);
        }
    }
}

#[derive(Default)]
pub struct Batch {
    pub budgets: Vec<nerocore_engine::budget::Usage>,
    pub contributors: Vec<Contributor>,
    pub largest: Vec<Contributor>,
    pub findings: Vec<GrowthFinding>,
    pub at: Option<Duration>,
    pub rows: Vec<ProcessSnapshot>,
    pub apps: nerocore_engine::apps::AppList,
    /// The largest and fastest growing apps, while incidents are recorded.
    pub figures: Option<Arc<Figures>>,
    /// The same for desktop warnings, while those are on. Never stored.
    pub leading: Option<Arc<Figures>>,
    pub killers: Metric<Vec<Killer>>,
    pub truncated: bool,
    pub error: Option<Unavailable>,
}

#[derive(Default, Clone)]
pub struct Shared {
    pub journal: HistoryView,
    pub recovery: Arc<std::sync::OnceLock<thread::Thread>>,
    pub state: Arc<Mutex<State>>,
    /// Subscribers sleep on the sequence number under the state lock.
    pub published: Arc<Condvar>,
    pub processes: Arc<Mutex<Arc<Batch>>>,
    pub stop: Arc<AtomicBool>,
    /// Written by the recovery and guard workers, read for status.
    pub guard: Arc<Mutex<nerocore_ipc::GuardStatus>>,
    /// The guard's settings, published by the controller. `None` until the
    /// first refresh.
    pub guard_plan: Arc<Mutex<Option<crate::guard::Plan>>>,
    pub guard_thread: Arc<std::sync::OnceLock<thread::Thread>>,
    /// Guard actions for the controller to write to the audit.
    pub guard_records: Arc<Mutex<Vec<Record>>>,
    /// Available memory in bytes below which a sample wakes the guard. Zero
    /// while the guard is off, paused or unavailable.
    pub guard_trigger: Arc<AtomicU64>,
    /// The incident recorder's switch, and what other threads tell it.
    pub incidents: Arc<incidents::Inbox>,
}

impl Shared {
    /// A thread panicked while it changed something that status, a pause or
    /// the guard need.
    fn damaged(&self) -> bool {
        self.state.is_poisoned()
            || self.processes.is_poisoned()
            || self.guard.is_poisoned()
            || self.guard_plan.is_poisoned()
            || self.guard_records.is_poisoned()
    }

    fn guard_interval(&self, sample: &SystemSnapshot) -> Option<Duration> {
        if self.guard_trigger.load(Ordering::Acquire) == 0 {
            return None;
        }
        // Policy updates and the guard worker can briefly hold this lock.
        // Never wait for them or lengthen the gap during a possible shortage.
        let Ok(plan) = self.guard_plan.try_lock() else {
            return Some(crate::guard::FASTEST);
        };
        match plan.as_ref() {
            Some(p) => crate::guard::interval(&p.guard, &sample.data),
            None => Some(crate::guard::FASTEST),
        }
    }

    pub(crate) fn publish(
        &self,
        at: Duration,
        result: Result<SystemSnapshot, Unavailable>,
        native: bool,
        forecast: Forecast,
        pressure: Option<Assessment>,
        max_gap: Duration,
    ) {
        if let Ok(s) = &result
            && let nerocore_engine::metrics::Metric::Value(available) = s.data.available_bytes
            && available < self.guard_trigger.load(Ordering::Acquire)
            && let Some(guard) = self.guard_thread.get()
        {
            guard.unpark();
        }
        // A busy consumer may miss a sample but cannot stop the sampler.
        if let Ok(mut state) = self.state.try_lock() {
            // A warning from before sleep or a prolonged sampler stall must
            // never satisfy the grace period of a new incident.
            if state
                .history
                .back()
                .is_some_and(|s| s.current(at, max_gap).is_err())
            {
                state.incident = None;
            }
            let urgent = pressure.as_ref().is_some_and(|p| {
                p.level >= nerocore_engine::pressure::Level::Critical
                    && (state.incident.is_none()
                        || state
                            .pressure
                            .as_ref()
                            .is_none_or(|old| old.level < p.level))
            });
            state.native_events = native;
            state.forecast = forecast;
            if pressure.as_ref().is_some_and(Assessment::warrants_warning) {
                state.incident.get_or_insert(at);
            } else {
                state.incident = None;
            }
            state.pressure = pressure;
            state.publish(at, result);
            drop(state);
            if urgent && let Some(worker) = self.recovery.get() {
                worker.unpark();
            }
            self.published.notify_all();
        }
    }
}

struct Schedule {
    intervals: [Duration; 5],
    scan: Duration,
    next: Duration,
    next_scan: Duration,
}

impl Schedule {
    fn new(m: Monitor) -> Self {
        Self {
            intervals: [
                m.normal_interval_ms,
                m.elevated_interval_ms,
                m.high_interval_ms,
                m.critical_interval_ms,
                m.emergency_interval_ms,
            ]
            .map(Duration::from_millis),
            scan: Duration::from_millis(m.process_interval_ms),
            next: Duration::ZERO,
            next_scan: Duration::ZERO,
        }
    }

    // Deadlines are relative to the current tick. Never catch up with a burst after resume.
    fn due(&mut self, at: Duration, level: usize) -> (bool, bool) {
        let sample = at >= self.next;
        let scan = at >= self.next_scan;
        if sample {
            self.next = at + self.intervals[level.min(4)];
        }
        if scan {
            self.next_scan = at + self.scan;
        }
        (sample, scan)
    }
}

fn scan_loop(
    rx: mpsc::Receiver<()>,
    shared: Shared,
    cfg: Growth,
    log: Recorder,
    control: crate::control::Handle,
    mut warnings: crate::warnings::BudgetWarnings,
) {
    let mut tracker = GrowthTracker::default();
    let mut apps = Tracker::default();
    let mut scanner = Processes::default();
    let mut spare = Vec::new();
    while rx.recv().is_ok() && !shared.stop.load(Ordering::Relaxed) {
        let mut batch = Batch {
            at: Some(now()),
            rows: std::mem::take(&mut spare),
            ..Default::default()
        };
        batch.error = scanner
            .scan_processes(&mut |row| {
                if batch.rows.len() < MAX_ROWS {
                    batch.rows.push(row);
                } else {
                    batch.truncated = true;
                }
            })
            .err();
        batch.killers = scanner.killers();
        batch.apps = scanner.apps();
        batch.apps.finish(&mut batch.rows);
        batch.figures = shared.incidents.figures(&batch);
        if warnings.wanted() {
            batch.leading = batch.figures.clone().or_else(|| {
                Some(Arc::new(apps.scan(
                    batch.at?,
                    history::timestamp(),
                    &batch.apps,
                    &batch.rows,
                    batch.error,
                    batch.truncated,
                )))
            });
        }
        batch.findings = tracker.scan(
            &mut batch.rows,
            batch.error.is_none() && !batch.truncated,
            &cfg,
        );
        for f in &batch.findings {
            let level = shared
                .state
                .try_lock()
                .ok()
                .and_then(|s| s.pressure.as_ref().map(|p| p.level))
                .unwrap_or_default();
            log.record(Record {
                unix_seconds: history::timestamp(),
                level,
                available_bytes: None,
                before_bytes: None,
                utilization_bps: None,
                event: Event::Growth {
                    identity: f.identity,
                    score: f.score,
                    from_bytes: f.from_bytes,
                    to_bytes: f.to_bytes,
                    elapsed_ms: f.elapsed_ms,
                },
            });
        }
        let policy = control
            .try_lock()
            .ok()
            .map(|c| (c.policy.clone(), c.owner()));
        if let Some((policy, owner)) = policy {
            batch.budgets = policy.usage(&mut batch.rows, &owner, history::timestamp());
            if batch.error.is_none() && !batch.truncated && !batch.budgets.is_empty() {
                let level = shared
                    .state
                    .try_lock()
                    .ok()
                    .and_then(|s| s.pressure.as_ref().map(|p| p.level))
                    .unwrap_or_default();
                warnings.check(now(), level, &batch.budgets, &log);
            }
        }
        batch.contributors = leaders(&batch.rows, true);
        batch.largest = leaders(&batch.rows, false);
        if let Ok(mut latest) = shared.processes.lock() {
            let old = std::mem::replace(&mut *latest, Arc::new(batch));
            drop(latest);
            if let Ok(mut old) = Arc::try_unwrap(old) {
                old.rows.clear();
                spare = old.rows;
            }
        }
    }
}

pub fn run(config: Config, shared: Shared, control: crate::control::Handle) -> io::Result<()> {
    let paths = nerocore_platform::storage::Paths::discover()?;
    run_with(config, paths, shared, control, |_shared, _observer| {
        #[cfg(target_os = "linux")]
        return crate::guard::spawn(_shared, _observer.guard_notices()).map(Some);
        #[cfg(not(target_os = "linux"))]
        Ok(None)
    })
}

fn run_with(
    config: Config,
    paths: nerocore_platform::storage::Paths,
    shared: Shared,
    control: crate::control::Handle,
    guard: impl FnOnce(Shared, &Observer) -> io::Result<Option<thread::JoinHandle<()>>>,
) -> io::Result<()> {
    let mut schedule = Schedule::new(config.monitor);
    let (log, journal) = history::start(config.history, &paths, shared.journal.clone())?;
    shared.incidents.enable(config.incidents.enabled);
    let (mut incidents, incident_writer) = incidents::start(
        paths.incidents,
        shared.incidents.clone(),
        shared.stop.clone(),
    )?;
    let mut observer = Observer::new(config.notifications, log.clone())?;
    let mut trigger = Trigger::open().ok();
    let mut sampler = System::new();
    let mut predictor = Predictor::default();
    let mut classifier = Classifier::default();
    let max_age = schedule.intervals[0] * 2;
    let (tx, rx) = mpsc::sync_channel(1);
    let worker = shared.clone();
    let (rules, policy) = (control.clone(), control.clone());
    let warnings = observer.budget_warnings();
    let scanner = thread::Builder::new()
        .name("process-scan".into())
        .spawn(move || scan_loop(rx, worker, config.growth, log, policy, warnings))?;
    let recovery = crate::control::spawn(control, shared.clone())?;
    let guard = guard(shared.clone(), &observer)?;
    let mut urgent_until = Duration::ZERO;
    let mut pending: Option<PressureSignal> = None;
    while !shared.stop.load(Ordering::Relaxed) {
        // Never go on without a worker, or with settings that nobody can
        // change. Clients would still show that the user is protected. systemd
        // restarts the service, and everyone else sees that nothing runs.
        let workers = [&scanner, &recovery, &journal, &incident_writer];
        let ended = workers
            .into_iter()
            .chain(&guard)
            .find(|worker| worker.is_finished())
            .map(|worker| worker.thread().name().unwrap_or("worker").to_owned())
            .or_else(|| (rules.is_poisoned() || shared.damaged()).then(|| "request".into()));
        // Workers also end when they are asked to.
        if let Some(name) = ended
            && !shared.stop.load(Ordering::Acquire)
        {
            return Err(io::Error::other(format!(
                "monitoring stopped because its {name} thread failed"
            )));
        }
        let at = now();
        let (sample, scan) = schedule.due(at, classifier.level() as usize);
        if scan {
            let _ = tx.try_send(());
        }
        if sample {
            let mut result = sampler.sample_system();
            // Dispatch reports changes of state. A warning remains active until
            // a new level arrives, including a return to normal.
            #[cfg(target_os = "macos")]
            {
                pending = trigger.as_ref().and_then(Trigger::current_signal);
            }
            if let Ok(sample) = &mut result
                && let Some(signal) = pending.take()
            {
                sample.data.pressure = nerocore_engine::metrics::Metric::Value(signal);
            }
            let forecast = match &mut result {
                Ok(sample) => predictor.observe(sample, config.pressure.critical_percent),
                Err(_) => {
                    predictor = Predictor::default();
                    Forecast::default()
                }
            };
            let pressure = match &result {
                Ok(sample) => {
                    classifier.observe(sample, now(), max_age, &config.pressure, forecast)
                }
                Err(_) => classifier.missing(),
            };
            if let Ok(sample) = &result {
                observer.observe(sample, &pressure, || {
                    // The last scan can be from before a program filled the
                    // memory. If one waits already, it is as good.
                    let _ = tx.try_send(());
                    Some(Fresh::new(&shared, at))
                });
            }
            let mut wait = schedule.intervals[pressure.level as usize];
            if let Ok(sample) = &result
                && let Some(soon) = shared.guard_interval(sample)
            {
                wait = wait.min(soon);
            }
            schedule.next = at + wait;
            let sample = result.as_ref().ok().copied();
            let (level, confirmed) = (pressure.level, pressure.warrants_warning());
            shared.publish(
                at,
                result,
                trigger.is_some(),
                forecast,
                Some(pressure),
                max_age,
            );
            if let Ok(mut state) = shared.state.try_lock() {
                state.warned_ms = observer.delivered.load(Ordering::Acquire);
                state.kernel_kills = observer.kernel_kills();
            }
            if let Some(sample) = &sample {
                incidents.observe(sample, level, confirmed, || {
                    shared.processes.try_lock().ok()?.figures.clone()
                });
                if let Some(notice) = shared.incidents.take_unfinished() {
                    observer.explain(notice);
                }
            }
        }
        let wait = schedule
            .next
            .min(schedule.next_scan)
            .saturating_sub(now())
            .min(WAKE);
        if pending.is_none()
            && let Some(source) = &mut trigger
        {
            match source.next_signal(wait) {
                Ok(Some(signal)) => {
                    pending = Some(signal);
                    if signal == PressureSignal::Normal {
                        continue;
                    }
                    // Take one early scan at the onset of a stall episode.
                    // Continuous events cannot trigger a scan on every system tick.
                    if now() >= urgent_until {
                        schedule.next_scan = now();
                    }
                    urgent_until = now() + Duration::from_secs(5);
                    schedule.next = schedule.next.min(now() + schedule.intervals[3]);
                }
                Ok(None) => (),
                Err(_) => trigger = None,
            }
        } else {
            thread::sleep(wait);
        }
    }
    drop(tx);
    scanner
        .join()
        .map_err(|_| io::Error::other("process worker failed"))?;
    recovery.thread().unpark();
    recovery
        .join()
        .map_err(|_| io::Error::other("recovery worker failed"))?;
    if let Some(guard) = guard {
        guard.thread().unpark();
        guard
            .join()
            .map_err(|_| io::Error::other("freeze guard failed"))?;
    }
    drop(observer);
    incidents.finish();
    // Allow pending records to flush, but a blocked backend cannot hold shutdown indefinitely.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    for writer in [journal, incident_writer] {
        while !writer.is_finished() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if writer.is_finished() {
            writer
                .join()
                .map_err(|_| io::Error::other("history or incident worker failed"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/clock.rs"]
mod clock;

#[cfg(test)]
mod tests {
    use super::*;
    use nerocore_engine::metrics::Sample;
    #[test]
    fn cadences_keep_scans_separate_and_resume_without_bursts() {
        for (level, ms) in [2000, 1000, 500, 250, 250].into_iter().enumerate() {
            let mut clock = clock::ManualClock::default();
            let mut s = Schedule::new(Monitor {
                process_interval_ms: 5000,
                ..Default::default()
            });
            let mut counts = (0, 0);
            for _ in 0..200 {
                let (sample, scan) = s.due(clock.now(), level);
                counts.0 += u32::from(sample);
                counts.1 += u32::from(scan);
                clock.advance(Duration::from_millis(50));
            }
            assert_eq!(counts, (10000 / ms, 2));
            clock.advance(Duration::from_secs(3600));
            assert_eq!(s.due(clock.now(), level), (true, true));
            assert_eq!(s.due(clock.now(), level), (false, false));
        }
    }
    /// Run the daemon's threads in a temporary folder. `start` replaces the
    /// guard. Returns the result, and whether the daemon ended by itself.
    fn run_isolated(
        start: impl FnOnce(Shared, crate::control::Handle) -> Option<thread::JoinHandle<()>>,
    ) -> (io::Result<()>, bool) {
        let tmp = tempfile::tempdir().unwrap();
        let folder = |name: &str| tmp.path().join(name);
        let paths = nerocore_platform::storage::Paths {
            config: folder("config.toml"),
            logs: folder("logs"),
            history: folder("history"),
            incidents: folder("incidents"),
            runtime: folder("run"),
        };
        let mut config = Config::default();
        config.notifications.enabled = false;
        let shared = Shared::default();
        let control = crate::control::Controller::native(&paths, config.clone());
        let stop = shared.stop.clone();
        let (done, finished) = mpsc::channel::<()>();
        let watchdog = thread::spawn(move || {
            let late = finished.recv_timeout(Duration::from_secs(5)).is_err();
            stop.store(true, Ordering::Release);
            !late
        });
        let handle = control.clone();
        let result = run_with(config, paths, shared, control, |shared, _| {
            Ok(start(shared, handle))
        });
        let _ = done.send(());
        (result, watchdog.join().unwrap())
    }

    #[test]
    fn the_daemon_ends_when_a_worker_dies() {
        // Otherwise the status would still say that the guard is on.
        let (result, by_itself) =
            run_isolated(|_, _| Some(thread::spawn(|| panic!("a test ends the guard"))));
        assert!(by_itself && result.is_err());
        // A panic in a request leaves the settings locked for good, so that
        // no pause could reach the guard.
        let (result, by_itself) = run_isolated(|_, control| {
            let request = thread::spawn(move || {
                let _held = control.lock();
                panic!("a test ends a request");
            });
            assert!(request.join().is_err());
            None
        });
        assert!(by_itself && result.is_err());
        // An ordinary stop is not a failure, or systemd would restart it.
        let (result, by_itself) = run_isolated(|shared, _| {
            Some(thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                shared.stop.store(true, Ordering::Release);
            }))
        });
        assert!(by_itself && result.is_ok(), "{result:?}");
    }

    #[test]
    fn a_warning_gets_the_apps_of_a_new_scan_without_recording() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = nerocore_platform::storage::Paths {
            config: tmp.path().join("config.toml"),
            logs: tmp.path().join("logs"),
            history: tmp.path().join("history"),
            incidents: tmp.path().join("incidents"),
            runtime: tmp.path().join("run"),
        };
        let shared = Shared::default();
        let (log, _disk) =
            history::start(Default::default(), &paths, shared.journal.clone()).unwrap();
        let observer = Observer::new(Default::default(), log.clone()).unwrap();
        let control = crate::control::Controller::native(&paths, Config::default());
        let (tx, rx) = mpsc::sync_channel(1);
        let (worker, warnings) = (shared.clone(), observer.budget_warnings());
        let scanner = thread::spawn(move || {
            scan_loop(rx, worker, Growth::default(), log, control, warnings);
        });
        for _ in 0..2 {
            let at = now();
            tx.send(()).unwrap();
            let fresh = Fresh::new(&shared, at);
            let apps = (0..5).find_map(|_| fresh.wait()).expect("a scan");
            assert!(!apps.largest.is_empty());
            assert!(shared.processes.lock().unwrap().at >= Some(at));
        }
        assert!(shared.processes.lock().unwrap().figures.is_none());
        drop(tx);
        scanner.join().unwrap();
    }

    #[test]
    fn a_busy_guard_plan_cannot_delay_the_sampler() {
        let shared = Shared::default();
        let sample = Sample {
            collected_at: Duration::ZERO,
            data: Default::default(),
        };
        let _update = shared.guard_plan.lock().unwrap();
        assert_eq!(shared.guard_interval(&sample), None);
        shared.guard_trigger.store(128 << 20, Ordering::Release);
        assert_eq!(shared.guard_interval(&sample), Some(crate::guard::FASTEST));
    }

    #[test]
    fn history_bounds_failures_and_stalled_consumer() {
        let shared = Shared::default();
        let held = shared.state.lock().unwrap();
        shared.publish(
            Duration::ZERO,
            Err(Unavailable::Io),
            false,
            Forecast::default(),
            None,
            KEEP,
        );
        assert_eq!(held.sequence, 0);
        drop(held);
        for i in 0..500 {
            let at = Duration::from_millis(i * 250);
            shared.publish(
                at,
                Ok(Sample {
                    collected_at: at,
                    data: Default::default(),
                }),
                false,
                Forecast::default(),
                None,
                KEEP,
            );
        }
        assert_eq!(shared.state.lock().unwrap().history.len(), MAX_HISTORY);
        for i in 500..510 {
            shared.publish(
                Duration::from_secs(i),
                Err(Unavailable::Io),
                false,
                Forecast::default(),
                None,
                KEEP,
            );
        }
        let state = shared.state.lock().unwrap();
        assert!(state.history.is_empty());
        assert_eq!(state.error, Some(Unavailable::Io));
    }
}
