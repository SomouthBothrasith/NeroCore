//! "What happened?": incident records explained in plain words, on the History
//! page and once on the Dashboard after an unfinished one.
//!
//! The records are read from their files, not through the daemon, so that they
//! can be explained while it is not running. A thread of its own does this,
//! because a slow disk must not hold up the window or the live figures.
use super::*;
use nerocore_engine::{
    incident_report::{ABOUT, IncidentReport, Point, about, duration, size as short},
    incidents::How,
    local_time::{clock_seconds, date_time},
};
use nerocore_platform::{
    storage::{self, IncidentFile},
    utc_offset,
};
use std::sync::mpsc::{RecvTimeoutError, SyncSender};

/// How often the folder is listed. Only new or longer files are read again.
const PERIOD: Duration = Duration::from_secs(15);
/// Records shown before "Show older".
const FIRST: usize = 5;
const CHART: f32 = 120.;
const ROW: f32 = 28.;
const BAR: f32 = 6.;

/// One record with its text. The text is made once, not in every frame.
#[derive(Debug, PartialEq)]
pub struct Entry {
    file: IncidentFile,
    pub report: IncidentReport,
    pub when: String,
    pub summary: String,
    facts: Vec<(&'static str, String)>,
    events: Vec<(String, String)>,
    notes: Vec<String>,
}

impl Entry {
    pub fn new(file: IncidentFile, report: IncidentReport) -> Self {
        Self {
            file,
            when: date_time(report.started, &utc_offset),
            summary: report.summary(&utc_offset),
            facts: report.facts(&utc_offset),
            events: report.events(&utc_offset),
            notes: report.notes(&utc_offset),
            report,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Records {
    /// The newest first.
    pub entries: Vec<Arc<Entry>>,
    pub unreadable: usize,
    pub error: Option<String>,
    /// Records the user was told about on the Dashboard.
    pub dismissed: Vec<u64>,
}

impl Records {
    /// Look at the folder again. Records that cannot change are kept.
    fn read(dir: &Path, old: &Self, daemon_runs: impl Fn() -> bool) -> Self {
        let mut new = Self {
            dismissed: old.dismissed.clone(),
            ..Default::default()
        };
        let files = match storage::newest_incidents(dir) {
            Ok(files) => files,
            Err(e) => {
                new.error = Some(e.to_string());
                return new;
            }
        };
        let runs = std::cell::OnceCell::new();
        for file in files {
            let same = |e: &&Arc<Entry>| e.report.complete && e.file == file;
            if let Some(entry) = old.entries.iter().find(same) {
                new.entries.push(entry.clone());
                continue;
            }
            match storage::incident_report(&file, *runs.get_or_init(&daemon_runs)) {
                Ok(Some(report)) => new.entries.push(Arc::new(Entry::new(file, report))),
                _ => new.unreadable += 1,
            }
        }
        new
    }

    /// The record for the card on the Dashboard.
    fn untold(&self) -> Option<&Arc<Entry>> {
        self.entries
            .iter()
            .find(|e| e.report.unfinished() && !self.dismissed.contains(&e.report.id))
    }

    /// All records the card could show. It comes back only for a new one.
    fn told(&self) -> Vec<u64> {
        let all = self.entries.iter().filter(|e| e.report.unfinished());
        all.map(|e| e.report.id).collect()
    }
}

pub enum Ask {
    Read,
    Dismiss(Vec<u64>),
}

/// Start the reader. It sends the records when they change.
pub fn watch(
    ctx: egui::Context,
    dir: PathBuf,
    runtime: PathBuf,
    tx: SyncSender<Message>,
) -> SyncSender<Ask> {
    let (asks, rx) = mpsc::sync_channel(4);
    std::thread::spawn(move || {
        let mut now = Records {
            dismissed: storage::dismissed(&dir),
            ..Default::default()
        };
        let mut first = true;
        loop {
            let new = Records::read(&dir, &now, || nerocore_ipc::daemon_runs(&runtime));
            if std::mem::take(&mut first) || new != now {
                now = new;
                if tx.send(Message::Records(now.clone())).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
            match rx.recv_timeout(PERIOD) {
                Ok(Ask::Dismiss(ids)) => {
                    if let Err(e) = storage::dismiss(&dir, &ids) {
                        let text =
                            format!("The card can come back, because this was not saved: {e}");
                        let _ = tx.send(Message::Notice(text));
                        ctx.request_repaint();
                    }
                    now.dismissed = ids;
                }
                Ok(Ask::Read) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    asks
}

pub struct View {
    data: Option<Records>,
    pub open: Option<u64>,
    older: bool,
    hide_names: bool,
}

impl Default for View {
    fn default() -> Self {
        Self {
            data: None,
            open: None,
            older: false,
            // Reports often end up in public.
            hide_names: true,
        }
    }
}

impl View {
    pub fn receive(&mut self, mut new: Records) {
        // It may have been read before the last click on Dismiss.
        if let Some(old) = &self.data {
            new.dismissed.extend(&old.dismissed);
        }
        self.data = Some(new);
    }
}

/// Lines of `name  size  bar`. A full bar is `most` bytes.
fn sizes(ui: &mut Ui, p: Palette, rows: &[(String, String, u64)], most: u64) {
    let most = most.max(1) as f32;
    for (name, text, bytes) in rows {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            ui.label(Text::new(text).strong());
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                ui.add(egui::Label::new(name).truncate());
            });
        });
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), BAR), egui::Sense::hover());
        let bar = rect.with_max_x(rect.left() + (rect.width() * *bytes as f32 / most).max(2.));
        ui.painter().rect_filled(bar, 3., p.blue);
    }
}

/// The largest value on the axis: the next power of two in MiB, so that half
/// of it is a round number, too.
fn axis(points: &[Point]) -> u64 {
    let most = points.iter().filter_map(|p| p.available_bytes).max();
    most.unwrap_or(0)
        .div_ceil(1 << 20)
        .max(64)
        .next_power_of_two()
        << 20
}

/// Whether nothing is known between two points. Long records have fewer
/// points, so this depends on their usual distance.
fn gap(points: &[Point]) -> u64 {
    let mut steps: Vec<_> = points
        .windows(2)
        .map(|w| w[1].unix_seconds.saturating_sub(w[0].unix_seconds))
        .collect();
    steps.sort_unstable();
    steps.get(steps.len() / 2).map_or(30, |s| (s * 4).max(30))
}

fn chart(ui: &mut Ui, p: Palette, r: &IncidentReport) {
    use egui::{Align2, FontId, Stroke, pos2};
    let points = &r.chart;
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return;
    };
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), CHART), egui::Sense::hover());
    let area = egui::Rect::from_min_max(
        rect.min + Vec2::new(4., 10.),
        rect.max - Vec2::new(70., 21.),
    );
    let span = last.unix_seconds.saturating_sub(first.unix_seconds);
    if area.width() < 50. || span == 0 {
        return;
    }
    let painter = ui.painter_at(rect);
    let font = FontId::proportional(12.);
    let max = axis(points);
    for i in 0..=2 {
        let y = area.bottom() - area.height() * i as f32 / 2.;
        painter.hline(area.x_range(), y, Stroke::new(1_f32, p.border));
        painter.text(
            pos2(area.right() + 8., y),
            Align2::LEFT_CENTER,
            short(max / 2 * i),
            font.clone(),
            p.dim,
        );
    }
    let x = |t: u64| {
        let part = t.saturating_sub(first.unix_seconds) as f32 / span as f32;
        area.left() + area.width() * part.min(1.)
    };
    for (t, align) in [
        (first.unix_seconds, Align2::LEFT_BOTTOM),
        (last.unix_seconds, Align2::RIGHT_BOTTOM),
    ] {
        painter.text(
            pos2(x(t), rect.bottom()),
            align,
            clock_seconds(t, &utc_offset),
            font.clone(),
            p.dim,
        );
    }
    let pos = |t: u64, bytes: u64| {
        pos2(
            x(t),
            area.bottom() - area.height() * (bytes as f32 / max as f32).clamp(0., 1.),
        )
    };
    let gap = gap(points);
    let mut before: Option<(u64, egui::Pos2)> = None;
    for point in points {
        let Some(bytes) = point.available_bytes else {
            before = None;
            continue;
        };
        let at = pos(point.unix_seconds, bytes);
        match before {
            Some((t, from)) if point.unix_seconds.saturating_sub(t) <= gap => {
                painter.line_segment([from, at], Stroke::new(2_f32, p.blue));
            }
            _ => {
                painter.circle_filled(at, 2., p.blue);
            }
        }
        before = Some((point.unix_seconds, at));
    }
    if let Some(low) = r.lowest {
        let at = pos(low.unix_seconds, low.available_bytes);
        painter.circle_filled(at, 6., p.card);
        painter.circle_filled(at, 4., p.blue);
        let text = format!("Lowest {}", short(low.available_bytes));
        let label = painter.layout_no_wrap(text, font, p.text);
        let width = label.size().x;
        let left = (at.x - width / 2.).clamp(area.left(), area.right() - width);
        // Above the line, not across it.
        let line = points.iter().filter_map(|q| {
            let x = x(q.unix_seconds);
            (left - 4. ..=left + width + 4.)
                .contains(&x)
                .then_some(pos(q.unix_seconds, q.available_bytes?).y)
        });
        let top = line.fold(at.y, f32::min) - label.size().y - 6.;
        painter.galley(pos2(left, top.max(rect.top())), label, p.text);
    }
    if let Some(cursor) = response.hover_pos()
        && let Some(point) = points.iter().min_by(|a, b| {
            let away = |q: &Point| (x(q.unix_seconds) - cursor.x).abs();
            away(a).total_cmp(&away(b))
        })
    {
        painter.vline(x(point.unix_seconds), area.y_range(), (1., p.dim));
        response.on_hover_text(format!(
            "{}  ·  {} available  ·  {:?}",
            clock_seconds(point.unix_seconds, &utc_offset),
            point.available_bytes.map_or("unknown".into(), short),
            point.level
        ));
    }
}

