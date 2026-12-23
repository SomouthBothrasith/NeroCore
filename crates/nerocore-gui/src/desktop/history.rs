//! History shows what was observed. Memory can change for many reasons, so
//! changes after an action are reported as observations, never as effects.
use super::*;
use nerocore_engine::{incident_report::duration, local_time::date_time};
use nerocore_ipc::Outcome;
use nerocore_platform::utc_offset;
use size as size_of;
use std::{fmt::Write as _, io::Write as _};

pub struct View {
    pub range: usize,
    pub pid: String,
    pub path: String,
    pub json: bool,
    pub redact: bool,
}
impl View {
    pub fn new() -> Self {
        let dir = directories::UserDirs::new()
            .and_then(|d| d.download_dir().map(Path::to_owned))
            .or_else(|| directories::BaseDirs::new().map(|d| d.home_dir().to_owned()))
            .unwrap_or_default();
        Self {
            range: 3,
            pid: String::new(),
            path: dir.join("nerocore-history").display().to_string(),
            json: false,
            redact: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Incident {
    pub start: u64,
    pub end: Option<u64>,
    pub peak: Level,
    pub lowest_available: Option<u64>,
}

/// Periods at High pressure or above, from the observation timeline.
pub fn incidents(timeline: &VecDeque<Record>) -> Vec<Incident> {
    let mut out: Vec<Incident> = Vec::new();
    let mut open = false;
    for r in timeline {
        if r.level >= Level::High {
            if !open {
                out.push(Incident {
                    start: r.unix_seconds,
                    end: None,
                    peak: r.level,
                    lowest_available: None,
                });
                open = true;
            }
            if let Some(i) = out.last_mut() {
                i.peak = i.peak.max(r.level);
                i.lowest_available = match (i.lowest_available, r.available_bytes) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
        } else if open {
            if let Some(i) = out.last_mut() {
                i.end = Some(r.unix_seconds);
            }
            open = false;
        }
    }
    out
}

fn identity(e: &Event) -> Option<ProcessIdentity> {
    match *e {
        Event::Recovery { target, .. }
        | Event::Guard { target, .. }
        | Event::BudgetWarning { target } => Some(target),
        Event::Growth { identity, .. } => Some(identity),
        _ => None,
    }
}

fn kind(e: &Event) -> &'static str {
    match e {
        Event::Recovery { .. } => "recovery",
        Event::Guard { .. } => "freeze_guard",
        Event::BudgetWarning { .. } => "budget_warning",
        Event::Observation => "observation",
        Event::Transition { .. } => "transition",
        Event::Growth { .. } => "growth",
        Event::KernelKills { .. } => "kernel_kills",
        Event::WarningQueued => "warning_queued",
        Event::WarningDelivered => "warning_delivered",
        Event::WarningFailed => "warning_failed",
        Event::FollowUp => "follow_up",
    }
}

const HEADER: &str = "source,unix_seconds,event,level,pid,start_ticks,action,outcome,from_level,growth_score,from_bytes,to_bytes,elapsed_ms,before_bytes,available_bytes,utilization_percent,processes";

/// Records hold no names, paths, arguments or free text. Redaction also
/// removes process identities. Missing measurements are empty fields.
pub fn csv(records: &[(&str, &Record)], redact: bool) -> String {
    let mut out = format!("{HEADER}\n");
    let o = |v: Option<String>| v.unwrap_or_default();
    for (source, r) in records {
        let id = identity(&r.event).filter(|_| !redact);
        let (action, outcome) = match r.event {
            Event::Recovery {
                action, outcome, ..
            } => (
                action.map(|a| format!("{a:?}").to_lowercase()),
                Some(format!("{outcome:?}").to_lowercase()),
            ),
            Event::Guard {
                kill,
                outcome,
                processes,
                ..
            } => (
                Some(format!(
                    "{}{}",
                    if kill { "terminate" } else { "close" },
                    if processes > 1 { "_application" } else { "" }
                )),
                Some(format!("{outcome:?}").to_lowercase()),
            ),
            _ => (None, None),
        };
        let from = match r.event {
            Event::Transition { from } => Some(format!("{from:?}").to_lowercase()),
            _ => None,
        };
        let g = match r.event {
            Event::Growth {
                score,
                from_bytes,
                to_bytes,
                elapsed_ms,
                ..
            } => Some((score, from_bytes, to_bytes, elapsed_ms)),
            _ => None,
        };
        let processes = match r.event {
            Event::Guard { processes, .. } => Some(processes.into()),
            Event::KernelKills { count } => Some(count),
            _ => None,
        };
        let _ = writeln!(
            out,
            "{source},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            r.unix_seconds,
            kind(&r.event),
            format!("{:?}", r.level).to_lowercase(),
            o(id.map(|i| i.pid.to_string())),
            o(id.map(|i| i.start_ticks.to_string())),
            o(action),
            o(outcome),
            o(from),
            o(g.map(|g| g.0.to_string())),
            o(g.map(|g| g.1.to_string())),
            o(g.map(|g| g.2.to_string())),
            o(g.map(|g| g.3.to_string())),
            o(r.before_bytes.map(|n| n.to_string())),
            o(r.available_bytes.map(|n| n.to_string())),
            o(r.utilization_bps.map(|n| format!("{:.2}", n as f64 / 100.))),
            o(processes.map(|n: u64| n.to_string())),
        );
    }
    out
}

pub fn json(records: &[(&str, &Record)], redact: bool) -> String {
    let items: Vec<_> = records
        .iter()
        .map(|(source, r)| {
            let mut event = serde_json::to_value(r.event).unwrap_or_default();
            if redact {
                strip(&mut event);
            }
            serde_json::json!({
                "source": source,
                "unix_seconds": r.unix_seconds,
                "event": event,
                "level": r.level,
                "before_bytes": r.before_bytes,
                "available_bytes": r.available_bytes,
                "utilization_percent": r.utilization_bps.map(|n| n as f64 / 100.),
            })
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "generator": "NeroCore",
        "redacted": redact,
        "note": "Observed values only. Memory changes after an action are not necessarily caused by it.",
        "records": items,
    }))
    .unwrap_or_default()
}

fn strip(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(m) => {
            for key in ["target", "identity"] {
                if m.contains_key(key) {
                    m.insert(key.into(), serde_json::Value::Null);
                }
            }
            m.values_mut().for_each(strip);
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
        _ => {}
    }
}

/// All records in time order, tagged by source.
pub fn gather<'a>(
    history: &'a HistoryPage,
    audit: &'a HistoryPage,
) -> Vec<(&'static str, &'a Record)> {
    let mut all: Vec<(&str, &Record)> = history
        .timeline
        .iter()
        .map(|r| ("timeline", r))
        .chain(history.events.iter().map(|r| ("event", r)))
        .chain(audit.events.iter().map(|r| ("audit", r)))
        .collect();
    all.sort_by_key(|(_, r)| r.unix_seconds);
    all
}

pub(super) fn write_new(path: &Path, text: &str) -> std::io::Result<()> {
    let mut opts = std::fs::File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.write(true).create_new(true).open(path)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()
}

pub(super) fn when(now: u64, t: u64) -> String {
    let ago = now.saturating_sub(t);
    match ago {
        0..60 => format!("{ago}s ago"),
        60..3600 => format!("{}m ago", ago / 60),
        3600..86400 => format!("{}h {}m ago", ago / 3600, ago % 3600 / 60),
        _ => format!("{}d ago", ago / 86400),
    }
}

const LEVELS: [Level; 5] = [
    Level::Normal,
    Level::Elevated,
    Level::High,
    Level::Critical,
    Level::Emergency,
];

/// What became of an action, without a promise about the memory.
pub(super) fn outcome_name(o: Outcome) -> &'static str {
    match o {
        Outcome::Preview => "Only a preview",
        Outcome::Skipped => "Not done",
        Outcome::Attempt => "Was tried",
        Outcome::Succeeded => "Done",
        Outcome::Failed => "Failed",
        Outcome::Rechecked => "Done, memory measured again",
    }
}

