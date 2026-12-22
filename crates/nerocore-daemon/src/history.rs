//! Batched local event journal. The sampling thread only attempts bounded sends.
use nerocore_engine::config::History;
use nerocore_ipc::{Event, HistoryPage, Record};
use nerocore_platform::storage::Paths;
use std::{
    fs,
    io::{self, Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
const RECENT: usize = 256;
// Regular observations arrive at most once a minute. Keep transitions too,
// including incidents that start and end within the same minute.
const TIMELINE_CAP: usize = 4096;
const DAY: u64 = 86400;
const BATCH: usize = 64;
const FLUSH: Duration = Duration::from_secs(30);

pub fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Default, Clone)]
pub struct HistoryView {
    page: Arc<Mutex<HistoryPage>>,
    dropped: Arc<AtomicU64>,
}

impl HistoryView {
    pub fn get(&self) -> io::Result<HistoryPage> {
        let mut page = self
            .page
            .lock()
            .map_err(|_| io::Error::other("history worker unavailable"))?
            .clone();
        page.dropped = self.dropped.load(Ordering::Relaxed);
        Ok(page)
    }

    pub(crate) fn failed(&self) {
        if let Ok(mut page) = self.page.lock() {
            page.persistence_error = true;
        }
    }

    pub fn add(&self, event: Record) {
        if let Ok(mut page) = self.page.lock() {
            if page.enabled && matches!(event.event, Event::Observation | Event::Transition { .. })
            {
                while page.timeline.len() >= TIMELINE_CAP
                    || page
                        .timeline
                        .front()
                        .is_some_and(|r| event.unix_seconds.saturating_sub(r.unix_seconds) >= DAY)
                {
                    page.timeline.pop_front();
                }
                page.timeline.push_back(event);
            }
            if page.events.len() == RECENT {
                page.events.pop_front();
            }
            page.events.push_back(event);
        }
    }
}

fn audit(e: Event) -> bool {
    matches!(
        e,
        Event::BudgetWarning { .. }
            | Event::Guard { .. }
            | Event::KernelKills { .. }
            | Event::WarningQueued
            | Event::WarningDelivered
            | Event::WarningFailed
            | Event::FollowUp
    )
}

#[derive(Clone)]
pub struct Recorder {
    tx: SyncSender<Record>,
    dropped: Arc<AtomicU64>,
    enabled: bool,
}

impl Recorder {
    pub fn record(&self, event: Record) {
        if (self.enabled || audit(event.event)) && self.tx.try_send(event).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Append only to the current hourly segment. Rotate at whole-segment
/// boundaries so cleanup never needs to read the complete archive.
pub(crate) struct Journal {
    dir: PathBuf,
    cap: u64,
    retention: u64,
}

impl Journal {
    pub fn recovery(dir: PathBuf) -> Self {
        Self {
            dir,
            cap: 256 * 1024,
            retention: 30 * 86400,
        }
    }
    fn segments(&self, now: u64, additional: u64) -> io::Result<Vec<(u64, PathBuf, u64)>> {
        let mut dir = fs::DirBuilder::new();
        #[cfg(unix)]
        dir.mode(0o700);
        dir.recursive(true).create(&self.dir)?;
        if !fs::symlink_metadata(&self.dir)?.is_dir() {
            return Err(io::Error::other("invalid history directory"));
        }
        let mut segments = Vec::new();
        let mut bytes = additional;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(hour) = name
                .to_str()
                .and_then(|s| s.strip_prefix("events-"))
                .and_then(|s| s.strip_suffix(".jsonl"))
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            // Ignore future segments (clock skew or corrupt filenames) and
            // noncanonical aliases. At most one file per retained hour.
            if hour > now / 3600 || name != format!("events-{hour}.jsonl").as_str() {
                continue;
            }
            let size = entry.metadata()?.len();
            if now.saturating_sub(hour.saturating_mul(3600)) >= self.retention || size > self.cap {
                fs::remove_file(entry.path())?;
                continue;
            }
            bytes = bytes.saturating_add(size);
            segments.push((hour, entry.path(), size));
        }
        segments.sort_by_key(|s| s.0);
        let mut remove = 0;
        for (_, path, size) in &segments {
            if bytes <= self.cap {
                break;
            }
            fs::remove_file(path)?;
            bytes = bytes.saturating_sub(*size);
            remove += 1;
        }
        segments.drain(..remove);
        Ok(segments)
    }

    pub fn append(&self, now: u64, items: impl Iterator<Item = Record>) -> io::Result<()> {
        let mut data = Vec::new();
        for item in items {
            serde_json::to_writer(&mut data, &item)?;
            data.push(b'\n');
        }
        if data.len() as u64 > self.cap {
            return Err(io::Error::other("journal batch exceeds cap"));
        }
        self.segments(now, data.len() as u64)?;
        if data.is_empty() {
            return Ok(());
        }
        let path = self.dir.join(format!("events-{}.jsonl", now / 3600));
        if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
            return Err(io::Error::other("invalid journal segment"));
        }
        let mut file = fs::OpenOptions::new();
        #[cfg(unix)]
        file.mode(0o600);
        file.create(true).append(true).open(path)?.write_all(&data)
    }

