//! Explains an incident record in plain words. The rules are described in
//! docs/architecture.md. Growth shows a likely cause, not proof, so the text
//! says what grew and what ended, and never what caused the shortage.
use crate::{
    incidents::{
        Acted, Actor, Cause, How, Journal, Line, Message, Outcome, Reporter, Usage, display_name,
        judge,
    },
    local_time::{Zone, clock, clock_seconds, date_time, offset, utc},
    metrics::{Metric, Unavailable},
    pressure::Level,
    rules::Action,
    snapshot::SHORT_NAME,
};
use serde::Serialize;
use std::{collections::HashMap, fmt::Write};

/// What the records are, for people who have not turned them on.
pub const ABOUT: &str = "When recording is on, NeroCore writes down what happens during a memory shortage, so that it can be explained later, even after a freeze and a restart. The records contain the names of your largest and fastest growing apps. They stay on this computer, for at most 30 days.";

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
/// Apps in each list.
const TOP: usize = 5;
/// Steps of the chart. A longer record is made coarser.
const MAX_POINTS: usize = 240;
const MAX_ACTIONS: usize = 64;
const MAX_MESSAGES: usize = 32;
/// A scan this many seconds after the lowest point still describes it.
const AFTER: u64 = 20;
/// Figures that are this many seconds older than the lowest point say little
/// about it.
const OLD: u64 = 60;
/// How long after the last entry a kill still belongs to the shortage.
const AFTER_LAST: u64 = 300;
/// Rows of available RAM in the text.
const ROWS: usize = 12;

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub unix_seconds: u64,
    pub level: Level,
    /// `None` if it could not be read.
    pub available_bytes: Option<u64>,
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Low {
    pub unix_seconds: u64,
    pub available_bytes: u64,
    pub swap_used_bytes: Option<u64>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Grown {
    pub name: Option<String>,
    pub grown_bytes: u64,
    pub seconds: u64,
    /// It counts from zero, because it was not in the scan before.
    pub new: bool,
    pub estimate: bool,
}

/// Growth of files in RAM and shared memory until the lowest point.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shared {
    pub bytes: u64,
    pub grown_bytes: u64,
    pub seconds: u64,
}

/// What the figures of the apps show.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    /// One app grew by at least as much as the others in the list together.
    One,
    /// Several apps grew, and none stands out.
    Several,
    /// No app was seen to grow much.
    Little,
    /// There are no figures.
    Unknown,
}

/// Everything a record says, without repeating every line of it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct IncidentReport {
    pub id: u64,
    /// The record has its end line, so it hardly changes any more.
    #[serde(skip)]
    pub complete: bool,
    pub started: u64,
    /// The last known moment.
    pub last: u64,
    /// `None` while it is being recorded.
    pub ended: Option<How>,
    pub cause: Option<Cause>,
    /// The highest level, and when it was first reached.
    pub level: Option<Level>,
    pub level_since: Option<u64>,
    pub recovered: Option<u64>,
    pub total_bytes: Option<u64>,
    pub swap_total_bytes: Option<u64>,
    pub lowest: Option<Low>,
    pub shared: Option<Shared>,
    pub evidence: Evidence,
    pub growing: Vec<Grown>,
    pub largest: Vec<Usage>,
    /// When the apps in the two lists were measured.
    pub apps_at: Option<u64>,
    pub actions: Vec<Acted>,
    /// Processes the kernel ended, and how many of them while the daemon was
    /// not running.
    pub kernel_kills: u64,
    pub kernel_kills_while_down: u64,
    /// When the daemon saw the first of them, if it was running.
    pub kernel_kills_at: Option<u64>,
    /// Can describe the same kills as `kernel_kills`.
    pub messages: Vec<Message>,
    /// `None` if the record stopped before the journal was searched.
    pub journal: Option<Journal>,
    pub lost_entries: u64,
    pub scans: usize,
    pub failed_scans: usize,
    pub partial_scans: usize,
    /// Version of the daemon that made the record.
    pub daemon: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chart: Vec<Point>,
}

fn known(value: Metric<u64>) -> Option<u64> {
    match value {
        Metric::Value(n) => Some(n),
        Metric::Missing(_) => None,
    }
}

fn clean(name: &Option<String>) -> Option<String> {
    name.as_deref().and_then(display_name)
}

