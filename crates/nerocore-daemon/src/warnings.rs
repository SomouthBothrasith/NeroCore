//! Observation and warning only. There is no process-control interface.
use crate::{
    history::{Recorder, timestamp},
    monitor::{Batch, Shared},
};
use nerocore_engine::{
    config::Notifications,
    incident_report::leading,
    incidents::Figures,
    killers::{KillCounter, kernel_notice},
    metrics::Metric,
    pressure::{Assessment, Level},
    snapshot::SystemSnapshot,
};
use nerocore_ipc::{Event, Record};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

struct Notice {
    record: Record,
    fresh: Option<Fresh>,
    /// The apps to name, one for each line. Filled in just before delivery.
    apps: Vec<String>,
    /// A title and text of its own, from the freeze guard or about the kernel.
    /// It is not a pressure warning.
    message: Option<(&'static str, String)>,
    /// Set once it was delivered, and dropped with the notice, which tells the
    /// observer that it is done.
    ticket: Option<Ticket>,
}

/// How long a warning waits for a process scan. After that it names no apps.
const SCAN_WAIT: Duration = Duration::from_secs(2);

/// The apps of a scan that began after the warning. An older one can be from
/// before a program filled the memory, and would name another one.
pub struct Fresh {
    processes: Arc<Mutex<Arc<Batch>>>,
    stop: Arc<AtomicBool>,
    since: Duration,
    limit: Duration,
}

impl Fresh {
    pub fn new(shared: &Shared, since: Duration) -> Self {
        Self {
            processes: shared.processes.clone(),
            stop: shared.stop.clone(),
            since,
            limit: SCAN_WAIT,
        }
    }

    /// Only for the thread that delivers warnings.
    pub fn wait(&self) -> Option<Arc<Figures>> {
        let start = Instant::now();
        loop {
            let batch = self.processes.lock().ok()?.clone();
            if batch.at.is_some_and(|at| at >= self.since) {
                return batch.leading.clone();
            }
            drop(batch);
            if start.elapsed() >= self.limit || self.stop.load(Ordering::Acquire) {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

type Ticket = Arc<AtomicBool>;

/// Room for three waiting notices. At most one of them is about the kernel and
/// one about an earlier shortage, so they cannot take the place of a pressure
/// warning.
const QUEUE: usize = 3;
/// After a login, the notification service can start later than the daemon.
/// The notice about an earlier shortage is therefore tried a few times.
const TRIES: u8 = 6;
const RETRY: Duration = Duration::from_secs(15);
/// The shortest time between two records of kernel kills. A container that is
/// killed again and again would otherwise push other events out of the history.
const KERNEL_RECORDS: Duration = Duration::from_secs(60);

/// Sends freeze guard messages through the desktop warning thread. The
/// default sends nothing, as when notifications are off.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub struct GuardNotices {
    tx: Option<SyncSender<Notice>>,
}

#[cfg(any(target_os = "linux", test))]
impl GuardNotices {
    pub fn send(&self, level: Level, text: String) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Notice {
                record: Record {
                    unix_seconds: timestamp(),
                    event: Event::Observation,
                    level,
                    before_bytes: None,
                    available_bytes: None,
                    utilization_bps: None,
                },
                fresh: None,
                apps: Vec::new(),
                message: Some(("NeroCore freeze guard", text)),
                ticket: None,
            });
        }
    }
}

#[cfg(target_os = "linux")]
const DBUS_TIMEOUT: Duration = Duration::from_secs(2);

/// The name of the installed icon and of the menu entry.
#[cfg(target_os = "linux")]
const APP: &str = "org.nerocore.NeroCore";

/// The icon by name, which follows the icon theme. Desktops do not look into
/// the folder of a copy that was installed with another `PREFIX`, so that one
/// gets the address of its file. `searched` are folders for shared data.
#[cfg(target_os = "linux")]
fn icon(daemon: &std::path::Path, searched: &[std::path::PathBuf]) -> String {
    let file = daemon
        .parent()
        .and_then(|bin| bin.parent())
        .map(|prefix| prefix.join("share"))
        .filter(|share| !searched.contains(share))
        .map(|share| share.join(format!("icons/hicolor/scalable/apps/{APP}.svg")))
        .filter(|file| file.is_file());
    let plain = |c: char| c.is_ascii_alphanumeric() || "._/+-".contains(c);
    match file.as_deref().and_then(|file| file.to_str()) {
        Some(file) if file.chars().all(plain) => format!("file://{file}"),
        _ => APP.into(),
    }
}

/// The connection stays open between messages. GNOME removes the messages of
/// an application, which the `desktop-entry` hint makes this, as soon as their
/// sender leaves the bus.
#[cfg(target_os = "linux")]
struct Desktop<C> {
    connect: C,
    open: Option<dbus::blocking::Connection>,
    icon: String,
}

#[cfg(target_os = "linux")]
impl<C: Fn() -> Result<dbus::blocking::Connection, dbus::Error>> Desktop<C> {
    fn new(connect: C) -> Self {
        let env = |name| std::env::var_os(name).unwrap_or_default();
        let mut searched: Vec<_> = std::env::split_paths(&env("XDG_DATA_DIRS")).collect();
        searched.push(env("XDG_DATA_HOME").into());
        searched.push(std::path::Path::new(&env("HOME")).join(".local/share"));
        searched.extend(["/usr/share".into(), "/usr/local/share".into()]);
        let daemon = std::env::current_exe().unwrap_or_default();
        Self {
            connect,
            open: None,
            icon: icon(&daemon, &searched),
        }
    }

