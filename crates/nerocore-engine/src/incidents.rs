//! What is written down during a memory shortage, and how the figures of the
//! apps are made. The daemon stores one [`Line`] per line of a file. This is
//! the only place where NeroCore keeps app names, and only if the user turned
//! it on.
use crate::{
    apps::{App, AppList},
    metrics::{Metric, Unavailable},
    pressure::Level,
    rules::{Action, installed_path},
    snapshot::ProcessSnapshot,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    time::Duration,
};

pub const FORMAT: u32 = 1;
/// Apps in each of the two lists.
const TOP: usize = 5;
/// Growth is measured against the lowest value of this time.
const WINDOW: Duration = Duration::from_secs(300);
/// The least time between two remembered values of an app.
const SPACING: Duration = Duration::from_secs(10);
/// How long the name of an app that ended is remembered, in memory only.
const REMEMBER: Duration = Duration::from_secs(3600);
/// More apps than one scan can hold.
const MAX_SERIES: usize = 1024;
const MIN_GROWTH: u64 = 1 << 20;
const MAX_NAME: usize = 40;

/// One line of a record. Readers skip lines they cannot parse.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Line {
    Start(Start),
    Sample(Sample),
    Apps(Figures),
    KernelKills(KernelKills),
    Action(Acted),
    Message(Message),
    Journal(Journal),
    /// Entries that were dropped. The times of the samples show where.
    Lost {
        entries: u64,
    },
    End(End),
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    Pressure,
    /// The freeze guard signalled an app before pressure was confirmed.
    Guard,
    /// Written afterwards: the kernel ended processes while the daemon was not
    /// running.
    MissedKills,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Start {
    pub format: u32,
    pub unix_seconds: u64,
    pub cause: Cause,
    /// `None` where the system has none.
    pub boot_id: Option<String>,
    /// Version of the daemon.
    pub daemon: String,
    pub total_bytes: Metric<u64>,
    pub swap_total_bytes: Metric<u64>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    pub unix_seconds: u64,
    pub level: Level,
    pub available_bytes: Metric<u64>,
    pub swap_used_bytes: Metric<u64>,
    /// Files in RAM and shared memory, which can grow without any app growing.
    pub shared_bytes: Metric<u64>,
}

/// The apps of one process scan.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Figures {
    /// When the scan finished, which can be before the record started.
    pub unix_seconds: u64,
    /// Why there are no figures.
    pub error: Option<Unavailable>,
    /// Some processes or apps are not included.
    pub partial: bool,
    /// By app memory, the largest first.
    pub largest: Vec<Usage>,
    /// By growth, the most first.
    pub growing: Vec<Growth>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    pub name: Option<String>,
    pub app_bytes: u64,
    pub swap_bytes: Metric<u64>,
    /// See [`App::estimate`].
    pub estimate: bool,
}

/// App memory plus swap now, minus the lowest value of the last five minutes.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Growth {
    pub name: Option<String>,
    pub grown_bytes: u64,
    /// Time since that lowest value.
    pub seconds: u64,
    /// The app was not in the scan before, so it counts from zero.
    pub new: bool,
    pub estimate: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct KernelKills {
    pub unix_seconds: u64,
    pub count: u64,
    /// They happened while the daemon was not running, before this time.
    pub while_down: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    Guard,
    Recovery,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The app was seen to end.
    Ended,
    /// The request was accepted. Whether the app ended is not known.
    Requested,
    Failed,
}

/// Something NeroCore did.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Acted {
    pub unix_seconds: u64,
    pub by: Actor,
    /// `None` if the app was not in the last scan.
    pub name: Option<String>,
    pub action: Action,
    pub outcome: Outcome,
    pub processes: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reporter {
    Kernel,
    SystemdOomd,
}

/// A message of the system journal about an ended program. The kernel's own
/// counter may have reported the same kill already.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub unix_seconds: u64,
    pub by: Reporter,
    pub name: Option<String>,
    /// The kernel said that the limit of one app or container was reached, not
    /// that of the whole computer.
    pub limit: bool,
}

