//! "Where did my RAM go?": the Dashboard card that explains all RAM.
use super::*;
use nerocore_engine::{
    breakdown::{Breakdown, Group, Kind, RamFolders, Report},
    metrics::Unavailable,
};

/// The shortest time between an answer and the next request. Shorter than the
/// time between two samples, so that the totals follow the cards above.
const PERIOD: Duration = Duration::from_millis(1500);
/// The same in low-resource mode.
const LOW_PERIOD: Duration = Duration::from_secs(15);
/// Folders listed below files in RAM.
const FOLDERS: usize = 5;
const BAR: f32 = 40.;
const GAP: f32 = 2.;
/// A group with any memory stays visible, however small its share.
const MIN_SEGMENT: f32 = 3.;
const ROW: f32 = look::TARGET;

/// Why the newest answer has no figures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Problem {
    Missing(Unavailable),
    NoAnswer,
}
const UNSUPPORTED: Problem = Problem::Missing(Unavailable::Unsupported);

#[derive(Default)]
pub struct View {
    /// The newest figures and when they arrived.
    report: Option<(Instant, Box<Report>)>,
    problem: Option<Problem>,
    /// The last request or its answer, whichever is later.
    last: Option<Instant>,
    waiting: bool,
    /// The user asked for new data.
    hurry: bool,
    open: Option<Kind>,
}

impl View {
    /// Ask again soon, but never within [`PERIOD`].
    pub fn refresh(&mut self) {
        self.hurry = true;
    }

    /// A new daemon may be able to answer when the old one could not. The
    /// figures describe the computer, so they stay until they are old.
    pub fn restarted(&mut self) {
        self.problem = None;
    }

    pub fn receive(&mut self, at: Instant, answer: Option<Metric<Box<Report>>>) {
        self.waiting = false;
        self.last = Some(at);
        self.problem = match answer {
            Some(Metric::Value(report)) => {
                self.report = Some((at, report));
                None
            }
            Some(Metric::Missing(reason)) => Some(Problem::Missing(reason)),
            None => Some(Problem::NoAnswer),
        };
        if self.problem == Some(UNSUPPORTED) {
            self.report = None;
        }
    }

    fn due(&self, now: Instant, low: bool) -> bool {
        let period = if low && !self.hurry {
            LOW_PERIOD
        } else {
            PERIOD
        };
        !self.waiting
            // Asking the same daemon again cannot help.
            && (self.hurry || self.problem != Some(UNSUPPORTED))
            && self
                .last
                .is_none_or(|t| now.saturating_duration_since(t) >= period)
    }

    /// The age of figures that several requests should have replaced.
    /// `interval` is the time between samples, which draw the frames that ask.
    fn old(&self, now: Instant, low: bool, interval: Duration) -> Option<Duration> {
        let age = now.saturating_duration_since(self.report.as_ref()?.0);
        let limit = if low { LOW_PERIOD } else { PERIOD } * 3 + interval * 2;
        (age > limit).then_some(age)
    }
}

/// Where each group is in a bar of this width. Groups without a size or
/// without memory have no segment. Small ones are widened at the expense of
/// the large ones, so the segments always fill the bar.
fn segments(b: &Breakdown, width: f32) -> Vec<(Kind, egui::Rangef)> {
    let parts: Vec<(Kind, f32)> = b
        .groups
        .iter()
        .filter_map(|g| match g.bytes {
            Metric::Value(n @ 1..) => Some((g.kind, n as f32)),
            _ => None,
        })
        .collect();
    let free = width - GAP * parts.len().saturating_sub(1) as f32;
    if free < MIN_SEGMENT * parts.len() as f32 {
        return Vec::new();
    }
    // Widening one segment can push another below the minimum.
    let mut small = vec![false; parts.len()];
    let scale = loop {
        let (mut space, mut bytes) = (free, 0.);
        for ((_, n), small) in parts.iter().zip(&small) {
            if *small {
                space -= MIN_SEGMENT;
            } else {
                bytes += n;
            }
        }
        let scale = space / bytes;
        let mut changed = false;
        for ((_, n), small) in parts.iter().zip(&mut small) {
            if !*small && n * scale < MIN_SEGMENT {
                *small = true;
                changed = true;
            }
        }
        if !changed {
            break scale;
        }
    };
    let mut x = 0.;
    parts
        .iter()
        .zip(small)
        .map(|((kind, n), small)| {
            let w = if small { MIN_SEGMENT } else { n * scale };
            let range = egui::Rangef::new(x, x + w);
            x += w + GAP;
            (*kind, range)
        })
        .collect()
}

