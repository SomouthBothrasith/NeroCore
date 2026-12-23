//! Writes down what happens during a memory shortage. The format, limits and
//! failure cases are described in docs/architecture.md. The sampler only offers
//! entries to a bounded queue. All disk work is done by one thread that nothing
//! waits for.
use crate::{history::timestamp, monitor::Batch};
use nerocore_engine::{
    incident_report::{notice, unfinished},
    incidents::{
        self as format, Acted, Actor, Cause, End, Figures, How, Journal, KernelKills, Known, Line,
        Outcome, Reporter, Start, Tracker,
    },
    killers::KillCounter,
    metrics::{Metric, Unavailable},
    pressure::Level,
    rules::Action,
    snapshot::SystemSnapshot,
};
use nerocore_ipc::{Event, Record};
use nerocore_platform::{
    storage::{
        self, IncidentFile, MAX_INCIDENT as MAX_FILE, MAX_INCIDENTS as MAX_FILES, incident_path,
        parse_incident as parse, read_incident_file as read,
    },
    utc_offset,
};
use serde_json::Value;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// About five minutes of entries.
const QUEUE: usize = 64;
const INTERVAL: Duration = Duration::from_secs(5);
/// Pressure must stay below High for this long, so that a shortage that comes
/// and goes is one record.
const CALM: Duration = Duration::from_secs(60);
/// Kills and guard actions shortly before a record starts belong to it.
const BEFORE: Duration = Duration::from_secs(60);
/// The shortest time between two entries made early because of kernel kills.
const KILLS: Duration = Duration::from_secs(60);
/// Kills and actions waiting to be written.
const MAX_BACKLOG: usize = 64;

const MAX_TOTAL: u64 = 5 * 1024 * 1024;
const MAX_AGE: u64 = 30 * 86400;
const MAX_MESSAGES: usize = 32;
/// How often expired records are looked for.
const CLEAN: Duration = Duration::from_secs(3600);
/// How soon a failed write of an important line is tried again.
const RETRY: Duration = Duration::from_secs(10);
const STATE: &str = "state.json";

fn known(value: Metric<u64>) -> Option<u64> {
    match value {
        Metric::Value(n) => Some(n),
        Metric::Missing(_) => None,
    }
}

/// What other threads leave for the recorder. Its locks are never held during
/// disk work, and the sampler only tries them.
#[derive(Default)]
pub struct Inbox {
    enabled: AtomicBool,
    actions: Mutex<Vec<Acted>>,
    tracker: Mutex<Tracker>,
    /// The notification about a record that the last daemon did not finish.
    unfinished: Mutex<Option<Notice>>,
}