/// How a record ended, or `None` if a running daemon may still be writing it.
pub fn outcome(lines: &[Line], boot_now: Option<&str>, daemon_runs: bool) -> Option<How> {
    if let Some(how) = lines.iter().find_map(|l| match l {
        Line::End(e) => Some(e.how),
        _ => None,
    }) {
        return Some(how);
    }
    let boot_then = lines.iter().find_map(|l| match l {
        Line::Start(s) => s.boot_id.as_deref(),
        _ => None,
    });
    let other_boot = matches!((boot_then, boot_now), (Some(a), Some(b)) if a != b);
    if daemon_runs && !other_boot {
        return None;
    }
    judge(lines, boot_now)
}

/// Coarser steps, each with its lowest value. The ends stay.
fn coarser(points: Vec<Point>) -> Vec<Point> {
    let step = points.len().div_ceil(MAX_POINTS - 2);
    if step <= 1 {
        return points;
    }
    let mut out = Vec::with_capacity(MAX_POINTS);
    out.push(points[0]);
    out.extend(points.chunks(step).filter_map(|c| {
        c.iter()
            .min_by_key(|p| p.available_bytes.unwrap_or(u64::MAX))
            .copied()
    }));
    out.extend(points.last().copied());
    out.dedup_by_key(|p| p.unix_seconds);
    out
}

/// Files in RAM until the lowest point: the lowest value before the last one,
/// and what came after it.
fn shared(samples: &[(u64, u64)]) -> Option<Shared> {
    let (end, bytes) = *samples.last()?;
    let (start, low) = *samples.iter().rev().min_by_key(|s| s.1)?;
    Some(Shared {
        bytes,
        grown_bytes: bytes - low,
        seconds: end.saturating_sub(start),
    })
}

#[derive(PartialEq, Eq, Hash, Clone)]
struct Key {
    name: Option<String>,
    estimate: bool,
}

/// What each app grew by in the chosen scans. The daemon measures growth over
/// five minutes. A slower rise shows in the sizes of the large apps, which are
/// compared over the whole record.
fn growth(scans: &[&crate::incidents::Figures], chosen: std::ops::Range<usize>) -> Vec<Grown> {
    let mut most: HashMap<Key, Grown> = HashMap::new();
    let mut add = |g: Grown| {
        let key = Key {
            name: g.name.clone(),
            estimate: g.estimate,
        };
        let old = most.entry(key).or_insert_with(|| g.clone());
        if g.grown_bytes > old.grown_bytes {
            *old = g;
        }
    };
    let mut lows: HashMap<(Key, bool), (u64, u64)> = HashMap::new();
    for (i, scan) in scans.iter().enumerate().take(chosen.end) {
        if chosen.contains(&i) {
            for g in scan.growing.iter().take(TOP) {
                add(Grown {
                    name: clean(&g.name),
                    grown_bytes: g.grown_bytes,
                    seconds: g.seconds,
                    new: g.new,
                    estimate: g.estimate,
                });
            }
        }
        for app in scan.largest.iter().take(TOP) {
            // Two apps with one name cannot be told apart between scans.
            let same = |a: &&Usage| a.name == app.name;
            if app.name.is_none() || scan.largest.iter().filter(same).count() > 1 {
                continue;
            }
            let swap = known(app.swap_bytes);
            let bytes = app.app_bytes.saturating_add(swap.unwrap_or(0));
            let key = Key {
                name: clean(&app.name),
                estimate: app.estimate,
            };
            let low = lows
                .entry((key.clone(), swap.is_some()))
                .or_insert((scan.unix_seconds, bytes));
            if bytes <= low.1 {
                *low = (scan.unix_seconds, bytes);
            } else if chosen.contains(&i) {
                add(Grown {
                    name: key.name,
                    grown_bytes: bytes - low.1,
                    seconds: scan.unix_seconds.saturating_sub(low.0),
                    new: false,
                    estimate: app.estimate,
                });
            }
        }
    }
    let mut grown: Vec<Grown> = most
        .into_values()
        .filter(|g| g.grown_bytes >= MIB)
        .collect();
    grown.sort_by(|a, b| (b.grown_bytes, &a.name).cmp(&(a.grown_bytes, &b.name)));
    grown.truncate(TOP);
    grown
}

/// The kernel cuts long names in its messages. The scans have the whole name,
/// unless more than one app could be meant.
fn whole(scans: &[&crate::incidents::Figures], message: &Message) -> Option<String> {
    let short = message.name.as_deref()?;
    let mut found: Option<&String> = None;
    if message.by == Reporter::Kernel && short.len() == SHORT_NAME {
        for scan in scans {
            let largest = scan.largest.iter().map(|a| &a.name);
            let all = largest.chain(scan.growing.iter().map(|g| &g.name));
            for name in all.flatten().filter(|n| n.starts_with(short)) {
                if *found.get_or_insert(name) != name {
                    return message.name.clone();
                }
            }
        }
    }
    Some(found.map_or(short, |n| n).to_owned())
}