    fn send(&mut self, notice: &Notice) -> Result<(), dbus::Error> {
        if let Some(conn) = &self.open {
            let result = desktop(conn, notice, &self.icon);
            // The bus is a new one after another login.
            if result.is_ok() || conn.channel().is_connected() {
                return result;
            }
        }
        self.open = None;
        let conn = self.open.insert((self.connect)()?);
        desktop(conn, notice, &self.icon)
    }
}

#[cfg(target_os = "linux")]
fn desktop(
    conn: &dbus::blocking::Connection,
    notice: &Notice,
    icon: &str,
) -> Result<(), dbus::Error> {
    use dbus::arg::{PropMap, Variant};
    let level = notice.record.level;
    let (title, mut message) = match (&notice.message, notice.record.event) {
        (Some((title, text)), _) => (title.to_string(), text.clone()),
        (None, Event::BudgetWarning { target }) => (
            "Application memory budget reached".into(),
            format!("Review the group containing PID {}.", target.pid),
        ),
        _ => (
            format!("{level:?} memory pressure"),
            level.suggestion().to_owned(),
        ),
    };
    for line in &notice.apps {
        // Treat app names as untrusted. Never pass notification markup through.
        let plain = |c: &char| !c.is_control() && !matches!(c, '<' | '>' | '&');
        message.push('\n');
        message.extend(line.chars().filter(plain));
    }
    // Never the urgency "critical": GNOME, KDE and others keep such a message on
    // the screen until it is clicked, long after memory recovered.
    let mut hints = PropMap::new();
    hints.insert("desktop-entry".into(), Variant(Box::new(APP.to_owned())));
    hints.insert("urgency".into(), Variant(Box::new(1u8)));
    let proxy = conn.with_proxy(
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        DBUS_TIMEOUT,
    );
    let _: (u32,) = proxy.method_call(
        "org.freedesktop.Notifications",
        "Notify",
        (
            "NeroCore",
            0u32,
            icon,
            title,
            message,
            Vec::<String>::new(),
            hints,
            -1i32,
        ),
    )?;
    Ok(())
}

fn deliver(
    rx: Receiver<Notice>,
    log: Recorder,
    delivered: Arc<std::sync::atomic::AtomicU64>,
    mut send: impl FnMut(&Notice) -> bool,
) {
    while let Ok(mut n) = rx.recv() {
        if let Some(apps) = n.fresh.take().and_then(|fresh| fresh.wait()) {
            n.apps = leading(&apps);
        }
        // These are recorded elsewhere and never count as a delivered
        // pressure warning.
        if n.message.is_some() {
            let sent = send(&n);
            if let Some(ticket) = &n.ticket {
                ticket.store(sent, Ordering::Release);
            }
            continue;
        }
        let event = if send(&n) {
            if !matches!(n.record.event, Event::BudgetWarning { .. }) {
                delivered.store(
                    nerocore_platform::native::now().as_millis() as u64,
                    std::sync::atomic::Ordering::Release,
                );
            }
            Event::WarningDelivered
        } else {
            Event::WarningFailed
        };
        log.record(Record {
            event,
            unix_seconds: timestamp(),
            ..n.record
        });
    }
}

pub struct BudgetWarnings {
    tx: Option<SyncSender<Notice>>,
    cooldown: Duration,
    last: std::collections::HashMap<String, Duration>,
}
impl BudgetWarnings {
    /// Whether warnings are on, so that apps can be named.
    pub fn wanted(&self) -> bool {
        self.tx.is_some()
    }