/// The size and share of a group, or why it has none.
fn amount(b: &Breakdown, g: &Group) -> (String, String) {
    match g.bytes {
        Metric::Value(n) => {
            let share = b.percent(n);
            let share = if n > 0 && share < 0.05 {
                "<0.1%".into()
            } else {
                format!("{share:.1}%")
            };
            (size(Some(n)), share)
        }
        Metric::Missing(reason) => {
            let why = match reason {
                Unavailable::Unsupported | Unavailable::NotCollected => "Not reported",
                Unavailable::PermissionDenied => "No permission",
                _ => "Could not be read",
            };
            (why.into(), "—".into())
        }
    }
}

impl App {
    pub(super) fn ram(&mut self, ui: &mut Ui) {
        let p = self.p;
        let now = Instant::now();
        let low = self.saved.ui.low_resource;
        let offline = !self.offline.is_empty();
        let interval = self
            .status
            .as_ref()
            .map_or(Duration::ZERO, |s| Duration::from_millis(s.interval_ms));
        let old = self.ram.old(now, low, interval);
        let minimized = ui.input(|i| i.viewport().minimized == Some(true));
        if !offline && !minimized && self.ram.due(now, low) {
            let soon = self.ram.hurry || old.is_some() || self.ram.report.is_none();
            // When the worker is busy, the next frame tries again.
            if self.client.jobs.try_send(Job::Memory { soon }).is_ok() {
                self.ram.waiting = true;
                self.ram.hurry = false;
                self.ram.last = Some(now);
            }
        }
        ui.scope(|ui| {
            ui.set_width(ui.available_width());
            ui.label(Text::new("Where did my RAM go?").size(look::HEAD));
            let View {
                report,
                problem,
                open,
                ..
            } = &mut self.ram;
            let Some((_, report)) = report else {
                let text = match problem {
                    Some(UNSUPPORTED) => "Not available on this system.".into(),
                    _ if offline => "Shown when the monitoring daemon is connected.".into(),
                    Some(Problem::Missing(reason)) => {
                        format!("The daemon could not measure this ({reason:?}). Trying again.")
                    }
                    Some(Problem::NoAnswer) => "The daemon did not answer. Trying again.".into(),
                    None => "Measuring…".into(),
                };
                ui.colored_label(p.dim, text);
                return;
            };
            // One line in every state, so the list below does not move.
            if offline {
                ui.colored_label(p.yellow, "Last observed, not current.");
            } else if let Some(age) = old {
                ui.colored_label(
                    p.yellow,
                    format!("Measured {}s ago. Waiting for new figures.", age.as_secs()),
                );
            } else {
                ui.colored_label(
                    p.dim,
                    "File cache is useful. It is given back when apps need RAM.",
                );
            }
            let unfolded = ui.data(|d| d.get_temp(look::fold_id("ram")));
            let card = Card {
                p,
                current: !offline && old.is_none(),
                all: unfolded.unwrap_or_default(),
                report,
            };
            if card.bar(ui, open) {
                ui.data_mut(|d| d.insert_temp(look::fold_id("ram"), true));
            }
            if !card.all {
                card.three(ui);
            }
            let b = &report.memory;
            let split = b.groups.partition_point(|g| !g.kind.available());
            let (used, available) = b.groups.split_at(split);
            let used = ("In use", b.in_use_bytes, used);
            let available = ("Available", b.available_bytes, available);
            let name = ["All parts", "Every group of memory, with an explanation"];
            look::fold(ui, p, "ram", name, |ui| {
                ui.spacing_mut().item_spacing.y = 2.;
                // Below this width the longest label would be cut in two columns.
                if ui.available_width() < 800. {
                    card.side(ui, used, open);
                    ui.add_space(6.);
                    card.side(ui, available, open);
                } else {
                    ui.columns(2, |cols| {
                        card.side(&mut cols[0], used, open);
                        card.side(&mut cols[1], available, open);
                    });
                }
            });
        });
    }
}

fn toggle(open: &mut Option<Kind>, kind: Kind) {
    *open = (*open != Some(kind)).then_some(kind);
}

struct Card<'a> {
    p: Palette,
    /// Old figures are dimmed so they are not read as current.
    current: bool,
    /// The list with a colour for each group is open. Otherwise there are only
    /// three parts: apps, the rest that is in use, and what is available.
    all: bool,
    report: &'a Report,
}