fn row(ui: &mut Ui, p: Palette, entry: &Entry, open: bool) -> egui::Response {
    let r = &entry.report;
    let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), ROW));
    // A fixed id keeps the keyboard focus when another record opens.
    let response = ui.interact(
        rect,
        egui::Id::new(("incident", r.id)),
        egui::Sense::click(),
    );
    let label = format!("{}  ·  {}", entry.when, r.title());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, &label)
    });
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
    let painter = ui.painter_at(rect);
    if response.hovered() || open {
        painter.rect_filled(rect, 4., p.raised.gamma_multiply(0.6));
    }
    if response.has_focus() {
        let stroke = egui::Stroke::new(1.5_f32, p.blue);
        painter.rect_stroke(rect, 4., stroke, egui::StrokeKind::Inside);
    }
    let font = egui::FontId::proportional(14.);
    let caret = if open {
        icon::CARET_DOWN
    } else {
        icon::CARET_RIGHT
    };
    let left = rect.left_center() + Vec2::new(8., 0.);
    let used = painter.text(
        left,
        egui::Align2::LEFT_CENTER,
        format!("{caret}  {label}"),
        font.clone(),
        p.text,
    );
    if let Some(low) = r.lowest {
        let text = format!("lowest {}", short(low.available_bytes));
        let galley = painter.layout_no_wrap(text, font, p.dim);
        let at = rect.right_center() - Vec2::new(8. + galley.size().x, galley.size().y / 2.);
        if at.x > used.right() + 12. {
            painter.galley(at, galley, p.dim);
        }
    }
    response
}