    pub fn check(
        &mut self,
        at: Duration,
        level: Level,
        usage: &[nerocore_engine::budget::Usage],
        log: &Recorder,
    ) {
        let Some(tx) = &self.tx else {
            return;
        };
        self.last
            .retain(|_, t| at.saturating_sub(*t) < self.cooldown);
        for u in usage.iter().filter(|u| u.exceeded && u.warn) {
            if self.last.contains_key(&u.rule) {
                continue;
            }
            let record = Record {
                unix_seconds: timestamp(),
                event: Event::BudgetWarning {
                    target: u.representative,
                },
                level,
                before_bytes: None,
                available_bytes: None,
                utilization_bps: None,
            };
            self.last.insert(u.rule.clone(), at);
            log.record(record);
            if tx
                .try_send(Notice {
                    record,
                    fresh: None,
                    apps: Vec::new(),
                    message: None,
                    ticket: None,
                })
                .is_err()
            {
                log.record(Record {
                    event: Event::WarningFailed,
                    ..record
                });
            }
        }
    }
}

pub struct Observer {
    pub delivered: Arc<std::sync::atomic::AtomicU64>,
    tx: Option<SyncSender<Notice>>,
    log: Recorder,
    cooldown: Duration,
    last_notice: Option<Duration>,
    last_graph: Option<Duration>,
    last_level: Level,
    before: Option<u64>,
    follow_up: Option<Option<u64>>,
    kernel: KernelKills,
    earlier: Option<Earlier>,
}

/// The notice about a shortage that the last daemon did not see the end of.
struct Earlier {
    message: (&'static str, String),
    tries: u8,
    last: Option<Duration>,
    ticket: Ticket,
}

/// What is known about the kernel's own kills, and what is still to be told.
#[derive(Default)]
struct KernelKills {
    counter: KillCounter,
    /// Kills since the daemon started, once the counter was read.
    seen: Metric<u64>,
    /// When the count last rose.
    last: Option<u64>,
    unrecorded: u64,
    recorded: Option<Duration>,
    unnoticed: u64,
    noticed: Option<Duration>,
    /// Held by a notice until it is delivered.
    ticket: Ticket,
}

impl Observer {
    #[cfg(target_os = "linux")]
    pub fn guard_notices(&self) -> GuardNotices {
        GuardNotices {
            tx: self.tx.clone(),
        }
    }
    pub fn budget_warnings(&self) -> BudgetWarnings {
        BudgetWarnings {
            tx: self.tx.clone(),
            cooldown: self.cooldown,
            last: Default::default(),
        }
    }
    pub fn new(cfg: Notifications, log: Recorder) -> std::io::Result<Self> {
        #[cfg(target_os = "linux")]
        let mut desktop = Desktop::new(dbus::blocking::Connection::new_session);
        Self::with_sender(cfg, log, move |notice| {
            #[cfg(not(target_os = "linux"))]
            {
                let body = match (&notice.message, notice.record.event) {
                    (Some((_, text)), _) => text.clone(),
                    (None, Event::BudgetWarning { target }) => format!(
                        "Memory budget reached for the group containing PID {}",
                        target.pid
                    ),
                    _ => format!(
                        "{:?} memory pressure. {}{}",
                        notice.record.level,
                        notice.record.level.suggestion(),
                        notice
                            .apps
                            .iter()
                            .map(|line| format!("\n{line}"))
                            .collect::<String>()
                    ),
                };
                native_notice(&body)
            }
            #[cfg(target_os = "linux")]
            {
                let start = std::time::Instant::now();
                let sent = desktop.send(notice).is_ok();
                // A service that is still starting may show it after the
                // timeout. Another try could then show it twice.
                sent || notice.ticket.is_some() && start.elapsed() >= DBUS_TIMEOUT
            }
        })
    }

    fn with_sender(
        cfg: Notifications,
        log: Recorder,
        send: impl FnMut(&Notice) -> bool + Send + 'static,
    ) -> std::io::Result<Self> {
        let delivered = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tx = if cfg.enabled {
            let ack = delivered.clone();
            let (tx, rx) = mpsc::sync_channel(QUEUE);
            let sink = log.clone();
            // Never wait for a desktop service on the sampling or shutdown path.
            thread::Builder::new()
                .name("desktop-warning".into())
                .spawn(move || deliver(rx, sink, ack, send))?;
            Some(tx)
        } else {
            None
        };
        Ok(Self {
            delivered,
            tx,
            log,
            cooldown: Duration::from_secs(cfg.cooldown_seconds),
            last_notice: None,
            last_graph: None,
            last_level: Level::Normal,
            before: None,
            follow_up: None,
            kernel: KernelKills::default(),
            earlier: None,
        })
    }

    pub fn observe(
        &mut self,
        s: &SystemSnapshot,
        a: &Assessment,
        fresh: impl FnOnce() -> Option<Fresh>,
    ) {
        self.observe_pressure(s, a, fresh);
        self.observe_kernel(s);
        self.observe_earlier(s.collected_at);
    }