/// Whether the system journal could be searched.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Journal {
    pub error: Option<Unavailable>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum How {
    Recovered,
    DaemonStopped,
    RecordingOff,
    /// Unfinished, and the computer was restarted since. A freeze, a reset and
    /// a power cut look the same.
    Restarted,
    /// Unfinished in the same boot: the daemon ended unexpectedly.
    DaemonLost,
    /// Unfinished, and there is no boot ID to compare.
    Unknown,
    /// Only a note about [`Cause::MissedKills`].
    NotWatched,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct End {
    /// For an unfinished record, when the next daemon found it.
    pub unix_seconds: u64,
    pub how: How,
}

/// The kernel's last known total of kills, in a file next to the records. It
/// shows which kills happened while the daemon was not running.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub boot_id: Option<String>,
    pub kills_total: u64,
    pub unix_seconds: u64,
}

/// Judge a record without an end, given the boot ID of now. `None` if it has
/// an end.
pub fn judge(lines: &[Line], boot_now: Option<&str>) -> Option<How> {
    if lines.iter().any(|l| matches!(l, Line::End(_))) {
        return None;
    }
    let last = lines.iter().rev().find_map(|l| match l {
        Line::Sample(s) => Some(s.level),
        _ => None,
    });
    if last.is_some_and(|level| level < Level::High) {
        return Some(How::Recovered);
    }
    let boot_then = lines.iter().find_map(|l| match l {
        Line::Start(s) => s.boot_id.as_deref(),
        _ => None,
    });
    Some(match (boot_then, boot_now) {
        (Some(then), Some(now)) if then == now => How::DaemonLost,
        (Some(_), Some(_)) => How::Restarted,
        _ => How::Unknown,
    })
}

/// A program's own name, as untrusted text: without control and direction
/// characters, never a path and at most 40 characters.
pub fn display_name(name: &str) -> Option<String> {
    let last = name.rsplit(['/', '\\']).find(|s| !s.trim().is_empty())?;
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let clean: String = last
        .chars()
        .filter(|c| !hidden(*c))
        .take(MAX_NAME)
        .collect();
    let clean = clean.trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

/// A kill message of the kernel: the program's name, and whether a memory
/// limit was reached. The name is chosen by the program and can contain
/// anything, including text that looks like the rest of the message.
pub fn kernel_message(text: &str) -> Option<(Option<String>, bool)> {
    let (reason, rest) = text.split_once("Killed process ")?;
    let limit = reason.starts_with("Memory cgroup out of memory");
    if !limit && !reason.starts_with("Out of memory") {
        return None;
    }
    let (pid, rest) = rest.split_once(" (")?;
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let end = rest.rfind(") total-vm:").or_else(|| rest.rfind(')'))?;
    Some((display_name(&rest[..end]), limit))
}

/// The control group in a kill message of systemd-oomd. It is only for looking
/// up a name and must not be stored.
pub fn oomd_message(text: &str) -> Option<&str> {
    let rest = text
        .strip_prefix("Killed ")
        .or_else(|| text.strip_prefix("Marked "))?;
    let end = rest
        .find(" for killing due to ")
        .or_else(|| rest.find(" due to "))?;
    rest[..end].starts_with('/').then_some(&rest[..end])
}

/// Stays the same between scans. Never stored.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Unit(String),
    Program(PathBuf),
    /// A program of another user, whose path cannot be read.
    Name(String),
}

#[derive(Debug, Clone, Copy)]
struct Point {
    at: Duration,
    bytes: u64,
    new: bool,
}

#[derive(Debug)]
struct Series {
    name: Option<String>,
    seen: Duration,
    /// Estimates and measurements, and values with and without swap, are not
    /// comparable.
    kind: (bool, bool),
    points: VecDeque<Point>,
}

/// Follows every app between scans, to tell which grew the most.
#[derive(Debug, Default)]
pub struct Tracker {
    series: HashMap<Key, Series>,
    /// The last complete scan.
    complete: Option<Duration>,
}