/// Everything about one record, below its row.
fn details(ui: &mut Ui, p: Palette, entry: &Entry) {
    let r = &entry.report;
    ui.label(Text::new(&entry.summary).size(16.));
    if r.chart.len() > 1 {
        ui.add_space(4.);
        ui.colored_label(p.dim, "Available RAM");
        chart(ui, p, r);
    }
    // Both lists have one scale, so that their bars can be compared.
    let all = r.largest.iter().map(|a| a.app_bytes);
    let most = all.chain(r.growing.iter().map(|g| g.grown_bytes)).max();
    let most = most.unwrap_or(0);
    let largest = |ui: &mut Ui| {
        let at = r.apps_at.map_or(String::new(), |t| {
            format!(" at {}", clock_seconds(t, &utc_offset))
        });
        ui.colored_label(p.dim, format!("Largest apps{at}"));
        let rows: Vec<_> = r
            .largest
            .iter()
            .map(|a| {
                let name = a.name.clone().unwrap_or_else(|| "Unknown".into());
                (name, about(a.app_bytes, a.estimate), a.app_bytes)
            })
            .collect();
        sizes(ui, p, &rows, most);
    };
    let growing = |ui: &mut Ui| {
        ui.colored_label(p.dim, "Grew the most until then");
        let rows: Vec<_> = r
            .growing
            .iter()
            .map(|g| {
                let name = g.name.as_deref().unwrap_or("Unknown");
                let new = if g.new { ", newly started" } else { "" };
                (
                    format!("{name}  ·  in {}{new}", duration(g.seconds)),
                    about(g.grown_bytes, g.estimate),
                    g.grown_bytes,
                )
            })
            .collect();
        if rows.is_empty() {
            ui.label("No growth was measured.");
        }
        sizes(ui, p, &rows, most);
    };
    if !r.largest.is_empty() {
        ui.add_space(4.);
        if ui.available_width() >= 560. {
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 28.;
                ui.columns(2, |u| {
                    largest(&mut u[0]);
                    growing(&mut u[1]);
                });
            });
        } else {
            largest(ui);
            growing(ui);
        }
    }
    if !entry.events.is_empty() {
        ui.add_space(4.);
        ui.colored_label(p.dim, "Ended or asked to close");
        for (time, text) in &entry.events {
            ui.label(format!("{time}  ·  {text}"));
        }
    }
    ui.add_space(4.);
    egui::Grid::new(("facts", r.id))
        .num_columns(2)
        .spacing([16., 5.])
        .show(ui, |ui| {
            for (what, value) in &entry.facts {
                ui.colored_label(p.dim, *what);
                ui.label(value);
                ui.end_row();
            }
        });
    for note in &entry.notes {
        ui.colored_label(p.dim, note);
    }
}

