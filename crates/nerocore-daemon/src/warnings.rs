//! Observation and warning only. There is no process-control interface.
use crate::{
    history::{Recorder, timestamp},
    monitor::Batch,
};
use nerocore_engine::{
    config::Notifications,
    metrics::Metric,
    pressure::{Assessment, Level},
    snapshot::SystemSnapshot,
};
use nerocore_ipc::{Event, Record};
use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::Duration,
};

struct Notice {
    record: Record,
    batch: Option<Arc<Batch>>,
    /// A freeze guard message. It is not a pressure warning.
    guard: Option<String>,
}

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
                batch: None,
                guard: Some(text),
            });
        }
    }
}

#[cfg(target_os = "linux")]
fn desktop(conn: &dbus::blocking::Connection, notice: &Notice) -> Result<(), dbus::Error> {
    use dbus::arg::PropMap;
    let level = notice.record.level;
    let (title, mut message) = match notice.record.event {
        _ if notice.guard.is_some() => (
            "NeroCore freeze guard".to_string(),
            notice.guard.clone().unwrap_or_default(),
        ),
        Event::BudgetWarning { target } => (
            "Application memory budget reached".into(),
            format!("Review the group containing PID {}.", target.pid),
        ),
        _ => (
            format!("{level:?} memory pressure"),
            level.suggestion().to_owned(),
        ),
    };
    if let Some(batch) = &notice.batch {
        for c in &batch.largest {
            // Treat process names as untrusted. Never pass notification markup through.
            let name: String = c
                .name
                .as_deref()
                .unwrap_or("unknown")
                .chars()
                .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '&'))
                .take(40)
                .collect();
            message.push_str(&format!(
                "\n{name} (PID {}) · {} MiB",
                c.identity.pid,
                c.resident_bytes >> 20
            ));
        }
    }
    let proxy = conn.with_proxy(
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        Duration::from_secs(2),
    );
    let _: (u32,) = proxy.method_call(
        "org.freedesktop.Notifications",
        "Notify",
        (
            "NeroCore",
            0u32,
            "",
            title,
            message,
            Vec::<String>::new(),
            PropMap::new(),
            -1i32,
        ),
    )?;
    Ok(())
}

fn deliver(
    rx: Receiver<Notice>,
    log: Recorder,
    delivered: Arc<std::sync::atomic::AtomicU64>,
    send: impl Fn(&Notice) -> bool,
) {
    while let Ok(n) = rx.recv() {
        // Guard messages are already in the audit and never count as a
        // delivered pressure warning.
        if n.guard.is_some() {
            send(&n);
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
                    batch: None,
                    guard: None,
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
        Self::with_sender(cfg, log, |notice| {
            #[cfg(not(target_os = "linux"))]
            {
                let body = match notice.record.event {
                    _ if notice.guard.is_some() => notice.guard.clone().unwrap_or_default(),
                    Event::BudgetWarning { target } => format!(
                        "Memory budget reached for the group containing PID {}",
                        target.pid
                    ),
                    _ => format!(
                        "{:?} memory pressure. {}{}",
                        notice.record.level,
                        notice.record.level.suggestion(),
                        notice.batch.as_ref().map_or(String::new(), |b| b
                            .largest
                            .iter()
                            .take(3)
                            .map(|r| format!(
                                "\nPID {} · {} MiB",
                                r.identity.pid,
                                r.resident_bytes >> 20
                            ))
                            .collect())
                    ),
                };
                native_notice(&body)
            }
            #[cfg(target_os = "linux")]
            dbus::blocking::Connection::new_session()
                .and_then(|conn| desktop(&conn, notice))
                .is_ok()
        })
    }

    fn with_sender(
        cfg: Notifications,
        log: Recorder,
        send: impl Fn(&Notice) -> bool + Send + 'static,
    ) -> std::io::Result<Self> {
        let delivered = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tx = if cfg.enabled {
            let ack = delivered.clone();
            let (tx, rx) = mpsc::sync_channel(1);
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
        })
    }

    pub fn observe(
        &mut self,
        s: &SystemSnapshot,
        a: &Assessment,
        batch: impl FnOnce() -> Option<Arc<Batch>>,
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
                batch: batch(),
                guard: None,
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
        metrics::Sample,
        prediction::{Contributor, Predictor},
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
            runtime: dir.join("run"),
        }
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
            sent.send(notice.record).unwrap();
            true
        })
        .unwrap();
        let mut predictor = Predictor::default();
        let mut classifier = Classifier::default();
        let mut batch = Batch::default();
        batch.largest.push(Contributor {
            identity: ProcessIdentity {
                pid: 1,
                start_ticks: 2,
            },
            resident_bytes: 1 << 30,
            growth_bytes_per_second: None,
            name: Some("PRIVATE_PROCESS_NAME".into()),
        });
        let batch = Arc::new(batch);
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
            observer.observe(&s, &a, || Some(batch.clone()));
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
    fn desktop_request_reaches_only_a_private_bus() {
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
            let conn = Connection::new_address(&address).unwrap();
            desktop(
                &conn,
                &Notice {
                    record: Record {
                        unix_seconds: 0,
                        event: Event::Observation,
                        level: Level::Critical,
                        before_bytes: None,
                        available_bytes: None,
                        utilization_bps: None,
                    },
                    batch: None,
                    guard: None,
                },
            )
            .unwrap();
        });
        let channel = receiver.channel();
        loop {
            let m = channel
                .blocking_pop_message(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            if m.msg_type() != dbus::MessageType::MethodCall {
                continue;
            }
            assert_eq!(m.member().unwrap().to_string(), "Notify");
            let (app, _, _, title, body, _, _, _): (
                String,
                u32,
                String,
                String,
                String,
                Vec<String>,
                dbus::arg::PropMap,
                i32,
            ) = m.read_all().unwrap();
            assert_eq!(app, "NeroCore");
            assert!(title.contains("Critical"));
            assert!(body.contains("Save work"));
            channel.send(m.method_return().append1(1u32)).unwrap();
            channel.flush();
            break;
        }
        client.join().unwrap();
    }
}