    /// Tell the user once about a shortage before this daemon started.
    pub fn explain(&mut self, message: (&'static str, String)) {
        self.earlier = Some(Earlier {
            message,
            tries: TRIES,
            last: None,
            ticket: Ticket::default(),
        });
    }

    fn observe_earlier(&mut self, at: Duration) {
        let (Some(e), Some(tx)) = (&mut self.earlier, &self.tx) else {
            return;
        };
        if Arc::strong_count(&e.ticket) > 1 {
            return;
        }
        if e.tries == 0 || e.ticket.load(Ordering::Acquire) {
            self.earlier = None;
            return;
        }
        if e.last.is_some_and(|t| at.saturating_sub(t) < RETRY) {
            return;
        }
        let notice = Notice {
            record: Record {
                unix_seconds: timestamp(),
                event: Event::Observation,
                level: self.last_level,
                before_bytes: None,
                available_bytes: None,
                utilization_bps: None,
            },
            fresh: None,
            apps: Vec::new(),
            message: Some(e.message.clone()),
            ticket: Some(e.ticket.clone()),
        };
        if tx.try_send(notice).is_ok() {
            e.tries -= 1;
            e.last = Some(at);
        }
    }

    /// Kills by the kernel since the daemon started, and when the last one was
    /// seen.
    pub fn kernel_kills(&self) -> (Metric<u64>, Option<u64>) {
        (self.kernel.seen, self.kernel.last)
    }

    fn record_kernel(&mut self, available_bytes: Option<u64>) {
        self.log.record(Record {
            unix_seconds: timestamp(),
            event: Event::KernelKills {
                count: std::mem::take(&mut self.kernel.unrecorded),
            },
            level: self.last_level,
            before_bytes: None,
            available_bytes,
            utilization_bps: None,
        });
    }

    fn observe_kernel(&mut self, s: &SystemSnapshot) {
        let at = s.collected_at;
        let total = s.data.oom_kills_total;
        let available_bytes = match s.data.available_bytes {
            Metric::Value(n) => Some(n),
            _ => None,
        };
        let cooldown = self.cooldown;
        let k = &mut self.kernel;
        let new = k.counter.observe(total);
        k.seen = match (k.seen, total) {
            (Metric::Value(n), _) => Metric::Value(n.saturating_add(new)),
            (_, total) => total.map(|_| 0),
        };
        let due = |last: Option<Duration>, wait| last.is_none_or(|t| at.saturating_sub(t) >= wait);
        if new > 0 {
            k.last = Some(timestamp());
            k.unrecorded = k.unrecorded.saturating_add(new);
            // Kills during the cooldown are recorded, but not announced later.
            if self.tx.is_some() && due(k.noticed, cooldown) {
                k.unnoticed = k.unnoticed.saturating_add(new);
            }
        }
        if k.unrecorded > 0 && due(k.recorded, KERNEL_RECORDS) {
            k.recorded = Some(at);
            self.record_kernel(available_bytes);
        }
        let k = &mut self.kernel;
        if k.unnoticed > 0
            && Arc::strong_count(&k.ticket) == 1
            && let Some(tx) = &self.tx
        {
            let notice = Notice {
                record: Record {
                    unix_seconds: timestamp(),
                    event: Event::KernelKills { count: k.unnoticed },
                    level: self.last_level,
                    before_bytes: None,
                    available_bytes,
                    utilization_bps: None,
                },
                fresh: None,
                apps: Vec::new(),
                message: Some(kernel_notice(k.unnoticed)),
                ticket: Some(k.ticket.clone()),
            };
            // If other notices fill the queue, the next sample tries again.
            if tx.try_send(notice).is_ok() {
                k.unnoticed = 0;
                k.noticed = Some(at);
            }
        }
    }

    fn observe_pressure(
        &mut self,
        s: &SystemSnapshot,
        a: &Assessment,
        fresh: impl FnOnce() -> Option<Fresh>,
    ) {
        let at = s.collected_at;
        let available_bytes = match s.data.available_bytes {
            Metric::Value(n) => Some(n),
            _ => None,
        };
        let utilization_bps = match s.data.utilization_bps {
            Metric::Value(n) => Some(n),
            _ => None,
        };
        let record = Record {
            unix_seconds: timestamp(),
            event: Event::Observation,
            level: a.level,
            before_bytes: self.before,
            available_bytes,
            utilization_bps,
        };
        if let Some(before) = self.follow_up.take() {
            self.log.record(Record {
                event: Event::FollowUp,
                before_bytes: before,
                ..record
            });
        }
        if a.changed
            || self
                .last_graph
                .is_none_or(|t| at.saturating_sub(t) >= Duration::from_secs(60))
        {
            let event = if a.changed {
                Event::Transition {
                    from: self.last_level,
                }
            } else {
                Event::Observation
            };
            self.log.record(Record { event, ..record });
            self.last_graph = Some(at);
        }
        self.last_level = a.level;
        self.before = available_bytes;
        if !a.warrants_warning()
            || self
                .last_notice
                .is_some_and(|t| at.saturating_sub(t) < self.cooldown)
        {
            return;
        }
        if let Some(tx) = &self.tx {
            self.last_notice = Some(at);
            let notice = Notice {
                record,
                fresh: fresh(),
                apps: Vec::new(),
                message: None,
                ticket: None,
            };
            let event = if tx.try_send(notice).is_ok() {
                self.follow_up = Some(available_bytes);
                Event::WarningQueued
            } else {
                Event::WarningFailed
            };
            self.log.record(Record { event, ..record });
        }
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        if self.kernel.unrecorded > 0 {
            self.record_kernel(None);
        }
    }
}

#[cfg(windows)]
fn native_notice(body: &str) -> bool {
    notify_rust::Notification::new()
        .summary("NeroCore")
        .body(body)
        .show()
        .is_ok()
}

#[cfg(target_os = "macos")]
fn native_notice(body: &str) -> bool {
    use block2::RcBlock;
    use objc2_foundation::{NSBundle, NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest,
        UNUserNotificationCenter,
    };
    objc2::rc::autoreleasepool(|_| {
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return false;
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let (tx, rx) = mpsc::sync_channel(1);
        let allowed = RcBlock::new(move |granted: objc2::runtime::Bool, error: *mut NSError| {
            let _ = tx.try_send(granted.as_bool() && error.is_null());
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert,
            &allowed,
        );
        if rx.recv_timeout(Duration::from_secs(3)) != Ok(true) {
            return false;
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str("NeroCore"));
        content.setBody(&NSString::from_str(body));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str("org.nerocore.warning"),
            &content,
            None,
        );
        let (tx, rx) = mpsc::sync_channel(1);
        let ack = RcBlock::new(move |error: *mut NSError| {
            let _ = tx.try_send(error.is_null());
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&ack));
        rx.recv_timeout(Duration::from_secs(3)) == Ok(true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{self, HistoryView};
    use nerocore_engine::{
        config::{History, Pressure},
        metrics::{Sample, Unavailable},
        prediction::Predictor,
        pressure::Classifier,
        snapshot::{ProcessIdentity, SystemMetrics},
    };
    use nerocore_platform::storage::Paths;
    use std::{fs, path::Path};

    fn paths(dir: &Path) -> Paths {
        Paths {
            config: dir.join("config"),
            logs: dir.join("logs"),
            history: dir.join("history"),
            incidents: dir.join("incidents"),
            runtime: dir.join("run"),
        }
    }

    /// A finished process scan that found one large app.
    fn scanned(at: u64, name: &str) -> Arc<Batch> {
        let app = nerocore_engine::incidents::Usage {
            name: Some(name.into()),
            app_bytes: 1 << 30,
            swap_bytes: Metric::Value(0),
            estimate: false,
        };
        Arc::new(Batch {
            at: Some(Duration::from_secs(at)),
            leading: Some(Arc::new(Figures {
                unix_seconds: 0,
                error: None,
                partial: false,
                largest: vec![app],
                growing: Vec::new(),
            })),
            ..Default::default()
        })
    }

    #[test]
    fn a_warning_names_apps_of_a_new_scan_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let view = HistoryView::default();
        let (log, disk) = history::start(History::default(), &paths(dir.path()), view).unwrap();
        let (sent, notices) = mpsc::channel();
        let cfg = Notifications {
            cooldown_seconds: 10,
            ..Default::default()
        };
        let mut observer = Observer::with_sender(cfg, log, move |n| {
            sent.send(n.apps.clone()).unwrap();
            true
        })
        .unwrap();
        let shared = Shared::default();
        let publish = |batch| *shared.processes.lock().unwrap() = batch;
        let mut warn = |t, limit| {
            let start = Instant::now();
            let s = sample(t, Metric::Value(0));
            observer.observe(&s, &assessment(Level::High), || {
                let fresh = Fresh::new(&shared, s.collected_at);
                Some(Fresh { limit, ..fresh })
            });
            assert!(start.elapsed() < Duration::from_secs(1), "sampling waited");
        };
        let next = || notices.recv_timeout(Duration::from_secs(20)).unwrap();
        // The last scan is from before the shortage.
        publish(scanned(99, "desktop"));
        warn(100, Duration::from_secs(20));
        thread::sleep(Duration::from_millis(50));
        assert!(notices.try_recv().is_err(), "an old scan was used");
        publish(scanned(101, "filler"));
        assert_eq!(next(), ["filler: 1.0 GiB"]);
        // No new scan in time. The warning still comes.
        warn(200, Duration::from_millis(30));
        assert!(next().is_empty());
        // The daemon stops.
        shared.stop.store(true, Ordering::Release);
        warn(300, Duration::from_secs(20));
        assert!(next().is_empty());
        drop(observer);
        disk.join().unwrap();
    }

    #[test]
    fn budget_warnings_have_a_separate_cooldown_and_do_not_authorize_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let (log, disk) = history::start(
            History::default(),
            &paths(tmp.path()),
            HistoryView::default(),
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let observer = Observer::with_sender(Notifications::default(), log.clone(), move |n| {
            tx.send(n.record.event).unwrap();
            true
        })
        .unwrap();
        let mut warnings = observer.budget_warnings();
        let mut usage = nerocore_engine::budget::Usage {
            rule: "demo".into(),
            representative: ProcessIdentity {
                pid: 123,
                start_ticks: 12,
            },
            members: 1,
            rss_bytes: 4096,
            exceeded: true,
            warn: false,
        };
        warnings.check(
            Duration::ZERO,
            Level::High,
            std::slice::from_ref(&usage),
            &log,
        );
        usage.warn = true;
        for t in [1, 2, 3] {
            warnings.check(
                Duration::from_secs(t),
                Level::High,
                std::slice::from_ref(&usage),
                &log,
            );
        }
        let ack = observer.delivered.clone();
        drop(warnings);
        drop(observer);
        drop(log);
        disk.join().unwrap();
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            vec![Event::BudgetWarning {
                target: usage.representative
            }]
        );
        assert_eq!(ack.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    #[test]
    fn gradual_exhaustion_warns_before_critical_and_recovers_without_flooding() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        let view = HistoryView::default();
        let (log, disk) = history::start(History::default(), &paths, view.clone()).unwrap();
        let (sent, notifications) = mpsc::channel();
        let mut observer = Observer::with_sender(Notifications::default(), log, move |notice| {
            assert_eq!(notice.apps, ["PRIVATE_PROCESS_NAME: 1.0 GiB"]);
            sent.send(notice.record).unwrap();
            true
        })
        .unwrap();
        let mut predictor = Predictor::default();
        let mut classifier = Classifier::default();
        let shared = Shared::default();
        *shared.processes.lock().unwrap() = scanned(90, "PRIVATE_PROCESS_NAME");
        for t in 0..=80 {
            let available = if t <= 60 { 3200 - 50 * t } else { 4000 };
            let mut s = Sample {
                collected_at: Duration::from_secs(t),
                data: SystemMetrics {
                    physical_total_bytes: Metric::Value(8000 << 20),
                    available_bytes: Metric::Value(available << 20),
                    ..Default::default()
                },
            };
            let forecast = predictor.observe(&mut s, 92);
            let a = classifier.observe(
                &s,
                s.collected_at,
                Duration::from_secs(4),
                &Pressure::default(),
                forecast,
            );
            observer.observe(&s, &a, || Some(Fresh::new(&shared, s.collected_at)));
        }
        drop(observer);
        disk.join().unwrap();
        let notices: Vec<_> = notifications.into_iter().collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].level, Level::High);
        assert!(notices[0].available_bytes.unwrap() > 640 << 20);
        assert_eq!(classifier.level(), Level::Normal);
        let page = view.get().unwrap();
        assert!(page.events.iter().any(|e| e.level == Level::Critical));
        assert!(page.events.iter().any(|e| e.event == Event::FollowUp
            && e.before_bytes == notices[0].available_bytes
            && e.before_bytes != e.available_bytes));
        assert!(
            page.events
                .iter()
                .any(|e| e.event == Event::WarningDelivered)
        );
        for dir in [paths.history, paths.logs.join("audit")] {
            for entry in fs::read_dir(dir).unwrap() {
                let text = fs::read_to_string(entry.unwrap().path()).unwrap();
                assert!(!text.contains("PRIVATE_PROCESS_NAME") && !text.contains("executable"));
            }
        }
    }

    fn sample(seconds: u64, kills: Metric<u64>) -> SystemSnapshot {
        Sample {
            collected_at: Duration::from_secs(seconds),
            data: SystemMetrics {
                available_bytes: Metric::Value(900 << 20),
                oom_kills_total: kills,
                ..Default::default()
            },
        }
    }

    fn assessment(level: Level) -> Assessment {
        Assessment {
            level,
            confidence: nerocore_engine::pressure::Confidence::High,
            changed: false,
            reason: String::new(),
            suggestion: String::new(),
        }
    }

    fn kernel_counts(page: &nerocore_ipc::HistoryPage) -> Vec<u64> {
        page.events
            .iter()
            .filter_map(|r| match r.event {
                Event::KernelKills { count } => Some(count),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn kernel_kills_are_recorded_and_announced_within_limits() {
        for enabled in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let paths = paths(dir.path());
            let view = HistoryView::default();
            let (log, disk) = history::start(History::default(), &paths, view.clone()).unwrap();
            let (sent, notices) = mpsc::channel();
            let cfg = Notifications {
                enabled,
                cooldown_seconds: 120,
            };
            let mut observer = Observer::with_sender(cfg, log, move |n| {
                sent.send((n.record.event, n.message.clone())).unwrap();
                true
            })
            .unwrap();
            let delivered = observer.delivered.clone();
            assert_eq!(observer.kernel_kills(), (Metric::default(), None));
            let mut feed = |t, kills| {
                observer.observe(&sample(t, kills), &assessment(Level::Normal), || None);
                // Let the worker finish, so the queue is never the limit here.
                while Arc::strong_count(&observer.kernel.ticket) > 1 {
                    thread::sleep(Duration::from_millis(1));
                }
                observer.kernel_kills()
            };
            let v = Metric::Value;
            // Kills from before the start are only the starting point.
            assert_eq!(feed(0, v(5)), (v(0), None));
            assert_eq!(feed(2, v(5)).0, v(0));
            let (seen, last) = feed(4, v(6));
            assert_eq!(seen, v(1));
            assert!(last.is_some());
            // Within a minute they are added up, and nothing is announced.
            assert_eq!(feed(6, v(8)).0, v(3));
            assert_eq!(feed(8, Metric::Missing(Unavailable::Io)).0, v(3));
            assert_eq!(feed(30, v(9)).0, v(4));
            assert_eq!(feed(64, v(9)).0, v(4));
            // A lower total is a new starting point.
            assert_eq!(feed(66, v(1)).0, v(4));
            // The cooldown has passed.
            assert_eq!(feed(124, v(3)).0, v(6));
            // Not yet recorded when the daemon stops.
            assert_eq!(feed(126, v(10)).0, v(13));
            drop(observer);
            disk.join().unwrap();

            assert_eq!(kernel_counts(&view.get().unwrap()), [1, 3, 2, 7]);
            let notices: Vec<_> = notices.iter().collect();
            if enabled {
                let events: Vec<_> = notices.iter().map(|n| n.0).collect();
                assert_eq!(
                    events,
                    [
                        Event::KernelKills { count: 1 },
                        Event::KernelKills { count: 2 }
                    ]
                );
                assert_eq!(notices[1].1, Some(kernel_notice(2)));
            } else {
                assert!(notices.is_empty());
            }
            // Recovery waits for a delivered pressure warning. This is none.
            assert_eq!(delivered.load(std::sync::atomic::Ordering::Acquire), 0);
            let page = view.get().unwrap();
            assert!(!page.events.iter().any(|r| matches!(
                r.event,
                Event::WarningQueued
                    | Event::WarningDelivered
                    | Event::WarningFailed
                    | Event::FollowUp
            )));
            // Both files have it: the history and the always-on audit.
            for dir in [paths.history, paths.logs.join("audit")] {
                let text: String = fs::read_dir(dir)
                    .unwrap()
                    .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
                    .collect();
                assert_eq!(text.matches("KernelKills").count(), 4);
            }
        }
    }

    /// How often a notice about an earlier shortage is sent in an hour, if the
    /// notification service first answers at try number `works`.
    fn explained(enabled: bool, works: usize) -> Vec<(&'static str, String)> {
        let dir = tempfile::tempdir().unwrap();
        let view = HistoryView::default();
        let (log, disk) = history::start(History::default(), &paths(dir.path()), view).unwrap();
        let (sent, notices) = mpsc::channel();
        let cfg = Notifications {
            enabled,
            ..Default::default()
        };
        let tries = std::sync::atomic::AtomicUsize::new(0);
        let mut observer = Observer::with_sender(cfg, log, move |n| {
            sent.send(n.message.clone().unwrap()).unwrap();
            tries.fetch_add(1, Ordering::AcqRel) + 1 >= works
        })
        .unwrap();
        let delivered = observer.delivered.clone();
        observer.explain(("title", "text".into()));
        for t in 0..1800 {
            let s = sample(t * 2, Metric::default());
            observer.observe(&s, &assessment(Level::Normal), || None);
            while observer
                .earlier
                .as_ref()
                .is_some_and(|e| Arc::strong_count(&e.ticket) > 1)
            {
                thread::sleep(Duration::from_millis(1));
            }
        }
        assert_eq!(observer.earlier.is_some(), !enabled);
        drop(observer);
        disk.join().unwrap();
        // It does not count as a delivered pressure warning.
        assert_eq!(delivered.load(Ordering::Acquire), 0);
        notices.iter().collect()
    }

    #[test]
    fn an_earlier_shortage_is_announced_once() {
        assert_eq!(explained(true, 1), [("title", "text".to_owned())]);
        // The notification service starts later than the daemon.
        assert_eq!(explained(true, 3).len(), 3);
        // It never starts.
        assert_eq!(explained(true, usize::MAX).len(), usize::from(TRIES));
        assert!(explained(false, 1).is_empty());
    }

    #[test]
    fn a_kernel_notice_cannot_displace_a_pressure_warning() {
        let dir = tempfile::tempdir().unwrap();
        let view = HistoryView::default();
        let (log, disk) =
            history::start(History::default(), &paths(dir.path()), view.clone()).unwrap();
        let (started, entered) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let mut observer = Observer::with_sender(Notifications::default(), log, move |n| {
            started.send(n.message.is_some()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).is_ok()
        })
        .unwrap();
        // The first warning hangs in the notification service.
        observer.observe(
            &sample(0, Metric::Value(0)),
            &assessment(Level::High),
            || None,
        );
        let wait = || entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!wait());
        observer.explain(("title", String::new()));
        // Kernel kills keep coming, long after every cooldown.
        for t in 1..=100 {
            let s = sample(t * 1000, Metric::Value(t));
            observer.observe(&s, &assessment(Level::Normal), || None);
        }
        observer.observe(
            &sample(200_000, Metric::Value(100)),
            &assessment(Level::High),
            || None,
        );
        for _ in 0..5 {
            release.send(()).unwrap();
        }
        assert!(wait(), "one kernel notice");
        assert!(wait(), "one about an earlier shortage");
        assert!(!wait(), "then the second pressure warning");
        // The kills that did not fit are announced together afterwards.
        while Arc::strong_count(&observer.kernel.ticket) > 1 {
            thread::sleep(Duration::from_millis(1));
        }
        observer.observe(
            &sample(200_002, Metric::Value(100)),
            &assessment(Level::Normal),
            || None,
        );
        assert!(wait());
        drop(observer);
        disk.join().unwrap();
        let events = view.get().unwrap().events;
        assert!(!events.iter().any(|r| r.event == Event::WarningFailed));
    }

    #[test]
    fn blocked_delivery_and_failed_storage_cannot_block_sampling() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        fs::write(&paths.history, "unwritable directory").unwrap();
        let view = HistoryView::default();
        let (log, disk) = history::start(History::default(), &paths, view.clone()).unwrap();
        let (started, entered) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let mut observer = Observer::with_sender(Notifications::default(), log, move |_| {
            started.send(()).unwrap();
            let _ = gate.recv_timeout(Duration::from_secs(3));
            false
        })
        .unwrap();
        let a = Assessment {
            level: Level::High,
            confidence: nerocore_engine::pressure::Confidence::High,
            changed: false,
            reason: String::new(),
            suggestion: String::new(),
        };
        let mut s = Sample {
            collected_at: Duration::ZERO,
            data: SystemMetrics::default(),
        };
        observer.observe(&s, &a, || None);
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        for i in 1..=1000 {
            s.collected_at = Duration::from_secs(i);
            observer.observe(&s, &a, || None);
        }
        assert!(entered.try_recv().is_err());
        drop(release);
        drop(observer);
        disk.join().unwrap();
        let page = view.get().unwrap();
        assert!(page.persistence_error);
        assert!(page.events.iter().any(|r| r.event == Event::WarningFailed));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod desktop_tests {
    use super::*;
    use dbus::blocking::Connection;
    use std::{
        io::{BufRead, BufReader},
        os::{fd::BorrowedFd, unix::net::UnixStream},
        process::{Child, Command, Stdio},
    };

    struct PrivateBus(Child);
    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn a_copy_in_an_unusual_folder_shows_its_own_icon() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let daemon = folder.join("bin/nerocore-daemon");
        let share = folder.join("share");
        let usual = [std::path::PathBuf::from("/usr/share")];
        // A development build has no icon beside it.
        assert_eq!(icon(&daemon, &usual), APP);
        let icons = share.join("icons/hicolor/scalable/apps");
        std::fs::create_dir_all(&icons).unwrap();
        let file = icons.join(format!("{APP}.svg"));
        std::fs::write(&file, "").unwrap();
        assert_eq!(icon(&daemon, &usual), format!("file://{}", file.display()));
        // As with ~/.local, where desktops find it by name.
        assert_eq!(icon(&daemon, &[share]), APP);
        assert_eq!(icon(std::path::Path::new(""), &usual), APP);
    }

    #[test]
    fn desktop_requests_reach_only_a_private_bus() {
        let mut bus = PrivateBus(
            Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let address = BufReader::new(bus.0.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        let receiver = Connection::new_address(&address).unwrap();
        receiver
            .request_name("org.freedesktop.Notifications", false, false, true)
            .unwrap();
        let client = thread::spawn(move || {
            let mut desktop = Desktop::new(|| {
                let mut channel = dbus::channel::Channel::open_private(&address)?;
                channel.register()?;
                channel.set_watch_enabled(true);
                Ok(channel.into())
            });
            let notice = |level| Notice {
                record: Record {
                    unix_seconds: 0,
                    event: Event::Observation,
                    level,
                    before_bytes: None,
                    available_bytes: None,
                    utilization_bps: None,
                },
                fresh: None,
                apps: Vec::new(),
                message: None,
                ticket: None,
            };
            let mut first = notice(Level::Critical);
            first.apps = vec!["<b>hog</b> & co: 1.3 GiB".into()];
            desktop.send(&first).unwrap();
            desktop.send(&notice(Level::High)).unwrap();
            // As when the session ended and another one started.
            let fd = desktop.open.as_ref().unwrap().channel().watch().fd;
            // SAFETY: the connection keeps it open during this statement.
            let socket = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned();
            let socket = UnixStream::from(socket.unwrap());
            socket.shutdown(std::net::Shutdown::Both).unwrap();
            desktop.send(&notice(Level::High)).unwrap();
        });
        let mut senders = Vec::new();
        while senders.len() < 3 {
            let m = receiver
                .channel()
                .blocking_pop_message(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            if m.msg_type() != dbus::MessageType::MethodCall {
                continue;
            }
            assert_eq!(m.member().unwrap().to_string(), "Notify");
            let (app, _, icon, title, body, _, hints, _): (
                String,
                u32,
                String,
                String,
                String,
                Vec<String>,
                dbus::arg::PropMap,
                i32,
            ) = m.read_all().unwrap();
            assert_eq!((app.as_str(), icon.as_str()), ("NeroCore", APP));
            let entry: Option<&String> = dbus::arg::prop_cast(&hints, "desktop-entry");
            assert_eq!(entry.map(String::as_str), Some(APP));
            // It goes away by itself, also at Critical pressure.
            assert_eq!(dbus::arg::prop_cast(&hints, "urgency"), Some(&1u8));
            if senders.is_empty() {
                assert!(title.contains("Critical"));
                assert!(body.contains("Save work"));
                assert!(body.ends_with("\nbhog/b  co: 1.3 GiB"), "{body}");
            }
            senders.push(m.sender().unwrap().to_string());
            let answer = m.method_return().append1(1u32);
            receiver.channel().send(answer).unwrap();
            receiver.channel().flush();
        }
        client.join().unwrap();
        // GNOME would remove the first message if its sender were gone.
        assert_eq!(senders[0], senders[1]);
        assert_ne!(senders[1], senders[2]);
    }
}