    pub fn restore(&self, now: u64, view: &HistoryView) -> io::Result<()> {
        use std::io::{Seek, SeekFrom};
        let mut recent = Vec::new();
        let mut timeline = std::collections::VecDeque::new();
        let graphs = view.page.lock().is_ok_and(|p| p.enabled);
        for (hour, path, size) in self.segments(now, 0)?.into_iter().rev() {
            if recent.len() == RECENT && (!graphs || now / 3600 > hour.saturating_add(24)) {
                break;
            }
            let mut file = fs::File::open(path)?;
            file.seek(SeekFrom::Start(size.saturating_sub(256 * 1024)))?;
            let mut tail = Vec::new();
            file.take(256 * 1024).read_to_end(&mut tail)?;
            for line in tail.rsplit(|b| *b == b'\n') {
                if let Ok(event) = serde_json::from_slice::<Record>(line)
                    && event.unix_seconds <= now
                    && now - event.unix_seconds < self.retention
                {
                    if recent.len() < RECENT {
                        recent.push(event);
                    }
                    if graphs
                        && timeline.len() < TIMELINE_CAP
                        && now - event.unix_seconds < DAY
                        && matches!(event.event, Event::Observation | Event::Transition { .. })
                    {
                        timeline.push_front(event);
                    }
                }
            }
        }
        if let Ok(mut page) = view.page.lock() {
            page.timeline = timeline;
            page.events = recent.into_iter().rev().collect();
        }
        Ok(())
    }
}

struct Store {
    history: Option<Journal>,
    audit: Journal,
    view: HistoryView,
}

impl Store {
    fn flush(&self, now: u64, items: &[Record]) {
        if let Some(history) = &self.history {
            if let Ok(mut page) = self.view.page.lock() {
                page.events
                    .retain(|e| now.saturating_sub(e.unix_seconds) < history.retention);
            }
            if history.append(now, items.iter().copied()).is_err() {
                self.view.failed();
            }
        }
        if (self.audit.dir.exists() || items.iter().any(|r| audit(r.event)))
            && self
                .audit
                .append(now, items.iter().copied().filter(|r| audit(r.event)))
                .is_err()
        {
            self.view.failed();
        }
    }

    fn run(self, rx: Receiver<Record>) {
        if let Some(j) = &self.history
            && j.restore(timestamp(), &self.view).is_err()
        {
            self.view.failed();
        }
        let mut batch = Vec::with_capacity(BATCH);
        let mut deadline = Instant::now() + FLUSH;
        loop {
            let mut done = false;
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(record) => {
                    if self.history.is_some() {
                        self.view.add(record);
                    }
                    batch.push(record);
                }
                Err(RecvTimeoutError::Disconnected) => done = true,
                Err(RecvTimeoutError::Timeout) => (),
            }
            if done || batch.len() == BATCH || Instant::now() >= deadline {
                self.flush(timestamp(), &batch);
                batch.clear();
                if done {
                    break;
                }
                deadline = Instant::now() + FLUSH;
            }
        }
    }
}