fn known(value: Metric<u64>) -> Option<u64> {
    match value {
        Metric::Value(n) => Some(n),
        Metric::Missing(_) => None,
    }
}

fn name(app: &App) -> Option<String> {
    match &app.name {
        Metric::Value(n) => display_name(n),
        Metric::Missing(_) => None,
    }
}

impl Tracker {
    /// Take in one finished scan. `error` says why the scan failed, `partial`
    /// that it left out processes.
    pub fn scan(
        &mut self,
        at: Duration,
        unix_seconds: u64,
        list: &AppList,
        rows: &[ProcessSnapshot],
        error: Option<Unavailable>,
        partial: bool,
    ) -> Figures {
        let partial = partial || list.truncated;
        let mut figures = Figures {
            unix_seconds,
            error,
            partial,
            largest: Vec::new(),
            growing: Vec::new(),
        };
        if error.is_some() {
            self.complete = None;
            return figures;
        }
        let mut paths = vec![None; list.apps.len()];
        for row in rows {
            if let (Metric::Value(n), Metric::Value(path)) = (row.data.app, &row.data.executable)
                && let Some(slot) = paths.get_mut(n as usize)
            {
                *slot = Some(installed_path(path));
            }
        }
        // Apps that are new since the last scan start from zero at that time.
        let before = self
            .complete
            .filter(|t| at.saturating_sub(*t) <= WINDOW)
            .filter(|_| !partial);
        self.series
            .retain(|_, s| at.saturating_sub(s.seen) < REMEMBER);
        if self.series.len() + list.apps.len() > MAX_SERIES {
            let last = self.series.values().map(|s| s.seen).max();
            self.series.retain(|_, s| Some(s.seen) == last);
        }
        for (app, path) in list.apps.iter().zip(paths) {
            let Some(app_bytes) = known(app.app_bytes) else {
                continue;
            };
            let name = name(app);
            figures.largest.push(Usage {
                name: name.clone(),
                app_bytes,
                swap_bytes: app.swap_bytes,
                estimate: app.estimate,
            });
            let key = match (&app.unit, path) {
                (Some(unit), _) => Key::Unit(unit.clone()),
                (None, Some(path)) => Key::Program(path.to_owned()),
                (None, None) => match &app.name {
                    Metric::Value(name) => Key::Name(name.clone()),
                    Metric::Missing(_) => continue,
                },
            };
            let swap = known(app.swap_bytes);
            let bytes = app_bytes.saturating_add(swap.unwrap_or(0));
            let kind = (app.estimate, swap.is_some());
            let series = self.series.entry(key).or_insert_with(|| Series {
                name: None,
                seen: at,
                kind,
                points: before
                    .map(|at| Point {
                        at,
                        bytes: 0,
                        new: true,
                    })
                    .into_iter()
                    .collect(),
            });
            series.seen = at;
            series.name.clone_from(&name);
            if series.kind != kind {
                series.kind = kind;
                series.points.clear();
            }
            while series
                .points
                .front()
                .is_some_and(|p| at.saturating_sub(p.at) > WINDOW)
            {
                series.points.pop_front();
            }
            // The latest of equal values gives the shortest time.
            if let Some(low) = series.points.iter().rev().min_by_key(|p| p.bytes) {
                let grown_bytes = bytes.saturating_sub(low.bytes);
                if grown_bytes >= MIN_GROWTH {
                    figures.growing.push(Growth {
                        name,
                        grown_bytes,
                        seconds: at.saturating_sub(low.at).as_secs(),
                        new: low.new,
                        estimate: app.estimate,
                    });
                }
            }
            if series
                .points
                .back()
                .is_none_or(|p| at.saturating_sub(p.at) >= SPACING)
            {
                series.points.push_back(Point {
                    at,
                    bytes,
                    new: false,
                });
            }
        }
        self.complete = (!partial).then_some(at);
        figures
            .largest
            .sort_by_key(|a| std::cmp::Reverse(a.app_bytes));
        figures.largest.truncate(TOP);
        figures
            .growing
            .sort_by_key(|a| std::cmp::Reverse(a.grown_bytes));
        figures.growing.truncate(TOP);
        figures
    }