impl App {
    pub(super) fn records(&mut self, ui: &mut Ui) {
        let p = self.p;
        let recording = self.saved.incidents.enabled;
        let online = self.online();
        let (mut turn_on, mut copied) = (false, false);
        let view = &mut self.records;
        automation::section(ui, p, "What happened?", "", |ui| {
            let mut offer = |ui: &mut Ui| {
                let button = egui::Button::new("Turn on recording…");
                turn_on = ui
                    .add_enabled(online, button)
                    .on_disabled_hover_text("Requires a connected daemon")
                    .clicked();
            };
            let Some(data) = &view.data else {
                ui.colored_label(p.dim, "Reading the records");
                return;
            };
            if let Some(e) = &data.error {
                ui.colored_label(p.red, format!("The records could not be read: {e}"));
            }
            if data.unreadable > 0 {
                let text = format!("Records that could not be read: {}", data.unreadable);
                ui.colored_label(p.yellow, text);
            }
            if data.entries.is_empty() {
                if recording {
                    ui.label("Recording is on. No memory shortage has been recorded yet.");
                } else {
                    ui.label(format!("Recording is off. {ABOUT}"));
                    offer(ui);
                }
                return;
            }
            let opened = |e: &Arc<Entry>| Some(e.report.id) == view.open;
            let all = view.older || data.entries.iter().skip(FIRST).any(opened);
            let shown = if all { data.entries.len() } else { FIRST };
            let mut open = view.open;
            for entry in data.entries.iter().take(shown) {
                let id = entry.report.id;
                if row(ui, p, entry, view.open == Some(id)).clicked() {
                    open = (open != Some(id)).then_some(id);
                }
                if view.open != Some(id) {
                    continue;
                }
                ui.indent(("record", id), |ui| {
                    details(ui, p, entry);
                    ui.add_space(4.);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Copy report").clicked() {
                            let mut report = entry.report.clone();
                            if view.hide_names {
                                report.hide_names();
                            }
                            ui.ctx()
                                .copy_text(report.text(&utc_offset, view.hide_names));
                            copied = true;
                        }
                        ui.checkbox(&mut view.hide_names, "Hide app names");
                        ui.colored_label(p.dim, "in the copy, for example for a public bug report");
                    });
                });
            }
            view.open = open;
            let hidden = data.entries.len().saturating_sub(shown);
            if hidden > 0 && ui.button(format!("Show {hidden} older")).clicked() {
                view.older = true;
            }
            if recording {
                ui.colored_label(
                    p.dim,
                    "Records stay on this computer for at most 30 days. To delete them now, run: nerocore incidents delete",
                );
            } else {
                ui.label("Recording is off, so new shortages are not recorded.");
                offer(ui);
            }
        });
        if copied {
            let text = if self.records.hide_names {
                "Report copied without app names."
            } else {
                "Report copied. It contains app names."
            };
            self.notify(text, false);
        }
        if turn_on {
            self.turn_on_recording();
        }
    }

    /// Ask for confirmation first, which explains what is stored.
    fn turn_on_recording(&mut self) {
        if self.draft == self.saved {
            let mut config = self.saved.clone();
            config.incidents.enabled = true;
            self.submit(config);
        } else {
            // Saving would mix it with the other edits.
            self.draft.incidents.enabled = true;
            self.notify(
                "Turned on in the draft with your other unsaved changes. Save in Settings to apply.",
                false,
            );
        }
    }

    /// The card about a shortage nobody saw the end of. It stays until the
    /// user answers it, and never comes back for the same record.
    pub(super) fn earlier_shortage(&mut self, ui: &mut Ui) {
        let p = self.p;
        let Some(data) = &mut self.records.data else {
            return;
        };
        let Some(entry) = data.untold().cloned() else {
            return;
        };
        let (mut see, mut dismiss) = (false, false);
        p.card().stroke((1., p.yellow)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let what = match entry.report.ended {
                Some(How::Restarted) => "The PC restarted during a memory shortage",
                Some(How::DaemonLost) => "NeroCore stopped unexpectedly during a memory shortage",
                _ => "The record of a memory shortage stops early",
            };
            let title = Text::new(format!("{}  {what}", icon::WARNING));
            ui.label(title.size(16.).strong());
            ui.colored_label(p.dim, &entry.when);
            ui.label(&entry.summary);
            ui.horizontal(|ui| {
                see = ui.button("See what happened").clicked();
                dismiss = ui.button("Dismiss").clicked();
            });
        });
        if see || dismiss {
            data.dismissed = data.told();
            // Without the reader, it is only gone until the window closes.
            let _ = self
                .client
                .records
                .try_send(Ask::Dismiss(data.dismissed.clone()));
        }
        if see {
            self.records.open = Some(entry.report.id);
            self.page = 3;
        }
    }
}

#[cfg(test)]
#[path = "records_tests.rs"]
pub mod tests;