/// Title and text.
pub type Notice = (&'static str, String);

impl Inbox {
    /// Applies from the next sample on.
    pub fn enable(&self, on: bool) {
        self.enabled.store(on, Ordering::Release);
    }

    fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// What to tell the user about an unfinished record. Each record is told
    /// once, because it is judged once.
    pub fn take_unfinished(&self) -> Option<Notice> {
        self.unfinished.try_lock().ok()?.take()
    }

    /// The app figures of a scan that just finished, if they are wanted.
    pub fn figures(&self, batch: &Batch) -> Option<Arc<Figures>> {
        let mut tracker = self.tracker.lock().ok()?;
        if !self.enabled() {
            tracker.clear();
            return None;
        }
        Some(Arc::new(tracker.scan(
            batch.at?,
            timestamp(),
            &batch.apps,
            &batch.rows,
            batch.error,
            batch.truncated,
        )))
    }

    /// Note what the freeze guard or recovery did to a process of the last
    /// scan. Previews and refused steps are not actions.
    pub fn acted(&self, record: &Record, batch: impl FnOnce() -> Option<Arc<Batch>>) {
        use nerocore_ipc::Outcome as Result;
        if !self.enabled() {
            return;
        }
        let (by, target, action, outcome, processes) = match record.event {
            Event::Guard {
                target,
                kill,
                outcome,
                processes,
            } => {
                let outcome = match outcome {
                    Result::Succeeded => Outcome::Ended,
                    Result::Rechecked => Outcome::Requested,
                    Result::Failed => Outcome::Failed,
                    _ => return,
                };
                let action = if kill {
                    Action::Terminate
                } else {
                    Action::Close
                };
                (Actor::Guard, target, action, outcome, processes)
            }
            Event::Recovery {
                target,
                action: Some(action),
                outcome,
            } => {
                let outcome = match outcome {
                    Result::Succeeded => Outcome::Requested,
                    Result::Failed => Outcome::Failed,
                    _ => return,
                };
                (Actor::Recovery, target, action, outcome, 1)
            }
            _ => return,
        };
        let name = batch().and_then(|b| {
            let row = b.rows.iter().find(|r| r.data.identity() == Ok(target))?;
            let app = match row.data.app {
                Metric::Value(n) => b.apps.apps.get(n as usize).map(|a| &a.name),
                Metric::Missing(_) => None,
            };
            [app, Some(&row.data.name)]
                .into_iter()
                .flatten()
                .find_map(|name| match name {
                    Metric::Value(n) => format::display_name(n),
                    Metric::Missing(_) => None,
                })
        });
        if let Ok(mut actions) = self.actions.lock()
            && actions.len() < MAX_BACKLOG
        {
            actions.push(Acted {
                unix_seconds: record.unix_seconds,
                by,
                name,
                action,
                outcome,
                processes,
            });
        }
    }
}

enum Message {
    /// Lines of one entry. `Start` opens a record and `End` closes it.
    Lines(Vec<Line>),
    /// The kernel's total of kills. The first one also completes what the last
    /// daemon left behind.
    Total(Option<u64>),
    Off,
    /// Answered when everything before it was handled.
    #[cfg(test)]
    Settle(mpsc::Sender<()>),
}

/// The record being made, as the sampler sees it.
struct Open {
    last: Duration,
    kills: Option<Duration>,
    level: Level,
    calm: Option<Duration>,
    figures: Option<Arc<Figures>>,
}

/// The sampler's side. Nothing here waits.
pub struct Recorder {
    tx: SyncSender<Message>,
    inbox: Arc<Inbox>,
    lost: Arc<AtomicU64>,
    stopping: Arc<AtomicBool>,
    on: Option<bool>,
    counter: KillCounter,
    total: Option<(Duration, Option<u64>)>,
    backlog: Vec<(Duration, Line)>,
    open: Option<Open>,
}

impl Recorder {
    fn collect(&mut self, at: Duration, new_kills: u64) {
        if new_kills > 0 {
            let last = self.backlog.iter_mut().rev().find_map(|(_, l)| match l {
                Line::KernelKills(k) => Some(k),
                _ => None,
            });
            if let Some(last) = last {
                last.count = last.count.saturating_add(new_kills);
            } else {
                let kills = KernelKills {
                    unix_seconds: timestamp(),
                    count: new_kills,
                    while_down: false,
                };
                self.backlog.push((at, Line::KernelKills(kills)));
            }
        }
        if let Ok(mut actions) = self.inbox.actions.try_lock() {
            for acted in actions.drain(..) {
                self.backlog.push((at, Line::Action(acted)));
            }
        }
        if self.open.is_none() {
            self.backlog
                .retain(|(t, _)| at.saturating_sub(*t) <= BEFORE);
        }
        let excess = self.backlog.len().saturating_sub(MAX_BACKLOG);
        self.backlog.drain(..excess);
    }

    /// Take in one sample. `confirmed` means High pressure or above with
    /// sufficient confidence.
    pub fn observe(
        &mut self,
        s: &SystemSnapshot,
        level: Level,
        confirmed: bool,
        figures: impl FnOnce() -> Option<Arc<Figures>>,
    ) {
        let enabled = self.inbox.enabled();
        if self.on != Some(enabled) {
            if !enabled {
                if self.tx.try_send(Message::Off).is_err() {
                    return;
                }
                if let Ok(mut actions) = self.inbox.actions.try_lock() {
                    actions.clear();
                }
                self.backlog.clear();
                self.open = None;
                self.counter = KillCounter::default();
                self.total = None;
            }
            self.on = Some(enabled);
        }
        if !enabled {
            return;
        }
        let at = s.collected_at;
        let new_kills = self.counter.observe(s.data.oom_kills_total);
        self.collect(at, new_kills);
        self.record(at, s, level, confirmed, figures);

        let total = known(s.data.oom_kills_total);
        if self.total.is_none_or(|(t, old)| {
            total.is_some() && old != total && at.saturating_sub(t) >= INTERVAL
        }) && self.tx.try_send(Message::Total(total)).is_ok()
        {
            self.total = Some((at, total));
        }
    }

    fn record(
        &mut self,
        at: Duration,
        s: &SystemSnapshot,
        level: Level,
        confirmed: bool,
        figures: impl FnOnce() -> Option<Arc<Figures>>,
    ) {
        let unix_seconds = timestamp();
        let mut lines = Vec::new();
        let mut ending = false;
        let has = |f: fn(&Line) -> bool| self.backlog.iter().any(|(_, l)| f(l));
        let acted = has(|l| matches!(l, Line::Action(_)));
        let kills = has(|l| matches!(l, Line::KernelKills(_)));
        if let Some(open) = &mut self.open {
            open.calm = (level < Level::High).then(|| open.calm.unwrap_or(at));
            ending = open.calm.is_some_and(|t| at.saturating_sub(t) >= CALM);
            let due = at.saturating_sub(open.last) >= INTERVAL
                || level > open.level
                || acted
                || kills && open.kills.is_none_or(|t| at.saturating_sub(t) >= KILLS);
            if !due && !ending {
                return;
            }
        } else {
            let guard = has(
                |l| matches!(l, Line::Action(a) if a.by == Actor::Guard && a.outcome != Outcome::Failed),
            );
            if !confirmed && !guard {
                return;
            }
            lines.push(Line::Start(Start {
                format: format::FORMAT,
                unix_seconds,
                cause: if confirmed {
                    Cause::Pressure
                } else {
                    Cause::Guard
                },
                boot_id: None,
                daemon: env!("CARGO_PKG_VERSION").into(),
                total_bytes: s.data.physical_total_bytes,
                swap_total_bytes: s.data.swap_total_bytes,
            }));
        }
        let starting = self.open.is_none();
        lines.push(Line::Sample(format::Sample {
            unix_seconds,
            level,
            available_bytes: s.data.available_bytes,
            swap_used_bytes: s.data.swap_used_bytes,
            shared_bytes: s.data.shared_bytes,
        }));
        let old = self.open.as_ref().and_then(|o| o.figures.clone());
        let latest = figures().or_else(|| old.clone());
        if let Some(new) = &latest
            && old.is_none_or(|old| !Arc::ptr_eq(&old, new))
        {
            lines.push(Line::Apps((**new).clone()));
        }
        lines.extend(self.backlog.iter().map(|(_, l)| l.clone()));
        if ending {
            lines.push(Line::End(End {
                unix_seconds,
                how: How::Recovered,
            }));
        }
        if self.tx.try_send(Message::Lines(lines)).is_ok() {
            self.backlog.clear();
            self.open = (!ending).then(|| {
                let old = self.open.take();
                Open {
                    last: at,
                    kills: if kills {
                        Some(at)
                    } else {
                        old.as_ref().and_then(|o| o.kills)
                    },
                    level,
                    calm: old
                        .and_then(|o| o.calm)
                        .or((level < Level::High).then_some(at)),
                    figures: latest,
                }
            });
        } else if !starting {
            // Kills, actions and the app figures are offered again.
            self.lost.fetch_add(1, Ordering::Relaxed);
            if let Some(open) = &mut self.open {
                open.last = at;
                open.level = level;
            }
        }
    }

    /// The daemon stops normally. The writer closes an open record.
    pub fn finish(mut self) {
        self.collect(Duration::ZERO, 0);
        if self.open.is_some() && !self.backlog.is_empty() {
            let lines = self.backlog.drain(..).map(|(_, l)| l).collect();
            let _ = self.tx.try_send(Message::Lines(lines));
        }
        self.stopping.store(true, Ordering::Release);
    }
}

/// Make a record smaller. The first line and the last quarter stay. Of the
/// rest, every second sample and every second list of apps goes, or every
/// second line of any kind.
fn thin(data: &[u8], any: bool) -> Vec<u8> {
    let lines: Vec<&[u8]> = data
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    let mut out = Vec::with_capacity(data.len());
    let mut seen = [0usize; 3];
    for (i, line) in lines.iter().enumerate() {
        let kind = if any {
            Some(2)
        } else if line.starts_with(br#"{"sample""#) {
            Some(0)
        } else if line.starts_with(br#"{"apps""#) {
            Some(1)
        } else {
            None
        };
        if let Some(kind) = kind.filter(|_| i > 0 && i < lines.len() / 4 * 3) {
            seen[kind] += 1;
            if seen[kind] % 2 == 0 {
                continue;
            }
        }
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out
}

/// Append and wait until the disk has it. Never creates a file, so a record
/// that the user deleted stays deleted.
fn append(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new().append(true).open(path)?;
    file.write_all(data)?;
    file.sync_data()
}

fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir)?;
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::other("invalid incident directory"));
    }
    Ok(())
}