pub fn start(
    cfg: History,
    paths: &Paths,
    view: HistoryView,
) -> io::Result<(Recorder, JoinHandle<()>)> {
    let (tx, rx) = mpsc::sync_channel(BATCH);
    let recorder = Recorder {
        tx,
        dropped: view.dropped.clone(),
        enabled: cfg.enabled,
    };
    if let Ok(mut page) = view.page.lock() {
        page.enabled = cfg.enabled;
    }
    let store = Store {
        history: cfg.enabled.then(|| Journal {
            dir: paths.history.clone(),
            cap: u64::from(cfg.max_storage_mb) * 1_048_576,
            retention: u64::from(cfg.retention_days) * 86400,
        }),
        audit: Journal {
            dir: paths.logs.join("audit"),
            cap: 256 * 1024,
            retention: 30 * 86400,
        },
        view,
    };
    let worker = thread::Builder::new()
        .name("history".into())
        .spawn(move || store.run(rx))?;
    Ok((recorder, worker))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nerocore_engine::pressure::Level;
    pub fn sample(time: u64, event: Event) -> Record {
        Record {
            unix_seconds: time,
            event,
            level: Level::High,
            before_bytes: None,
            available_bytes: Some(10),
            utilization_bps: Some(9000),
        }
    }
    #[test]
    fn queue_saturation_counts_drops_without_blocking() {
        let (tx, rx) = mpsc::sync_channel(1);
        let recorder = Recorder {
            tx,
            dropped: Default::default(),
            enabled: true,
        };
        for n in 0..1000 {
            recorder.record(sample(n, Event::Observation));
        }
        assert_eq!(recorder.dropped.load(Ordering::Relaxed), 999);
        assert_eq!(rx.try_recv().unwrap().unix_seconds, 0);
    }

    #[test]
    fn malformed_or_future_segments_do_not_extend_retention() {
        let temp = tempfile::tempdir().unwrap();
        let journal = Journal::recovery(temp.path().to_owned());
        for name in [
            "events-001.jsonl",
            "events-18446744073709551615.jsonl",
            "events-2.jsonl",
            "events-1.jsonl",
        ] {
            fs::write(temp.path().join(name), b"{}").unwrap();
        }
        let files = journal.segments(3601, 0).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, 1);
    }

    #[test]
    fn short_incidents_survive_recovery_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal {
            dir: dir.path().into(),
            cap: 10000,
            retention: DAY,
        };
        let high = sample(
            121,
            Event::Transition {
                from: Level::Normal,
            },
        );
        let recovered = Record {
            level: Level::Normal,
            ..sample(128, Event::Transition { from: Level::High })
        };
        let view = HistoryView::default();
        view.page.lock().unwrap().enabled = true;
        view.add(high);
        view.add(recovered);
        assert_eq!(view.get().unwrap().timeline, [high, recovered]);
        journal.append(130, [high, recovered].into_iter()).unwrap();
        let restored = HistoryView::default();
        restored.page.lock().unwrap().enabled = true;
        journal.restore(130, &restored).unwrap();
        assert_eq!(restored.get().unwrap().timeline, [high, recovered]);
        restored.add(sample(128 + DAY, Event::Observation));
        assert_eq!(restored.get().unwrap().timeline.len(), 1);
    }

    #[test]
    fn rotate_expire_restore_and_ignore_partial_tail() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = Journal {
            dir: dir.path().into(),
            cap: 10000,
            retention: 86400,
        };
        for hour in 1..=3 {
            j.append(
                hour * 3600,
                [sample(hour * 3600, Event::Observation)].into_iter(),
            )
            .unwrap();
        }
        let segments = j.segments(10800, 0).unwrap();
        assert_eq!(segments.len(), 3);
        j.cap = segments[1].2 + segments[2].2;
        assert_eq!(j.segments(10800, 0).unwrap().len(), 2);
        j.cap = 10000;
        fs::OpenOptions::new()
            .append(true)
            .open(&segments[2].1)
            .unwrap()
            .write_all(b"{broken")
            .unwrap();
        let view = HistoryView::default();
        j.restore(10800, &view).unwrap();
        let page = view.get().unwrap();
        assert_eq!(page.events.len(), 2);
        assert_eq!(page.events[0].unix_seconds, 7200);
        assert!(j.segments(10800 + 86400, 0).unwrap().is_empty());
    }
    #[test]
    fn disabled_history_keeps_independent_audit_and_failed_disk_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            history: dir.path().join("history"),
            logs: dir.path().join("logs"),
            incidents: PathBuf::new(),
            config: PathBuf::new(),
            runtime: PathBuf::new(),
        };
        let view = HistoryView::default();
        let (tx, worker) = start(
            History {
                enabled: false,
                ..History::default()
            },
            &paths,
            view.clone(),
        )
        .unwrap();
        tx.record(sample(timestamp(), Event::Observation));
        tx.record(sample(timestamp(), Event::WarningQueued));
        drop(tx);
        worker.join().unwrap();
        assert!(!paths.history.exists());
        assert!(view.get().unwrap().events.is_empty());
        assert!(paths.logs.join("audit").is_dir());
        fs::write(&paths.history, "cannot create directory here").unwrap();
        let (tx, worker) = start(History::default(), &paths, view.clone()).unwrap();
        for _ in 0..1000 {
            tx.record(sample(timestamp(), Event::Observation));
        }
        drop(tx);
        worker.join().unwrap();
        let page = view.get().unwrap();
        assert!(page.persistence_error);
        assert!(!page.events.is_empty() && page.events.len() <= RECENT);
    }
}