fn evidence(growing: &[Grown], measured: bool, much: u64) -> Evidence {
    let top = growing.first().map_or(0, |g| g.grown_bytes);
    let sum = growing
        .iter()
        .fold(0u64, |n, g| n.saturating_add(g.grown_bytes));
    if !measured {
        Evidence::Unknown
    } else if top >= much && top >= sum - top {
        Evidence::One
    } else if sum >= much {
        Evidence::Several
    } else {
        Evidence::Little
    }
}

impl IncidentReport {
    /// `id` is the number in the file name. `ended` comes from [`outcome`].
    pub fn new(id: u64, lines: &[Line], ended: Option<How>) -> Self {
        let start = lines.iter().find_map(|l| match l {
            Line::Start(s) => Some(s),
            _ => None,
        });
        let samples: Vec<_> = lines
            .iter()
            .filter_map(|l| match l {
                Line::Sample(s) => Some(s),
                _ => None,
            })
            .collect();
        let started = start.map_or(id, |s| s.unix_seconds);
        let total_bytes = start.and_then(|s| known(s.total_bytes));
        let level = samples.iter().map(|s| s.level).max();
        let lowest = samples
            .iter()
            .filter_map(|s| {
                Some(Low {
                    unix_seconds: s.unix_seconds,
                    available_bytes: known(s.available_bytes)?,
                    swap_used_bytes: known(s.swap_used_bytes),
                })
            })
            .min_by_key(|l| l.available_bytes);
        let last_sample = samples.last().map_or(started, |s| s.unix_seconds);
        // The moment to explain.
        let worst = lowest.map_or(last_sample, |l| l.unix_seconds);

        let all = lines.iter().filter_map(|l| match l {
            Line::Apps(f) => Some(f),
            _ => None,
        });
        let count =
            |f: fn(&crate::incidents::Figures) -> bool| all.clone().filter(|x| f(x)).count();
        let scans: Vec<_> = all
            .clone()
            .filter(|f| f.error.is_none() && !f.largest.is_empty())
            .collect();
        // The last scan until the worst moment, and one shortly after it. An
        // app that was ended in between is only in the first.
        let before = scans.partition_point(|f| f.unix_seconds <= worst);
        let soon = scans
            .get(before)
            .is_some_and(|f| f.unix_seconds <= worst.saturating_add(AFTER));
        let first = before.saturating_sub(1);
        let chosen = first..(before + usize::from(soon)).max(first + 1);
        let at = scans.get(first);
        let growing = growth(&scans, chosen);
        let much = total_bytes.map_or(256 * MIB, |t| (t / 50).max(128 * MIB));

        let recovered = (ended == Some(How::Recovered))
            .then(|| {
                let calm = samples
                    .iter()
                    .rev()
                    .take_while(|s| s.level < Level::High)
                    .last();
                calm.map(|s| s.unix_seconds)
            })
            .flatten();
        let kills = |down: bool| {
            lines.iter().fold(0u64, |n, l| match l {
                Line::KernelKills(k) if k.while_down == down => n.saturating_add(k.count),
                _ => n,
            })
        };
        let kernel_kills_while_down = kills(true);
        Self {
            id,
            complete: lines.iter().any(|l| matches!(l, Line::End(_))),
            started,
            last: last_sample,
            ended,
            cause: start.map(|s| s.cause),
            level,
            level_since: samples
                .iter()
                .find(|s| Some(s.level) == level)
                .map(|s| s.unix_seconds),
            recovered,
            total_bytes,
            swap_total_bytes: start.and_then(|s| known(s.swap_total_bytes)),
            lowest,
            shared: shared(
                &samples
                    .iter()
                    .filter(|s| s.unix_seconds <= worst)
                    .filter_map(|s| Some((s.unix_seconds, known(s.shared_bytes)?)))
                    .collect::<Vec<_>>(),
            ),
            evidence: evidence(&growing, at.is_some(), much),
            growing,
            largest: at.map_or_else(Vec::new, |f| {
                let apps = f.largest.iter().take(TOP).cloned();
                apps.map(|a| Usage {
                    name: clean(&a.name),
                    ..a
                })
                .collect()
            }),
            apps_at: at.map(|f| f.unix_seconds),
            actions: lines
                .iter()
                .filter_map(|l| match l {
                    Line::Action(a) => Some(Acted {
                        name: clean(&a.name),
                        ..a.clone()
                    }),
                    _ => None,
                })
                .take(MAX_ACTIONS)
                .collect(),
            kernel_kills: kills(false).saturating_add(kernel_kills_while_down),
            kernel_kills_while_down,
            kernel_kills_at: lines.iter().find_map(|l| match l {
                Line::KernelKills(k) if !k.while_down => Some(k.unix_seconds),
                _ => None,
            }),
            messages: lines
                .iter()
                .filter_map(|l| match l {
                    Line::Message(m) => Some(Message {
                        name: clean(&whole(&scans, m)),
                        ..m.clone()
                    }),
                    _ => None,
                })
                .take(MAX_MESSAGES)
                .collect(),
            journal: lines.iter().find_map(|l| match l {
                Line::Journal(j) => Some(j.clone()),
                _ => None,
            }),
            lost_entries: lines.iter().fold(0u64, |n, l| match l {
                Line::Lost { entries } => n.saturating_add(*entries),
                _ => n,
            }),
            scans: all.clone().count(),
            failed_scans: count(|f| f.error.is_some()),
            partial_scans: count(|f| f.partial),
            daemon: start
                .and_then(|s| display_name(&s.daemon))
                .unwrap_or_default(),
            chart: coarser(
                samples
                    .iter()
                    .map(|s| Point {
                        unix_seconds: s.unix_seconds,
                        level: s.level,
                        available_bytes: known(s.available_bytes),
                    })
                    .collect(),
            ),
        }
    }