impl Card<'_> {
    fn fill(&self, kind: Kind) -> Color {
        let color = match kind {
            _ if self.all => self.p.ram(kind),
            Kind::Apps => self.p.blue,
            _ if kind.available() => self.p.raised,
            _ => self.p.edge,
        };
        if self.current {
            color
        } else {
            color.gamma_multiply(0.5)
        }
    }

    fn mark(&self, painter: &egui::Painter, rect: egui::Rect, kind: Kind) {
        painter.rect_filled(rect, 0., self.fill(kind));
        if self.all && kind == Kind::Free {
            // Free recedes, so an outline keeps its edge visible.
            let stroke = egui::Stroke::new(1_f32, self.p.dim);
            painter.rect_stroke(rect, 0., stroke, egui::StrokeKind::Inside);
        }
    }

    /// Names and sizes of the three parts of the short bar.
    fn three(&self, ui: &mut Ui) {
        let p = self.p;
        let b = &self.report.memory;
        let apps = b.groups.iter().find(|g| g.kind == Kind::Apps);
        let apps = apps.and_then(|g| val(g.bytes)).unwrap_or(0);
        let rest = b.in_use_bytes.saturating_sub(apps);
        let ink = if self.current { p.text } else { p.dim };
        ui.columns(3, |cols| {
            for (ui, (kind, name, bytes)) in cols.iter_mut().zip([
                (Kind::Apps, "Apps", apps),
                (Kind::Kernel, "Other in use", rest),
                (Kind::Free, "Available", b.available_bytes),
            ]) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().interact_size.y = 20.;
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 0., self.fill(kind));
                    let line = egui::Stroke::new(1_f32, p.edge);
                    ui.painter()
                        .rect_stroke(rect, 0., line, egui::StrokeKind::Inside);
                    ui.colored_label(p.dim, name);
                });
                ui.label(Text::new(size(Some(bytes))).size(look::TITLE).color(ink));
            }
        });
    }

    /// The segments in the order of the list. The open one is taller. Returns
    /// whether one was clicked.
    fn bar(&self, ui: &mut Ui, open: &mut Option<Kind>) -> bool {
        // Not a stop for the Tab key: the rows below do the same.
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), BAR), egui::Sense::CLICK);
        let mut parts = segments(&self.report.memory, rect.width());
        if !self.all {
            // Apps, the rest that is in use, and what is available.
            let part = |k: Kind| (k == Kind::Apps, k.available());
            parts.dedup_by(|next, first| {
                let same = part(next.0) == part(first.0);
                if same {
                    first.1.max = next.1.max;
                }
                same
            });
        }
        // The nearest segment, so that small ones can be pointed at.
        let away = |r: egui::Rangef, x: f32| (r.min - x).max(x - r.max);
        let pointed = response.hover_pos().and_then(|at| {
            let x = at.x - rect.left();
            parts
                .iter()
                .min_by(|a, b| away(a.1, x).total_cmp(&away(b.1, x)))
                .map(|s| s.0)
        });
        for (kind, x) in parts {
            let lifted = self.all && (*open == Some(kind) || pointed == Some(kind));
            let part = egui::Rect::from_x_y_ranges(
                rect.left() + x.min..=rect.left() + x.max,
                rect.y_range().shrink(if lifted { 0. } else { 4. }),
            );
            self.mark(ui.painter(), part, kind);
        }
        if !self.all {
            let clicked = response.clicked();
            response.on_hover_text("Show all parts");
            return clicked;
        }
        if let Some(kind) = pointed {
            let clicked = response.clicked();
            if clicked {
                toggle(open, kind);
            }
            let b = &self.report.memory;
            if let Some(g) = b.groups.iter().find(|g| g.kind == kind) {
                let (size, share) = amount(b, g);
                response.on_hover_text(format!("{}  ·  {size}  ·  {share}", kind.label()));
            }
            return clicked;
        }
        false
    }

    /// A title with the total of the groups below it. The same figures as
    /// "RAM in use" and "Available RAM" in the details.
    fn side(
        &self,
        ui: &mut Ui,
        (title, bytes, groups): (&str, u64, &[Group]),
        open: &mut Option<Kind>,
    ) {
        let p = self.p;
        let ink = if self.current { p.text } else { p.dim };
        let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), ROW));
        let put = |x: f32, align: egui::Align2, text: String, color: Color| {
            let font = egui::FontId::proportional(look::BODY);
            ui.painter()
                .text(egui::pos2(x, rect.center().y), align, text, font, color);
        };
        let share = format!("{:.1}%", self.report.memory.percent(bytes));
        put(
            rect.left() + 6.,
            egui::Align2::LEFT_CENTER,
            title.into(),
            ink,
        );
        put(
            rect.right() - 64.,
            egui::Align2::RIGHT_CENTER,
            size(Some(bytes)),
            ink,
        );
        put(rect.right() - 8., egui::Align2::RIGHT_CENTER, share, p.dim);
        let line = egui::Stroke::new(1_f32, p.border);
        ui.painter().hline(rect.x_range(), rect.bottom(), line);
        self.list(ui, groups, open);
    }

    fn list(&self, ui: &mut Ui, groups: &[Group], open: &mut Option<Kind>) {
        for g in groups {
            if self.row(ui, g, *open == Some(g.kind)).clicked() {
                toggle(open, g.kind);
            }
            if *open == Some(g.kind) {
                let margin = egui::Margin {
                    left: 24,
                    right: 6,
                    bottom: 6,
                    ..Default::default()
                };
                egui::Frame::new()
                    .inner_margin(margin)
                    .show(ui, |ui| self.details(ui, g));
            }
        }
    }

    fn row(&self, ui: &mut Ui, g: &Group, open: bool) -> egui::Response {
        let p = self.p;
        let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), ROW));
        // A fixed id keeps the keyboard focus when another row closes.
        let id = egui::Id::new(("ram", g.kind));
        let response = ui.interact(rect, id, egui::Sense::click());
        let label = g.kind.label();
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, label)
        });
        look::row_back(ui, p, rect, &response, open);
        let painter = ui.painter();
        let y = rect.center().y;
        let swatch =
            egui::Rect::from_center_size(egui::pos2(rect.left() + 12., y), Vec2::splat(12.));
        let (size, share) = amount(&self.report.memory, g);
        let known = matches!(g.bytes, Metric::Value(_));
        if known {
            self.mark(painter, swatch, g.kind);
        }
        let ink = if self.current { p.text } else { p.dim };
        let text = |text: String, color, width| {
            egui::WidgetText::from(Text::new(text).size(look::BODY).color(color)).into_galley(
                ui,
                Some(egui::TextWrapMode::Truncate),
                width,
                egui::FontSelection::Default,
            )
        };
        let put = |x: f32, galley: Arc<egui::Galley>| {
            painter.galley(egui::pos2(x, y - galley.size().y / 2.), galley, ink);
        };
        let share = text(share, p.dim, f32::INFINITY);
        put(rect.right() - 8. - share.size().x, share);
        let size = text(size, if known { ink } else { p.dim }, f32::INFINITY);
        let end = rect.right() - 64. - size.size().x;
        put(end, size);
        let caret = if open {
            icon::CARET_DOWN
        } else {
            icon::CARET_RIGHT
        };
        let start = rect.left() + 26.;
        let label = text(format!("{caret}  {label}"), ink, end - 10. - start);
        let cut = label.elided;
        put(start, label);
        if cut {
            response.on_hover_text(g.kind.label())
        } else {
            response
        }
    }

    fn details(&self, ui: &mut Ui, g: &Group) {
        let p = self.p;
        let b = &self.report.memory;
        let note = |ui: &mut Ui, text: String| ui.colored_label(p.dim, text);
        ui.label(g.kind.explanation());
        if let Metric::Missing(_) = g.bytes {
            note(
                ui,
                "Its size is not known, so its memory is counted as Other.".into(),
            );
        }
        match g.kind {
            Kind::SharedMemory => match &self.report.folders {
                Metric::Value(f) => self.folders(ui, f),
                Metric::Missing(reason) => {
                    note(
                        ui,
                        format!("The folders in RAM could not be read ({reason:?})."),
                    );
                }
            },
            // Memory counted twice is taken off Free first.
            Kind::Free if b.excess_bytes > 0 => {
                note(
                    ui,
                    format!(
                        "Memory moved while it was being measured. {} counted twice was taken off again.",
                        size(Some(b.excess_bytes))
                    ),
                );
            }
            Kind::Other => {
                for (n, what) in [
                    (b.graphics_bytes, "is reported by graphics drivers"),
                    (b.huge_pages_bytes, "is set aside as huge pages"),
                ] {
                    if let Metric::Value(n @ 1..) = n {
                        note(ui, format!("{} of it {what}.", size(Some(n))));
                    }
                }
                if !b.missing.is_empty() {
                    let names: Vec<_> = b.missing.iter().map(|m| m.name.as_str()).collect();
                    note(
                        ui,
                        format!(
                            "This system does not report {}. That memory is counted as Other.",
                            names.join(", ")
                        ),
                    );
                }
            }
            _ => {}
        }
    }

    /// Paths can contain user names, so they appear only in the open row.
    fn folders(&self, ui: &mut Ui, f: &RamFolders) {
        let p = self.p;
        if f.largest.is_empty() {
            ui.colored_label(p.dim, "No folder in RAM with files was found.");
        } else {
            ui.colored_label(
                p.dim,
                "Largest folders. Some of their files may be in swap.",
            );
        }
        for folder in f.largest.iter().take(FOLDERS) {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                ui.label(size(Some(folder.bytes)));
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                    let path = folder.path.escape_debug().to_string();
                    ui.add(egui::Label::new(path).truncate());
                });
            });
        }
        let more = f.largest.len().saturating_sub(FOLDERS) + f.omitted as usize;
        if more > 0 {
            ui.colored_label(p.dim, format!("Smaller folders not shown: {more}."));
        }
        if f.unchecked > 0 {
            ui.colored_label(
                p.dim,
                format!("Folders that could not be checked: {}.", f.unchecked),
            );
        }
    }
}

#[cfg(test)]
#[path = "ram_tests.rs"]
pub mod tests;