impl App {
    /// What the heights and colours of [`Self::level_band`] mean.
    fn level_names(&self, ui: &mut Ui) {
        let p = self.p;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = 20.;
            for (i, l) in LEVELS.into_iter().enumerate() {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(8., 16.), egui::Sense::hover());
                let height = rect.height() * (i + 1) as f32 / LEVELS.len() as f32;
                let bar = rect.with_min_y(rect.bottom() - height);
                ui.painter().rect_filled(bar, 1., p.pressure(l));
                ui.label(Text::new(format!("{l:?}")).small().color(p.dim));
                ui.add_space(4.);
            }
        });
    }

    fn level_band(&self, ui: &mut Ui, seconds: u64) {
        let p = self.p;
        let (rect, resp) = ui.allocate_exact_size(
            Vec2::new(ui.available_width() - 57., 26.),
            egui::Sense::hover(),
        );
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3., p.raised);
        let now = wall();
        let start = now.saturating_sub(seconds);
        let x = |t: u64| {
            rect.left() + rect.width() * (t.saturating_sub(start) as f32 / seconds as f32).min(1.)
        };
        let records: Vec<_> = self
            .history
            .timeline
            .iter()
            .filter(|r| r.unix_seconds >= start)
            .collect();
        for (i, r) in records.iter().enumerate() {
            let end = records.get(i + 1).map_or(now, |n| n.unix_seconds);
            if end.saturating_sub(r.unix_seconds) > 300 {
                continue;
            }
            // Higher for a more serious level, so that it needs no colour.
            let share = (r.level as usize + 1) as f32 / LEVELS.len() as f32;
            let band = egui::Rect::from_x_y_ranges(
                x(r.unix_seconds)..=x(end).max(x(r.unix_seconds) + 1.),
                rect.bottom() - rect.height() * share..=rect.bottom(),
            );
            painter.rect_filled(band, 0., p.pressure(r.level));
        }
        if let Some(pos) = resp.hover_pos()
            && let Some(r) = records
                .iter()
                .min_by_key(|r| (x(r.unix_seconds) - pos.x).abs() as u32)
        {
            resp.on_hover_text(format!("{:?} · {}", r.level, when(now, r.unix_seconds)));
        }
    }

    pub(super) fn history_page(&mut self, ui: &mut Ui) {
        let p = self.p;
        let now = wall();
        let enabled = self.history.enabled;
        let notice = |ui: &mut Ui, color: Color, text: &str| {
            p.notice(color).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.colored_label(color, format!("{}  {text}", icon::WARNING));
            });
        };
        if !enabled {
            notice(
                ui,
                p.yellow,
                "Persistent history is disabled in Settings. Only this session's live samples and the recovery audit are shown.",
            );
        }
        if self.history.persistence_error {
            notice(
                ui,
                p.red,
                "The daemon could not write history to disk. Recent records are kept in memory only.",
            );
        }
        self.records(ui);
        p.card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            dashboard::titled_ranges(
                ui,
                p,
                look::title("Memory in use"),
                &mut self.hist.range,
                enabled,
            );
            let seconds = dashboard::RANGES[self.hist.range].1;
            let points = dashboard::series(&self.history, &self.live, self.hist.range, now);
            dashboard::plot(ui, p, &points, seconds, 170., "%", 100.);
            self.level_band(ui, seconds);
            self.level_names(ui);
        });
        let incidents = incidents(&self.history.timeline);
        look::section(ui, p, "When memory was low", "", |ui| {
            if incidents.is_empty() {
                ui.colored_label(
                    p.dim,
                    "Never in the time that is kept. No High, Critical or Emergency periods.",
                );
            }
            for i in incidents.iter().rev().take(20) {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().interact_size.y = 24.;
                    ui.strong(date_time(i.start, &utc_offset));
                    ui.label(format!(
                        "{}  ·  {}  ·  up to {:?}  ·  lowest available {}",
                        when(now, i.start),
                        i.end.map_or("still going on".into(), |e| format!(
                            "for {}",
                            duration(e.saturating_sub(i.start))
                        )),
                        i.peak,
                        size_of(i.lowest_available)
                    ));
                });
            }
        });
        let names: HashMap<ProcessIdentity, String> = self
            .scan
            .iter()
            .flat_map(|s| &s.rows)
            .filter_map(|r| Some((r.data.identity().ok()?, processes::name(&r.data))))
            .collect();
        let label = |id: ProcessIdentity| match names.get(&id) {
            Some(n) => format!("{n} ({})", id.pid),
            None => format!("PID {} (exited)", id.pid),
        };
        let pid: Option<u32> = self.hist.pid.trim().parse().ok();
        let matches =
            |r: &Record| pid.is_none_or(|n| identity(&r.event).is_some_and(|i| i.pid == n));
        look::section(
            ui,
            p,
            "Processes ended by Linux",
            "Linux ends processes itself when memory runs out on the whole computer or in one app or container with a limit, also a limit set with NeroCore. Linux chose what to end, and NeroCore does not know which processes they were.",
            |ui| {
                let kills = self.history.events.iter().rev();
                let kills = kills.filter_map(|r| match r.event {
                    Event::KernelKills { count } => Some((r, count)),
                    _ => None,
                });
                let mut none = true;
                for (r, count) in kills.take(30) {
                    none = false;
                    ui.label(format!(
                        "{}  ·  {count} process{}  ·  available RAM {}",
                        when(now, r.unix_seconds),
                        if count == 1 { "" } else { "es" },
                        size(r.available_bytes)
                    ));
                }
                if none {
                    ui.colored_label(p.dim, "None recorded.");
                }
            },
        );
        p.card()
            .inner_margin(egui::Margin::symmetric(20, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label("Show only the process with this PID, in the two lists below");
                    ui.add(
                        look::field(p, &mut self.hist.pid, "all").desired_width(90.),
                    );
                });
                ui.label(
                    Text::new("History stores process IDs, never names or paths. Names appear only while a process is still running.")
                        .small()
                        .color(p.dim),
                );
            });
        look::section(
            ui,
            p,
            "What NeroCore did",
            "Observed change compares available memory before an action with the next fresh sample. Other activity also changes memory, so NeroCore does not claim it caused the difference.",
            |ui| {
                let actions: Vec<_> = self.audit.events.iter().filter(|r| matches(r)).collect();
                if actions.is_empty() {
                    ui.colored_label(p.dim, "No recovery actions or previews recorded.");
                    return;
                }
                egui::Grid::new("audit")
                    .num_columns(5)
                    .striped(true)
                    .spacing([14., 5.])
                    .show(ui, |ui| {
                        for h in [
                            "When",
                            "Process",
                            "Step",
                            "Outcome",
                            "Available before, after",
                        ] {
                            ui.colored_label(p.dim, h);
                        }
                        ui.end_row();
                        for r in actions.iter().rev().take(40) {
                            let (target, step, outcome) = match r.event {
                                Event::Recovery {
                                    target,
                                    action,
                                    outcome,
                                } => (target, action.map_or("—", dialogs::action_name), outcome),
                                Event::Guard {
                                    target,
                                    kill,
                                    outcome,
                                    processes,
                                } => (
                                    target,
                                    match (kill, processes > 1) {
                                        (true, false) => "Freeze guard: kill",
                                        (false, false) => "Freeze guard: close",
                                        (true, true) => "Freeze guard: kill application",
                                        (false, true) => "Freeze guard: close application",
                                    },
                                    outcome,
                                ),
                                _ => continue,
                            };
                            ui.label(when(now, r.unix_seconds));
                            ui.label(label(target));
                            ui.label(step);
                            ui.colored_label(
                                match outcome {
                                    Outcome::Failed => p.red,
                                    Outcome::Succeeded | Outcome::Rechecked => p.green,
                                    _ => p.dim,
                                },
                                outcome_name(outcome),
                            );
                            ui.label(match (outcome, r.before_bytes, r.available_bytes) {
                                (Outcome::Rechecked, Some(b), Some(a)) => format!(
                                    "{} {} {} (observed {}{})",
                                    size(Some(b)),
                                    icon::ARROW_RIGHT,
                                    size(Some(a)),
                                    if a >= b { "+" } else { "-" },
                                    size(Some(a.abs_diff(b)))
                                ),
                                (_, b, _) => size(b),
                            });
                            ui.end_row();
                        }
                    });
            },
        );
        look::section(ui, p, "Apps that kept growing", "", |ui| {
            let growth: Vec<_> = self
                .history
                .events
                .iter()
                .filter(|r| matches!(r.event, Event::Growth { .. }) && matches(r))
                .collect();
            if growth.is_empty() {
                ui.colored_label(p.dim, "No suspicious growth recorded.");
            }
            for r in growth.iter().rev().take(30) {
                if let Event::Growth {
                    identity,
                    score,
                    from_bytes,
                    to_bytes,
                    elapsed_ms,
                } = r.event
                {
                    ui.label(format!(
                        "{}  ·  {}  ·  score {score}  ·  {} {} {} in {}",
                        when(now, r.unix_seconds),
                        label(identity),
                        size(Some(from_bytes)),
                        icon::ARROW_RIGHT,
                        size(Some(to_bytes)),
                        if elapsed_ms < 60000 {
                            format!("{} s", elapsed_ms / 1000)
                        } else {
                            format!("{} min", elapsed_ms / 60000)
                        }
                    ));
                }
            }
        });
        look::section(
            ui,
            p,
            "Export",
            "Exports contain timestamps, levels, measurements and process IDs only. Redaction also removes process IDs. Missing values stay empty (CSV) or null (JSON).",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.radio_value(&mut self.hist.json, false, "CSV");
                    ui.radio_value(&mut self.hist.json, true, "JSON");
                    ui.checkbox(&mut self.hist.redact, "Redact process IDs");
                });
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        look::field(p, &mut self.hist.path, "").desired_width(360.),
                    );
                    if ui.button("Export").clicked() {
                        let records = gather(&self.history, &self.audit);
                        let text = if self.hist.json { json(&records, self.hist.redact) } else { csv(&records, self.hist.redact) };
                        let ext = if self.hist.json { "json" } else { "csv" };
                        let mut path = PathBuf::from(self.hist.path.trim());
                        if path.extension().is_none_or(|e| e != ext) {
                            path.set_extension(ext);
                        }
                        match write_new(&path, &text) {
                            Ok(()) => self.notify(format!("Exported {} records to {}", records.len(), path.display()), false),
                            Err(e) => self.notify(format!("Export failed for {}: {e}. Existing files are never overwritten.", path.display()), true),
                        }
                        self.release.after_work(Instant::now());
                    }
                });
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nerocore_engine::rules::Action;

    fn rec(t: u64, level: Level, event: Event) -> Record {
        Record {
            unix_seconds: t,
            event,
            level,
            before_bytes: None,
            available_bytes: Some(t * 10),
            utilization_bps: Some(5025),
        }
    }
    const ID: ProcessIdentity = ProcessIdentity {
        pid: 42,
        start_ticks: 99,
    };

    #[test]
    fn incidents_span_high_levels() {
        let t: VecDeque<_> = [
            rec(1, Level::Normal, Event::Observation),
            rec(2, Level::High, Event::Observation),
            rec(3, Level::Emergency, Event::Observation),
            rec(4, Level::Elevated, Event::Observation),
            rec(5, Level::Critical, Event::Observation),
        ]
        .into();
        assert_eq!(
            incidents(&t),
            [
                Incident {
                    start: 2,
                    end: Some(4),
                    peak: Level::Emergency,
                    lowest_available: Some(20)
                },
                Incident {
                    start: 5,
                    end: None,
                    peak: Level::Critical,
                    lowest_available: Some(50)
                },
            ]
        );
    }

    #[test]
    fn exports_match_known_records_with_gaps_and_redaction() {
        let mut action = rec(
            7,
            Level::Critical,
            Event::Recovery {
                target: ID,
                action: Some(Action::Close),
                outcome: Outcome::Rechecked,
            },
        );
        action.before_bytes = Some(100);
        action.utilization_bps = None;
        let growth = rec(
            8,
            Level::High,
            Event::Growth {
                identity: ID,
                score: 80,
                from_bytes: 1,
                to_bytes: 2,
                elapsed_ms: 60000,
            },
        );
        let kernel = rec(9, Level::High, Event::KernelKills { count: 3 });
        let records = [("audit", &action), ("event", &growth), ("event", &kernel)];
        let text = csv(&records, false);
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[0], HEADER);
        assert_eq!(
            lines[1],
            "audit,7,recovery,critical,42,99,close,rechecked,,,,,,100,70,,"
        );
        assert_eq!(
            lines[2],
            "event,8,growth,high,42,99,,,,80,1,2,60000,,80,50.25,"
        );
        assert!(lines.iter().all(|l| l.split(',').count() == 17));
        assert_eq!(lines[3], "event,9,kernel_kills,high,,,,,,,,,,,90,50.25,3");
        let redacted = csv(&records, true);
        assert!(!redacted.contains("42") && !redacted.contains(",99,"));
        let v: serde_json::Value = serde_json::from_str(&json(&records, false)).unwrap();
        let first = &v["records"][0];
        assert_eq!(first["event"]["Recovery"]["target"]["pid"], 42);
        assert!(first["utilization_percent"].is_null());
        assert_eq!(v["records"][1]["utilization_percent"], 50.25);
        assert_eq!(v["records"][2]["event"]["KernelKills"]["count"], 3);
        let r: serde_json::Value = serde_json::from_str(&json(&records, true)).unwrap();
        assert!(r["records"][0]["event"]["Recovery"]["target"].is_null());
        assert!(r["records"][1]["event"]["Growth"]["identity"].is_null());
        assert_eq!(r["redacted"], true);
    }

    #[test]
    fn exports_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.csv");
        write_new(&path, "a").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        assert!(write_new(&path, "b").is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "a");
    }
}