    /// The record stopped during the shortage, and nobody saw the end of it.
    pub fn unfinished(&self) -> bool {
        self.ended.is_some_and(unfinished)
    }

    /// A few words for a list.
    pub fn title(&self) -> &'static str {
        match self.ended {
            None => "Still being recorded",
            Some(How::Recovered) => "Memory recovered",
            Some(How::DaemonStopped) => "NeroCore was stopped",
            Some(How::RecordingOff) => "Recording was turned off",
            Some(How::Restarted) => "The PC restarted",
            Some(How::DaemonLost) => "NeroCore stopped unexpectedly",
            Some(How::Unknown) => "The record stops early",
            Some(How::NotWatched) => "Linux ended programs while NeroCore was not running",
        }
    }

    /// Replace every app name with a number. The same name gets the same one.
    pub fn hide_names(&mut self) {
        let mut numbers: HashMap<String, usize> = HashMap::new();
        let names = self
            .growing
            .iter_mut()
            .map(|g| &mut g.name)
            .chain(self.largest.iter_mut().map(|a| &mut a.name))
            .chain(self.actions.iter_mut().map(|a| &mut a.name))
            .chain(self.messages.iter_mut().map(|m| &mut m.name));
        for name in names.flatten() {
            let next = numbers.len() + 1;
            let number = *numbers.entry(std::mem::take(name)).or_insert(next);
            *name = format!("App {number}");
        }
    }

    fn opening(&self, zone: Zone) -> String {
        let nearly = |low: Low| {
            self.total_bytes
                .is_some_and(|t| low.available_bytes <= t / 10)
        };
        let since = self.level_since.unwrap_or(self.started);
        // Later messages can belong to another shortage.
        let until = self.last.saturating_add(AFTER_LAST);
        let ran_out = self
            .messages
            .iter()
            .find(|m| m.by == Reporter::Kernel && !m.limit && m.unix_seconds <= until);
        let what = match self.level {
            Some(Level::Emergency) => "Memory ran out",
            _ if let Some(m) = ran_out => {
                return format!("Memory ran out at {}.", clock(m.unix_seconds, zone));
            }
            Some(Level::Critical) if self.lowest.is_some_and(nearly) => "Memory almost ran out",
            _ => "Memory ran low",
        };
        format!("{what} at {}.", clock(since, zone))
    }

    fn shared_text(&self) -> Option<String> {
        let s = self.shared?;
        let much = self
            .total_bytes
            .map_or(256 * MIB, |t| (t / 50).max(128 * MIB));
        let top = self.growing.first().map_or(0, |g| g.grown_bytes);
        let grew = format!(
            "Files in RAM and shared memory grew by {} in {}",
            size(s.grown_bytes),
            duration(s.seconds)
        );
        let one = self.evidence == Evidence::One;
        if s.grown_bytes >= much && one && s.grown_bytes >= top / 2 {
            // Files in RAM count for the app that wrote them, too.
            Some(format!(
                "{grew}, so part of this can be files in a folder such as /tmp."
            ))
        } else if s.grown_bytes >= much && s.grown_bytes >= top {
            Some(format!(
                "{grew}. This can be files in a folder such as /tmp."
            ))
        } else if matches!(self.evidence, Evidence::Little | Evidence::Unknown)
            && self.total_bytes.is_some_and(|t| s.bytes >= t / 4)
        {
            Some(format!(
                "Files in RAM and shared memory used {}. This can be files in a folder such as /tmp.",
                size(s.bytes)
            ))
        } else {
            None
        }
    }

    fn growth_text(&self) -> String {
        match (self.evidence, self.growing.as_slice()) {
            (Evidence::One, [top, rest @ ..]) => {
                let name = top.name.as_deref().unwrap_or("An unknown app");
                let mut text = if top.new {
                    format!(
                        "{name} grew the most: it started and reached {} within {}.",
                        about(top.grown_bytes, top.estimate),
                        duration(top.seconds)
                    )
                } else {
                    format!(
                        "{name} grew the most: {} in {}.",
                        about(top.grown_bytes, top.estimate),
                        duration(top.seconds)
                    )
                };
                if let Some(next) = rest.first()
                    && next.grown_bytes >= top.grown_bytes / 2
                {
                    let _ = write!(
                        text,
                        " Next was {} with {}.",
                        app(&next.name),
                        about(next.grown_bytes, next.estimate)
                    );
                }
                text
            }
            (Evidence::Several, all) => {
                let names: Vec<_> = all
                    .iter()
                    .take(3)
                    .map(|g| {
                        let grown = about(g.grown_bytes, g.estimate);
                        format!("{} ({grown})", app(&g.name))
                    })
                    .collect();
                format!(
                    "Several apps grew: {}. None of them stands out.",
                    list(&names, all.len())
                )
            }
            (Evidence::Unknown, _) if self.failed_scans > 0 => {
                "Which app grew is not known, because the apps could not be measured.".into()
            }
            (Evidence::Unknown, _) => {
                "Which app grew is not known, because no app sizes were saved.".into()
            }
            _ => {
                let mut text = "No app was seen to grow much.".to_owned();
                if let Some(a) = self.largest.first() {
                    let _ = write!(
                        text,
                        " The largest was {} with {}.",
                        app(&a.name),
                        about(a.app_bytes, a.estimate)
                    );
                }
                text
            }
        }
    }

    /// What the kernel, systemd-oomd and NeroCore ended.
    fn kills_text(&self, zone: Zone) -> Vec<String> {
        let by = |who| {
            let of = self.messages.iter().filter(move |m| m.by == who);
            let mut names: Vec<String> = Vec::new();
            for m in of.clone() {
                let name = app(&m.name);
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            (of.count() as u64, list(&names, names.len()))
        };
        let mut out = Vec::new();
        let (seen, names) = by(Reporter::Kernel);
        // Messages and the count describe the same kills, so neither is added
        // to the other.
        let total = self.kernel_kills;
        if total > 0 || seen > 0 {
            let who = match (seen, total) {
                (0, n) => match self.kernel_kills_at {
                    Some(t) => format!("{} at {}", processes(n), clock(t, zone)),
                    None => processes(n),
                },
                (seen, n) if n > seen => format!("{}, among them {names}", processes(n)),
                _ => names,
            };
            let limits = self
                .messages
                .iter()
                .filter(|m| m.by == Reporter::Kernel)
                .all(|m| m.limit);
            let why = match (seen, limits) {
                (0, _) => {
                    "because the whole computer, or one app or container with a limit, was out of memory"
                }
                (_, true) => {
                    "because an app or container reached its own memory limit, not because of the whole computer"
                }
                _ => "because memory ran out",
            };
            let when = match self.kernel_kills_while_down {
                0 => "",
                _ if self.ended == Some(How::NotWatched) => "",
                n if n >= total => " This happened while NeroCore was not running.",
                _ => " Some of this happened while NeroCore was not running.",
            };
            out.push(format!("Linux ended {who}, {why}.{when}"));
        }
        let (seen, names) = by(Reporter::SystemdOomd);
        if seen > 0 {
            out.push(format!("systemd-oomd ended {names}."));
        }
        let mut told: Vec<String> = self.actions.iter().map(action_text).collect();
        told.dedup();
        let more = told.len().saturating_sub(3);
        out.extend(told.into_iter().take(3));
        if more > 0 {
            out.push(format!("NeroCore did {more} more things like this."));
        }
        out
    }

    fn ending(&self, zone: Zone) -> String {
        match self.ended {
            None => "This is still being recorded.".into(),
            Some(How::Recovered) => match self.recovered {
                Some(t) => format!("Memory recovered at {}.", clock(t, zone)),
                None => "Memory recovered.".into(),
            },
            Some(How::DaemonStopped) => {
                "NeroCore was stopped before memory recovered, for example by a logout or shutdown."
                    .into()
            }
            Some(How::RecordingOff) => "Recording was turned off before memory recovered.".into(),
            Some(How::Restarted) => "The PC restarted before memory recovered.".into(),
            Some(How::DaemonLost) => {
                "NeroCore stopped unexpectedly before memory recovered. The PC kept running.".into()
            }
            Some(How::Unknown) => {
                "The record stops before memory recovered. The reason is not known.".into()
            }
            Some(How::NotWatched) => "NeroCore was not running, so nothing else is known.".into(),
        }
    }

    /// The explanation in a few sentences.
    pub fn summary(&self, zone: Zone) -> String {
        let mut out = Vec::new();
        if self.ended == Some(How::NotWatched) || self.cause == Some(Cause::MissedKills) {
            out.extend(self.kills_text(zone));
        } else {
            out.push(self.opening(zone));
            let shared = self.shared_text();
            let growth = self.growth_text();
            if self.evidence == Evidence::One {
                out.push(growth);
                out.extend(shared);
            } else {
                out.extend(shared);
                out.push(growth);
            }
            out.extend(self.kills_text(zone));
        }
        out.push(self.ending(zone));
        out.join(" ")
    }

    /// What the reader should know about the figures.
    pub fn notes(&self, zone: Zone) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if matches!(self.evidence, Evidence::One | Evidence::Several) {
            out.push("Growth shows a likely cause, not proof.".into());
        }
        match self.ended {
            Some(How::Restarted) => out.push(format!(
                "The last entry is from {}. A freeze, a crash, a reset and a power cut look the same here.",
                clock_seconds(self.last, zone)
            )),
            Some(How::DaemonLost | How::Unknown) => out.push(format!(
                "The last entry is from {}.",
                clock_seconds(self.last, zone)
            )),
            Some(How::NotWatched) => out.push(format!(
                "NeroCore noticed this at {}. It happened earlier.",
                date_time(self.started, zone)
            )),
            _ => {}
        }
        if let (Some(at), Some(low)) = (self.apps_at, self.lowest) {
            let gap = at.abs_diff(low.unix_seconds);
            if gap > OLD {
                let side = if at < low.unix_seconds {
                    "before"
                } else {
                    "after"
                };
                out.push(format!(
                    "The apps were measured {} {side} the lowest point, so another app may have grown since.",
                    duration(gap)
                ));
            }
        }
        if self.partial_scans > 0 {
            out.push(
                "Some apps or processes could not be measured, so another app may have grown more."
                    .into(),
            );
        }
        if self.failed_scans > 0 {
            out.push(format!(
                "Measuring the apps failed {} of {} times.",
                self.failed_scans, self.scans
            ));
        }
        if self.largest.iter().any(|a| a.estimate) || self.growing.iter().any(|g| g.estimate) {
            out.push("Sizes with ~ are estimates that count shared memory more than once.".into());
        }
        if self.lost_entries > 0 {
            out.push(
                "Some entries are missing, because the disk was too slow, full or failed.".into(),
            );
        }
        match &self.journal {
            _ if self.ended.is_none() => {}
            Some(Journal { error: None }) if self.messages.is_empty() => {
                let mut text =
                    "The system log has no messages about ended programs from this time.".to_owned();
                if self.unfinished() {
                    text += " A reset can lose the last ones.";
                }
                out.push(text);
            }
            Some(Journal { error: None }) => {}
            Some(Journal {
                error: Some(Unavailable::PermissionDenied),
            }) => out.push(
                "You may not read the system log, so programs that Linux or systemd-oomd ended have no names here."
                    .into(),
            ),
            _ => out.push(
                "The system log was not read, so programs that Linux or systemd-oomd ended can be missing."
                    .into(),
            ),
        }
        out
    }

    /// Facts for a list: what, and its value.
    pub fn facts(&self, zone: Zone) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if let (Some(level), Some(t)) = (self.level, self.level_since) {
            out.push((
                "Highest pressure",
                format!("{level:?} at {}", clock(t, zone)),
            ));
        }
        if let Some(low) = self.lowest {
            let mut text = size(low.available_bytes);
            if let Some(total) = self.total_bytes {
                let _ = write!(text, " of {}", size(total));
            }
            let _ = write!(text, " at {}", clock(low.unix_seconds, zone));
            out.push(("Lowest available RAM", text));
            if let Some(swap) = low.swap_used_bytes {
                let total = self.swap_total_bytes;
                out.push((
                    "Swap in use then",
                    match total {
                        Some(0) => "This PC has no swap".into(),
                        Some(total) => format!("{} of {}", size(swap), size(total)),
                        None => size(swap),
                    },
                ));
            }
        }
        if let Some(s) = self.shared {
            out.push(("Files in RAM and shared memory then", size(s.bytes)));
        }
        out
    }

    /// What was ended or asked to close, with the times.
    pub fn events(&self, zone: Zone) -> Vec<(String, String)> {
        let mut out: Vec<(u64, String)> = self
            .actions
            .iter()
            .map(|a| (a.unix_seconds, action_text(a)))
            .chain(self.messages.iter().map(|m| {
                let who = match m.by {
                    Reporter::Kernel => "Linux",
                    Reporter::SystemdOomd => "systemd-oomd",
                };
                let limit = if m.limit {
                    ", which reached a memory limit of its own"
                } else {
                    ""
                };
                (
                    m.unix_seconds,
                    format!("{who} ended {}{limit}.", app(&m.name)),
                )
            }))
            .collect();
        out.sort_by_key(|e| e.0);
        let mut out: Vec<_> = out
            .into_iter()
            .map(|(t, text)| (clock_seconds(t, zone), text))
            .collect();
        out.dedup();
        out
    }

    /// The whole report as text, for the terminal and for sharing. It has the
    /// time zone, so that people elsewhere can place it.
    pub fn text(&self, zone: Zone, names_hidden: bool) -> String {
        let mut out = String::from("NeroCore memory shortage report\n");
        let _ = writeln!(
            out,
            "{} {} ({} UTC)",
            date_time(self.started, zone),
            offset(self.started, zone),
            date_time(self.started, &utc)
        );
        if offset(self.started, zone) != offset(self.last, zone) {
            let _ = writeln!(
                out,
                "The clock changed during the record. It ends in {}.",
                offset(self.last, zone)
            );
        }
        let _ = writeln!(out, "\n{}\n", self.summary(zone));
        for (what, value) in self.facts(zone) {
            let _ = writeln!(out, "{what}: {value}");
        }
        if let Some(at) = self.apps_at {
            let _ = writeln!(out, "\nLargest apps at {}", clock_seconds(at, zone));
            for a in &self.largest {
                let _ = writeln!(
                    out,
                    "  {:>10}  {}",
                    about(a.app_bytes, a.estimate),
                    app(&a.name)
                );
            }
        }
        if !self.growing.is_empty() {
            let _ = writeln!(out, "\nGrew the most until then");
            for g in &self.growing {
                let _ = writeln!(
                    out,
                    "  {:>10}  {} in {}{}",
                    about(g.grown_bytes, g.estimate),
                    app(&g.name),
                    duration(g.seconds),
                    if g.new { ", newly started" } else { "" }
                );
            }
        }
        let events = self.events(zone);
        if !events.is_empty() {
            let _ = writeln!(out, "\nEnded or asked to close");
            for (t, text) in events {
                let _ = writeln!(out, "  {t}  {text}");
            }
        }
        if !self.chart.is_empty() {
            let _ = writeln!(out, "\nAvailable RAM");
            let step = self.chart.len().div_ceil(ROWS);
            let last = self.chart.len() - 1;
            let low = self.lowest.map(|l| l.unix_seconds);
            for (i, p) in self.chart.iter().enumerate() {
                if i % step == 0 || i == last || Some(p.unix_seconds) == low {
                    let _ = writeln!(
                        out,
                        "  {}  {:>10}  {:?}",
                        clock_seconds(p.unix_seconds, zone),
                        p.available_bytes.map_or("unknown".into(), size),
                        p.level
                    );
                }
            }
        }
        let notes = self.notes(zone);
        if !notes.is_empty() {
            let _ = writeln!(out, "\nNotes");
            for note in notes {
                let _ = writeln!(out, "  - {note}");
            }
        }
        let _ = write!(
            out,
            "\nRecorded by NeroCore {}. {}",
            self.daemon,
            if names_hidden {
                "App names were replaced with numbers."
            } else {
                "This text contains app names."
            }
        );
        out.push('\n');
        out
    }
}