    /// Forget everything, as when recording is turned off.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The display name of the app whose unit is, or contains, this control
    /// group.
    pub fn name_of(&self, cgroup: &str) -> Option<String> {
        let (_, path) = cgroup.split_once("/app.slice/")?;
        self.series.iter().find_map(|(key, s)| match key {
            Key::Unit(unit)
                if path
                    .strip_prefix(unit.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) =>
            {
                s.name.clone()
            }
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{metrics::Sample as Timed, snapshot::ProcessMetrics};

    const MIB: u64 = 1 << 20;

    fn app(unit: &str, name: &str, mib: u64) -> App {
        App {
            name: Metric::Value(name.into()),
            unit: Some(unit.into()),
            app_bytes: Metric::Value(mib * MIB),
            swap_bytes: Metric::Value(0),
            ..Default::default()
        }
    }

    fn list(apps: &[App]) -> AppList {
        AppList {
            apps: apps.to_vec(),
            ..Default::default()
        }
    }

    fn scan(t: &mut Tracker, at: u64, apps: &[App]) -> Figures {
        t.scan(Duration::from_secs(at), at, &list(apps), &[], None, false)
    }

    /// Name, growth in MiB, seconds and whether the app is new.
    fn grown(f: &Figures) -> Vec<(&str, u64, u64, bool)> {
        f.growing
            .iter()
            .map(|g| {
                let name = g.name.as_deref().unwrap_or("?");
                (name, g.grown_bytes / MIB, g.seconds, g.new)
            })
            .collect()
    }

    #[test]
    fn growth_follows_the_unit_and_not_the_name_or_position() {
        let mut t = Tracker::default();
        let first = scan(
            &mut t,
            100,
            &[app("a.scope", "bash", 100), app("b.scope", "firefox", 900)],
        );
        // One scan says nothing about growth.
        assert!(first.growing.is_empty());
        assert_eq!(first.largest[0].name.as_deref(), Some("firefox"));
        // Another program is now the largest in a.scope, and the order changed.
        let next = scan(
            &mut t,
            160,
            &[app("b.scope", "firefox", 910), app("a.scope", "rustc", 700)],
        );
        assert_eq!(
            grown(&next),
            [("rustc", 600, 60, false), ("firefox", 10, 60, false)]
        );
    }

    #[test]
    fn an_app_that_just_started_counts_from_zero_only_after_a_complete_scan() {
        let mut t = Tracker::default();
        scan(&mut t, 100, &[app("a.scope", "a", 5)]);
        let f = scan(
            &mut t,
            115,
            &[app("a.scope", "a", 5), app("b.scope", "b", 80)],
        );
        assert_eq!(grown(&f), [("b", 80, 15, true)]);
        // After a failed or partial scan, a missing app may only have been
        // left out.
        for (error, partial) in [(Some(Unavailable::Io), false), (None, true)] {
            let mut t = Tracker::default();
            scan(&mut t, 100, &[app("a.scope", "a", 5)]);
            let at = Duration::from_secs(115);
            let gap = t.scan(at, 115, &list(&[]), &[], error, partial);
            assert_eq!((gap.error, gap.partial), (error, partial));
            let f = scan(&mut t, 130, &[app("b.scope", "b", 80)]);
            assert!(f.growing.is_empty(), "{f:?}");
        }
    }

    #[test]
    fn growth_is_measured_from_the_lowest_value_of_five_minutes() {
        let mut t = Tracker::default();
        let mut last = None;
        for (at, mib) in [(0, 10), (60, 400), (300, 200), (330, 200), (370, 500)] {
            last = Some(scan(&mut t, at, &[app("a.scope", "a", mib)]));
        }
        // 10 MiB is too long ago. Of the two equal values, the later counts.
        assert_eq!(grown(&last.unwrap()), [("a", 300, 40, false)]);
        // Memory that only moved to swap is not a change.
        let mut swapped = app("a.scope", "a", 100);
        swapped.swap_bytes = Metric::Value(400 * MIB);
        let f = scan(&mut t, 380, &[swapped]);
        assert_eq!(grown(&f), [("a", 300, 50, false)]);
        assert_eq!(f.largest[0].app_bytes, 100 * MIB);
    }

    #[test]
    fn figures_that_cannot_be_compared_start_over() {
        let mut t = Tracker::default();
        let mut a = app("a.scope", "a", 10);
        scan(&mut t, 0, std::slice::from_ref(&a));
        a.estimate = true;
        a.app_bytes = Metric::Value(900 * MIB);
        assert!(
            scan(&mut t, 15, std::slice::from_ref(&a))
                .growing
                .is_empty()
        );
        a.swap_bytes = Metric::Missing(Unavailable::Io);
        a.app_bytes = Metric::Value(1900 * MIB);
        assert!(
            scan(&mut t, 30, std::slice::from_ref(&a))
                .growing
                .is_empty()
        );
        a.app_bytes = Metric::Missing(Unavailable::Io);
        assert!(scan(&mut t, 45, &[a]).largest.is_empty());
    }

    #[test]
    fn programs_without_a_unit_are_followed_by_path() {
        let mut t = Tracker::default();
        let row = |path: &str| {
            let mut row = ProcessMetrics::new(1);
            row.app = Metric::Value(0);
            row.executable = Metric::Value(path.into());
            [Timed {
                collected_at: Duration::ZERO,
                data: row,
            }]
        };
        let shell = |mib| App {
            unit: None,
            estimate: true,
            ..app("", "shell", mib)
        };
        let mut at = |s, mib, path| {
            t.scan(
                Duration::from_secs(s),
                s,
                &list(&[shell(mib)]),
                &row(path),
                None,
                false,
            )
        };
        at(0, 10, "/bin/shell");
        // Upgraded while it runs.
        let f = at(20, 30, "/bin/shell (deleted)");
        assert_eq!(grown(&f), [("shell", 20, 20, false)]);
        assert!(f.growing[0].estimate);
        // Another program with the same name.
        assert_eq!(grown(&at(40, 90, "/opt/shell")), [("shell", 90, 20, true)]);
    }

    #[test]
    fn lists_and_memory_are_bounded() {
        let mut t = Tracker::default();
        for n in 0..40 {
            let apps: Vec<_> = (0..512)
                .map(|i| app(&format!("{n}-{i}.scope"), "x", 10 + i))
                .collect();
            let f = scan(&mut t, n, &apps);
            assert!(f.largest.len() == TOP && f.growing.len() <= TOP);
            assert!(t.series.len() <= MAX_SERIES);
        }
        let one = [app("one.scope", "one", 1)];
        for at in 100..2000 {
            scan(&mut t, at, &one);
        }
        let points = &t.series[&Key::Unit("one.scope".into())].points;
        assert!(points.len() <= 31, "{}", points.len());
        scan(&mut t, 9000, &one);
        assert_eq!(t.series.len(), 1);
    }

    #[test]
    fn names_are_cleaned_and_never_paths() {
        let name = |s: &str| display_name(s);
        assert_eq!(name("firefox").as_deref(), Some("firefox"));
        assert_eq!(name("Web Content").as_deref(), Some("Web Content"));
        assert_eq!(name("/home/me/secret/run").as_deref(), Some("run"));
        assert_eq!(name("C:\\Users\\me\\run.exe").as_deref(), Some("run.exe"));
        assert_eq!(name("a\n\u{1b}[31mb\u{202e}c").as_deref(), Some("a[31mbc"));
        assert_eq!(name(&"x".repeat(500)).unwrap().len(), MAX_NAME);
        for empty in ["", " ", "/", "\u{202e}"] {
            assert_eq!(name(empty), None, "{empty:?}");
        }
    }

    #[test]
    fn kill_messages_are_read_as_untrusted_text() {
        let rest = "total-vm:9kB, anon-rss:8kB, UID:1000 pgtables:1kB oom_score_adj:0";
        let kill = |text: &str| kernel_message(&format!("{text} {rest}"));
        let some = |s: &str, limit| Some((Some(s.to_owned()), limit));
        assert_eq!(
            kill("Out of memory: Killed process 12 (firefox)"),
            some("firefox", false)
        );
        assert_eq!(
            kill("Memory cgroup out of memory: Killed process 12 (Web Content)"),
            some("Web Content", true)
        );
        // A name with the text that follows a name.
        assert_eq!(
            kill("Out of memory: Killed process 1 (a) total-vm:)"),
            some("a) total-vm:", false)
        );
        assert_eq!(
            kill("Out of memory: Killed process 1 (/home/me/x)"),
            some("x", false)
        );
        for other in [
            "Killed process 1 (x)",
            "audit: Out of memory: Killed process 1 (x)",
            "Out of memory: Killed process x (x)",
            "Out of memory: Killed process",
        ] {
            assert_eq!(kill(other), None, "{other}");
        }

        let scope = "/user.slice/user-1000.slice/user@1000.service/app.slice/app-x-1.scope";
        for text in [
            format!("Killed {scope} due to memory used (1) / total (2)"),
            format!("Marked {scope} for killing due to memory pressure for /user.slice being 60%"),
        ] {
            assert_eq!(oomd_message(&text), Some(scope));
        }
        assert_eq!(oomd_message("Marked as ready"), None);
        assert_eq!(oomd_message("Killed something due to x"), None);

        let mut t = Tracker::default();
        scan(&mut t, 1, &[app("app-x-1.scope", "editor", 5)]);
        // The app ended since.
        scan(&mut t, 16, &[]);
        assert_eq!(t.name_of(scope).as_deref(), Some("editor"));
        assert_eq!(
            t.name_of(&format!("{scope}/child")).as_deref(),
            Some("editor")
        );
        assert_eq!(t.name_of(&format!("{scope}2")), None);
        assert_eq!(t.name_of("/system.slice/app-x-1.scope"), None);
    }

    #[test]
    fn unfinished_records_are_judged_by_the_boot_id_only() {
        let start = |boot: Option<&str>| {
            Line::Start(Start {
                format: FORMAT,
                unix_seconds: 1,
                cause: Cause::Pressure,
                boot_id: boot.map(Into::into),
                daemon: "0".into(),
                total_bytes: Metric::Value(1),
                swap_total_bytes: Metric::Value(1),
            })
        };
        let sample = |level| {
            Line::Sample(Sample {
                unix_seconds: 2,
                level,
                available_bytes: Metric::Value(1),
                swap_used_bytes: Metric::default(),
                shared_bytes: Metric::default(),
            })
        };
        let high = |boot| [start(boot), sample(Level::Normal), sample(Level::Critical)];
        assert_eq!(judge(&high(Some("a")), Some("a")), Some(How::DaemonLost));
        assert_eq!(judge(&high(Some("a")), Some("b")), Some(How::Restarted));
        assert_eq!(judge(&high(Some("a")), None), Some(How::Unknown));
        assert_eq!(judge(&high(None), Some("a")), Some(How::Unknown));
        assert_eq!(judge(&[], Some("a")), Some(How::Unknown));
        assert_eq!(judge(&[start(Some("a"))], Some("b")), Some(How::Restarted));
        let calm = [
            start(Some("a")),
            sample(Level::High),
            sample(Level::Elevated),
        ];
        assert_eq!(judge(&calm, Some("b")), Some(How::Recovered));
        let mut done = high(Some("a")).to_vec();
        done.push(Line::End(End {
            unix_seconds: 3,
            how: How::DaemonLost,
        }));
        // A later boot does not change the verdict.
        assert_eq!(judge(&done, Some("b")), None);
    }
}