/// Create an empty record. Its number is the start time, or the next free one.
fn create(dir: &Path, id: u64) -> io::Result<PathBuf> {
    private_dir(dir)?;
    for id in id..id.saturating_add(MAX_FILES as u64 * 2) {
        let path = incident_path(dir, id);
        let mut file = fs::OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
        match file.write(true).create_new(true).open(&path) {
            Ok(_) => {
                // The name must survive a hard reset, too.
                #[cfg(unix)]
                fs::File::open(dir)?.sync_all()?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Delete what is too old or too much, leaving room for one new record.
fn clean(dir: &Path, now: u64, keep: Option<&Path>) -> io::Result<()> {
    let mut files: Vec<IncidentFile> = Vec::new();
    for file in storage::incidents(dir)? {
        if keep == Some(file.path.as_path()) {
            continue;
        }
        if now.saturating_sub(file.id) >= MAX_AGE {
            fs::remove_file(file.path)?;
        } else {
            files.push(file);
        }
    }
    // A wrong clock can leave records from the future. They go first, or they
    // would push out every new one.
    files.sort_by_key(|f| (f.id <= now.saturating_add(86400), f.id));
    let mut bytes: u64 = files.iter().map(|f| f.bytes).sum();
    let mut count = files.len();
    for file in files {
        if count < MAX_FILES && bytes <= MAX_TOTAL - MAX_FILE {
            break;
        }
        fs::remove_file(file.path)?;
        count -= 1;
        bytes = bytes.saturating_sub(file.bytes);
    }
    Ok(())
}

/// Read `journalctl` output. Only the fields of [`format::Message`] are kept.
fn messages(data: &[u8], name_of: impl Fn(&str) -> Option<String>) -> Vec<format::Message> {
    let mut found: Vec<_> = data
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter_map(|v| {
            let micros: u64 = v.get("__REALTIME_TIMESTAMP")?.as_str()?.parse().ok()?;
            // Text with unusual characters is a list of bytes.
            let text = match v.get("MESSAGE")? {
                Value::String(s) => s.clone(),
                Value::Array(bytes) => {
                    let bytes: Option<Vec<u8>> = bytes
                        .iter()
                        .map(|b| u8::try_from(b.as_u64()?).ok())
                        .collect();
                    String::from_utf8_lossy(&bytes?).into_owned()
                }
                _ => return None,
            };
            let kernel = v.get("_TRANSPORT").and_then(Value::as_str) == Some("kernel");
            let (by, (name, limit)) = if kernel {
                (Reporter::Kernel, format::kernel_message(&text)?)
            } else {
                let group = format::oomd_message(&text)?;
                (Reporter::SystemdOomd, (name_of(group), false))
            };
            Some(format::Message {
                unix_seconds: micros / 1_000_000,
                by,
                name,
                limit,
            })
        })
        .collect();
    found.sort_by_key(|m| m.unix_seconds);
    let excess = found.len().saturating_sub(MAX_MESSAGES);
    found.drain(..excess);
    found
}

type Append = Box<dyn FnMut(&Path, &[u8]) -> io::Result<()> + Send>;
/// Kill messages of one boot between two Unix times.
type Search = Box<dyn FnMut(&str, u64, u64) -> Result<Vec<u8>, Unavailable> + Send>;

/// The system functions the writer needs, replaced in tests.
struct Host {
    boot_id: Option<String>,
    append: Append,
    journal: Search,
}

impl Host {
    #[cfg(target_os = "linux")]
    fn native(stop: Arc<AtomicBool>) -> Self {
        use nerocore_platform::native::journal;
        Self {
            boot_id: journal::boot_id(),
            append: Box::new(append),
            journal: Box::new(move |boot, since, until| {
                journal::kill_messages(boot, since, until, &|| stop.load(Ordering::Acquire))
            }),
        }
    }
    #[cfg(not(target_os = "linux"))]
    fn native(_: Arc<AtomicBool>) -> Self {
        Self {
            boot_id: None,
            append: Box::new(append),
            journal: Box::new(|_, _, _| Err(Unavailable::Unsupported)),
        }
    }
}

/// A record on the disk, or about to be.
#[derive(Default)]
struct Entry {
    /// `None` until the file was created.
    path: Option<PathBuf>,
    boot_id: Option<String>,
    started: u64,
    bytes: u64,
    /// The last write may have stopped in the middle of a line.
    torn: bool,
    /// The user deleted it.
    gone: bool,
    ended: Option<How>,
    pending: Vec<Line>,
}

struct Writer {
    dir: PathBuf,
    host: Host,
    inbox: Arc<Inbox>,
    lost: Arc<AtomicU64>,
    stopping: Arc<AtomicBool>,
    entry: Option<Entry>,
    /// A record the last daemon did not finish. It has its verdict, but may
    /// still get kills and messages.
    unfinished: Option<Entry>,
    /// The kernel's total in the file, and the last one seen.
    saved: Option<Known>,
    known: Option<Known>,
    /// The first total since recording was turned on is still to come.
    fresh: bool,
    /// A failure was already reported.
    failed: bool,
}

impl Writer {
    fn report<T>(&mut self, result: io::Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(e) => {
                if !std::mem::replace(&mut self.failed, true) {
                    eprintln!("incident recording: {e}");
                }
                None
            }
        }
    }

    fn try_flush(&mut self, entry: &mut Entry) -> io::Result<()> {
        let path = match &entry.path {
            Some(path) => path.clone(),
            None => {
                clean(&self.dir, timestamp(), None)?;
                let path = create(&self.dir, entry.started)?;
                entry.path.insert(path).clone()
            }
        };
        let mut data = Vec::new();
        if entry.torn {
            data.push(b'\n');
        }
        let lost = self.lost.load(Ordering::Relaxed);
        let mut gap = (lost > 0).then_some(Line::Lost { entries: lost });
        for line in &entry.pending {
            if !matches!(line, Line::Start(_))
                && let Some(gap) = gap.take()
            {
                serde_json::to_writer(&mut data, &gap)?;
                data.push(b'\n');
            }
            serde_json::to_writer(&mut data, line)?;
            data.push(b'\n');
        }
        if entry.bytes + data.len() as u64 > MAX_FILE {
            let old = read(&path)?;
            let mut small = thin(&old, false);
            if small.len() as u64 > MAX_FILE / 4 * 3 {
                small = thin(&small, true);
            }
            // Not if the user deleted it a moment ago.
            fs::metadata(&path)?;
            storage::atomic_write(&path, |f| f.write_all(&small))?;
            entry.bytes = small.len() as u64;
        }
        (self.host.append)(&path, &data)?;
        entry.bytes += data.len() as u64;
        entry.torn = false;
        entry.pending.clear();
        if gap.is_none() {
            self.lost.fetch_sub(lost, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Write the waiting lines. Returns whether nothing is left to write.
    fn flush(&mut self, entry: &mut Entry) -> bool {
        if entry.gone || entry.pending.is_empty() {
            entry.pending.clear();
            return true;
        }
        let existed = entry.path.is_some();
        match self.try_flush(entry) {
            Ok(()) => {
                self.failed = false;
                true
            }
            Err(e) if existed && e.kind() == io::ErrorKind::NotFound => {
                entry.gone = true;
                entry.pending.clear();
                true
            }
            Err(e) => {
                entry.torn = entry.path.is_some();
                let samples = entry
                    .pending
                    .iter()
                    .filter(|l| matches!(l, Line::Sample(_)))
                    .count();
                self.lost.fetch_add(samples as u64, Ordering::Relaxed);
                entry
                    .pending
                    .retain(|l| !matches!(l, Line::Sample(_) | Line::Apps(_)));
                // Keep the start, which is the first line, and the latest.
                while entry.pending.len() > MAX_BACKLOG {
                    entry.pending.remove(1);
                }
                self.report::<()>(Err(e));
                false
            }
        }
    }

    /// Search the journal and add what it says to a record that has ended.
    fn explain(&mut self, entry: &mut Entry, since: u64, search: bool) {
        if entry.gone {
            return;
        }
        let answer = match &entry.boot_id {
            _ if !search => Err(Unavailable::NotCollected),
            None => Err(Unavailable::Unsupported),
            Some(boot) => (self.host.journal)(boot, since, timestamp()),
        };
        let error = match answer {
            Ok(data) => {
                let found = messages(&data, |group| {
                    self.inbox.tracker.lock().ok()?.name_of(group)
                });
                entry.pending.extend(found.into_iter().map(Line::Message));
                None
            }
            Err(e) => Some(e),
        };
        entry.pending.push(Line::Journal(Journal { error }));
        self.flush(entry);
    }

    /// Write what is waiting. A record that has its end is then complete.
    fn advance(&mut self) {
        let Some(mut entry) = self.entry.take() else {
            return;
        };
        if !self.flush(&mut entry) {
            self.entry = Some(entry);
        } else if let Some(how) = entry.ended {
            let since = entry.started.saturating_sub(BEFORE.as_secs());
            self.explain(&mut entry, since, how == How::Recovered);
        } else {
            self.entry = Some(entry);
        }
    }

    fn lines(&mut self, mut lines: Vec<Line>) {
        if let Some(Line::Start(start)) = lines.first_mut() {
            start.boot_id.clone_from(&self.host.boot_id);
            // The last record could not be finished in time.
            self.advance();
            self.entry = Some(Entry {
                started: start.unix_seconds,
                boot_id: self.host.boot_id.clone(),
                ..Default::default()
            });
        }
        let Some(entry) = &mut self.entry else {
            return;
        };
        if let Some(Line::End(end)) = lines.last() {
            entry.ended = Some(end.how);
        }
        entry.pending.extend(lines);
        self.advance();
    }

    fn close(&mut self, how: How) {
        if self.entry.as_ref().is_some_and(|e| e.ended.is_none()) {
            self.lines(vec![Line::End(End {
                unix_seconds: timestamp(),
                how,
            })]);
        }
    }

    /// Give every record without an end its verdict, once.
    fn judge(&mut self) -> io::Result<()> {
        for file in storage::incidents(&self.dir)? {
            let data = read(&file.path)?;
            let lines = parse(&data);
            if lines.is_empty() {
                fs::remove_file(&file.path)?;
                continue;
            }
            let Some(how) = format::judge(&lines, self.host.boot_id.as_deref()) else {
                continue;
            };
            let boot_id = lines.iter().find_map(|l| match l {
                Line::Start(s) => s.boot_id.clone(),
                _ => None,
            });
            let mut entry = Entry {
                path: Some(file.path),
                boot_id,
                started: file.id,
                bytes: file.bytes,
                torn: data.last() != Some(&b'\n'),
                pending: vec![Line::End(End {
                    unix_seconds: timestamp(),
                    how,
                })],
                ..Default::default()
            };
            if self.flush(&mut entry) {
                // If the verdict cannot be saved, the next start tells it.
                if unfinished(how)
                    && !entry.gone
                    && let Ok(mut slot) = self.inbox.unfinished.lock()
                {
                    *slot = Some(notice(file.id, how, &utc_offset));
                }
                self.unfinished = Some(entry);
            }
        }
        Ok(())
    }

    /// The first total since the start: find kills that nobody counted, and
    /// complete the unfinished record.
    fn resume(&mut self, total: Option<u64>) {
        let boot = self.host.boot_id.clone();
        let saved = read(&self.dir.join(STATE))
            .ok()
            .and_then(|d| serde_json::from_slice::<Known>(&d).ok())
            .filter(|s| s.boot_id.is_some() && boot.is_some());
        let missed = match (&saved, total) {
            (Some(s), Some(total)) if s.boot_id == boot => total.saturating_sub(s.kills_total),
            // The counter starts at zero with each boot.
            (Some(_), Some(total)) => total,
            _ => 0,
        };
        let now = timestamp();
        let kills = Line::KernelKills(KernelKills {
            unix_seconds: now,
            count: missed,
            while_down: true,
        });
        let mut noted = missed == 0;
        if let Some(mut entry) = self.unfinished.take() {
            if !noted && entry.boot_id == boot {
                entry.pending.push(kills.clone());
                noted = true;
            }
            let since = entry.started.saturating_sub(BEFORE.as_secs());
            self.explain(&mut entry, since, true);
        }
        if !noted {
            let mut entry = Entry {
                started: now,
                boot_id: boot.clone(),
                ..Default::default()
            };
            entry.pending = vec![
                Line::Start(Start {
                    format: format::FORMAT,
                    unix_seconds: now,
                    cause: Cause::MissedKills,
                    boot_id: boot,
                    daemon: env!("CARGO_PKG_VERSION").into(),
                    total_bytes: Metric::default(),
                    swap_total_bytes: Metric::default(),
                }),
                kills,
                Line::End(End {
                    unix_seconds: now,
                    how: How::NotWatched,
                }),
            ];
            if self.flush(&mut entry) {
                let since = saved.as_ref().map_or(now, |s| s.unix_seconds);
                self.explain(&mut entry, since, true);
            }
        }
        self.saved = saved;
    }

    fn total(&mut self, total: Option<u64>) {
        if std::mem::replace(&mut self.fresh, false) {
            self.resume(total);
        }
        let Some(kills_total) = total else {
            return;
        };
        self.known = Some(Known {
            boot_id: self.host.boot_id.clone(),
            kills_total,
            unix_seconds: timestamp(),
        });
        self.save_total();
    }

    /// Whether the last total still has to be written.
    fn unsaved(&self) -> bool {
        let key = |k: &Known| (k.boot_id.clone(), k.kills_total);
        self.known.is_some() && self.known.as_ref().map(key) != self.saved.as_ref().map(key)
    }

    fn save_total(&mut self) {
        let Some(known) = self.known.clone().filter(|_| self.unsaved()) else {
            return;
        };
        let result = private_dir(&self.dir).and_then(|()| {
            let data = serde_json::to_vec(&known)?;
            storage::atomic_write(&self.dir.join(STATE), |f| f.write_all(&data))
        });
        if self.report(result).is_some() {
            self.saved = Some(known);
        }
    }

    fn retry(&mut self) {
        self.advance();
        self.save_total();
    }

    fn off(&mut self) {
        self.close(How::RecordingOff);
        self.unfinished = None;
        self.fresh = true;
        self.saved = None;
        self.known = None;
        match fs::remove_file(self.dir.join(STATE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                self.report::<()>(Err(e));
            }
            _ => {}
        }
    }

    fn clean(&mut self) {
        let keep = self.entry.as_ref().and_then(|e| e.path.clone());
        let result = clean(&self.dir, timestamp(), keep.as_deref());
        self.report(result);
    }

    fn run(mut self, rx: &Receiver<Message>) {
        if self.dir.exists() {
            let copies = storage::delete_copies(&self.dir);
            self.report(copies);
            self.clean();
            let judged = self.judge();
            self.report(judged);
        }
        let mut cleaned = Instant::now();
        loop {
            let waiting =
                self.unsaved() || self.entry.as_ref().is_some_and(|e| !e.pending.is_empty());
            match rx.recv_timeout(if waiting { RETRY } else { CLEAN }) {
                Ok(Message::Lines(lines)) => self.lines(lines),
                Ok(Message::Total(total)) => self.total(total),
                Ok(Message::Off) => self.off(),
                #[cfg(test)]
                Ok(Message::Settle(done)) => {
                    self.retry();
                    let _ = done.send(());
                }
                Err(RecvTimeoutError::Timeout) => self.retry(),
                Err(RecvTimeoutError::Disconnected) => {
                    // Without a normal stop, the next start judges the record.
                    if self.stopping.load(Ordering::Acquire) {
                        self.close(How::DaemonStopped);
                        self.advance();
                    }
                    break;
                }
            }
            if cleaned.elapsed() >= CLEAN {
                cleaned = Instant::now();
                self.clean();
            }
        }
    }
}

fn start_with(
    dir: PathBuf,
    inbox: Arc<Inbox>,
    host: Host,
) -> io::Result<(Recorder, JoinHandle<()>)> {
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    let recorder = Recorder {
        tx,
        inbox: inbox.clone(),
        lost: Arc::default(),
        stopping: Arc::default(),
        on: None,
        counter: KillCounter::default(),
        total: None,
        backlog: Vec::new(),
        open: None,
    };
    let writer = Writer {
        dir,
        host,
        inbox,
        lost: recorder.lost.clone(),
        stopping: recorder.stopping.clone(),
        entry: None,
        unfinished: None,
        saved: None,
        known: None,
        fresh: true,
        failed: false,
    };
    let worker = thread::Builder::new()
        .name("incidents".into())
        .spawn(move || writer.run(&rx))?;
    Ok((recorder, worker))
}

/// Start the writer. `stop` interrupts a search of the system journal.
pub fn start(
    dir: PathBuf,
    inbox: Arc<Inbox>,
    stop: Arc<AtomicBool>,
) -> io::Result<(Recorder, JoinHandle<()>)> {
    start_with(dir, inbox, Host::native(stop))
}

#[cfg(test)]
#[path = "incidents_tests.rs"]
mod tests;