/// See [`IncidentReport::unfinished`].
pub fn unfinished(how: How) -> bool {
    matches!(how, How::Restarted | How::DaemonLost | How::Unknown)
}

/// Title and text of the one notification about an unfinished record. It has
/// no app names, because notifications can be seen on a locked screen.
pub fn notice(started: u64, how: How, zone: Zone) -> (&'static str, String) {
    let what = match how {
        How::Restarted => "Then the PC restarted before memory recovered.",
        How::DaemonLost => "Then NeroCore stopped unexpectedly.",
        _ => "The record stops before memory recovered.",
    };
    (
        "What happened to your memory?",
        format!(
            "Memory ran low on {}. {what} Open NeroCore to see the report.",
            date_time(started, zone)
        ),
    )
}

fn app(name: &Option<String>) -> String {
    name.clone().unwrap_or_else(|| "an unknown app".into())
}

fn processes(n: u64) -> String {
    format!("{n} process{}", if n == 1 { "" } else { "es" })
}

/// What NeroCore did, and only what is known of the result.
fn action_text(a: &Acted) -> String {
    let who = match a.by {
        Actor::Guard => "NeroCore's freeze guard",
        Actor::Recovery => "NeroCore",
    };
    let name = app(&a.name);
    let what = match (a.outcome, a.action) {
        (Outcome::Ended, _) => format!("ended {name}"),
        (Outcome::Requested, action) => match action {
            Action::Release => format!("asked {name} to release memory"),
            Action::Pause => format!("paused {name} for a moment"),
            Action::Close => format!("asked {name} to close"),
            Action::Terminate => format!("told {name} to end"),
            Action::Enforce => format!("limited the memory of {name}"),
        },
        (Outcome::Failed, action) => match action {
            Action::Release => format!("could not ask {name} to release memory"),
            Action::Pause => format!("could not pause {name}"),
            Action::Close => format!("could not ask {name} to close"),
            Action::Terminate => format!("could not end {name}"),
            Action::Enforce => format!("could not limit the memory of {name}"),
        },
    };
    format!("{who} {what}.")
}

/// `a, b and c`, or `a, b, c and 2 others`.
fn list(names: &[String], total: usize) -> String {
    let shown = &names[..names.len().min(3)];
    let others = total.saturating_sub(shown.len());
    match (shown, others) {
        ([], _) => String::new(),
        ([one], 0) => one.clone(),
        ([first @ .., last], 0) => format!("{} and {last}", first.join(", ")),
        (_, 1) => format!("{} and 1 other", shown.join(", ")),
        (_, n) => format!("{} and {n} others", shown.join(", ")),
    }
}

/// `3.1 GiB` or `340 MiB`.
pub fn size(bytes: u64) -> String {
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{} MiB", bytes / MIB)
    }
}

/// A size, marked if it is an estimate.
pub fn about(bytes: u64, estimate: bool) -> String {
    format!("{}{}", if estimate { "~" } else { "" }, size(bytes))
}

/// Growth in five minutes that is worth a mention in a warning.
const MUCH: u64 = 128 * MIB;

/// At most three apps for a warning, one for each line: the one that grew the
/// most, if it grew much, and then the largest. Empty if some may be missing,
/// because the one that matters could be among them.
pub fn leading(scan: &crate::incidents::Figures) -> Vec<String> {
    if scan.error.is_some() || scan.partial {
        return Vec::new();
    }
    let grown = scan
        .growing
        .iter()
        .find(|g| g.name.is_some())
        .filter(|g| g.grown_bytes >= MUCH);
    let mut lines = Vec::new();
    if let Some(g) = grown {
        let mut same = scan.largest.iter().filter(|a| a.name == g.name);
        // Two apps with one name cannot be told apart here.
        let now = match (same.next(), same.next()) {
            (Some(a), None) => format!("{}, ", about(a.app_bytes, a.estimate)),
            _ => String::new(),
        };
        lines.push(format!(
            "{}: {now}grew by {} in {}",
            app(&g.name),
            about(g.grown_bytes, g.estimate),
            duration(g.seconds.max(1))
        ));
    }
    let others = scan
        .largest
        .iter()
        .filter(|a| a.name.is_some() && grown.is_none_or(|g| g.name != a.name));
    lines.extend(others.map(|a| format!("{}: {}", app(&a.name), about(a.app_bytes, a.estimate))));
    lines.truncate(3);
    lines
}

pub fn duration(seconds: u64) -> String {
    let count = |n: u64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let minutes = (seconds + 30) / 60;
    if seconds < 90 {
        count(seconds, "second")
    } else if minutes < 60 {
        count(minutes, "minute")
    } else if minutes.is_multiple_of(60) {
        count(minutes / 60, "hour")
    } else {
        format!(
            "{} {}",
            count(minutes / 60, "hour"),
            count(minutes % 60, "minute")
        )
    }
}

#[cfg(test)]
#[path = "incident_report_tests.rs"]
mod tests;
