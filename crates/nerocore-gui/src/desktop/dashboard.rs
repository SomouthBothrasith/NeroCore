use super::*;
use nerocore_engine::prediction::commit_remaining;
pub(super) const RANGES: [(&str, u64); 5] = [
    ("1 min", 60),
    ("5 min", 300),
    ("15 min", 900),
    ("1 hr", 3600),
    ("24 hr", 86400),
];
pub(super) fn ranges(ui: &mut Ui, p: Palette, range: &mut usize, history: bool) {
    if !history && *range == 4 {
        *range = 3;
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.;
        let mut order: Vec<usize> = (0..RANGES.len()).collect();
        if ui.layout().prefer_right_to_left() {
            order.reverse();
        }
        for i in order {
            let enabled = i != 4 || history;
            if look::choice(ui, p, *range == i, enabled, RANGES[i].0)
                .on_disabled_hover_text("Enable history to retain a full day")
                .clicked()
            {
                *range = i;
            }
        }
    });
}

/// A card title with the range selector on the right, or below when narrow.
pub(super) fn titled_ranges(
    ui: &mut Ui,
    p: Palette,
    title: Text,
    range: &mut usize,
    history: bool,
) {
    if ui.available_width() < 490. {
        ui.label(title);
        ranges(ui, p, range, history);
    } else {
        ui.horizontal(|ui| {
            ui.label(title);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ranges(ui, p, range, history)
            });
        });
    }
}
pub(super) fn series(
    h: &HistoryPage,
    live: &VecDeque<(u64, f32)>,
    range: usize,
    now: u64,
) -> Vec<(u64, f32)> {
    let start = now.saturating_sub(RANGES[range].1);
    let mut points = Vec::with_capacity(h.timeline.len() + live.len());
    if h.enabled {
        for r in &h.timeline {
            if r.unix_seconds >= start
                && r.unix_seconds <= now
                && let Some(n) = r.utilization_bps
            {
                points.push((r.unix_seconds, n as f32 / 100.));
            }
        }
    }
    points.extend(
        live.iter()
            .copied()
            .filter(|(t, _)| *t >= start && *t <= now),
    );
    points.sort_by_key(|v| v.0);
    points.dedup_by_key(|v| v.0);
    points
}
/// How many parts the time axis has, so that each is a round number.
fn steps(seconds: u64, width: f32) -> u64 {
    match seconds {
        _ if width < 300. => 2,
        300 | 900 => 5,
        _ => 4,
    }
}

fn ago_label(ago: u64) -> String {
    match ago {
        0 => "Now".into(),
        1..120 if !ago.is_multiple_of(60) => format!("-{ago} s"),
        1..5400 if !ago.is_multiple_of(3600) => format!("-{} min", (ago + 30) / 60),
        _ => format!("-{} h", (ago + 1800) / 3600),
    }
}

pub(super) fn plot(
    ui: &mut Ui,
    p: Palette,
    points: &[(u64, f32)],
    seconds: u64,
    height: f32,
    unit: &str,
    max: f32,
) {
    use egui::{Align2, FontId, Stroke, pos2};
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), height),
        egui::Sense::hover(),
    );
    let area = egui::Rect::from_min_max(
        rect.min + Vec2::new(0., 10.),
        rect.max - Vec2::new(57., 21.),
    );
    if area.width() < 50. {
        return;
    }
    let painter = ui.painter_at(rect);
    let font = FontId::proportional(look::SMALL);
    for i in 0..=4 {
        let f = i as f32 / 4.;
        let y = area.bottom() - area.height() * f;
        painter.hline(area.x_range(), y, Stroke::new(1_f32, p.border));
        painter.text(
            pos2(area.right() + 8., y),
            Align2::LEFT_CENTER,
            format!("{:.0}{unit}", max * f),
            font.clone(),
            p.dim,
        );
    }
    let now = wall();
    let start = now.saturating_sub(seconds);
    let xpos = |t: u64| {
        area.left() + area.width() * (t.saturating_sub(start) as f32 / seconds as f32).min(1.)
    };
    let steps = steps(seconds, area.width());
    for i in 0..=steps {
        let ago = seconds * (steps - i) / steps;
        let label = ago_label(ago);
        painter.text(
            pos2(xpos(now - ago), rect.bottom()),
            if i == 0 {
                Align2::LEFT_BOTTOM
            } else {
                Align2::CENTER_BOTTOM
            },
            label,
            font.clone(),
            p.dim,
        );
    }
    if points.is_empty() {
        painter.text(
            area.center() - Vec2::new(0., area.height() / 8.),
            Align2::CENTER_CENTER,
            "Waiting for measurements",
            font,
            p.dim,
        );
        return;
    }
    let pos = |(t, v): (u64, f32)| {
        pos2(
            xpos(t),
            area.bottom() - area.height() * (v / max).clamp(0., 1.),
        )
    };
    let mut mesh = egui::Mesh::default();
    let below = p.blue.gamma_multiply(0.15);
    for (i, &q) in points.iter().enumerate() {
        let point = pos(q);
        mesh.colored_vertex(point, below);
        mesh.colored_vertex(pos2(point.x, area.bottom()), below);
        if i > 0 && q.0.saturating_sub(points[i - 1].0) <= 125 {
            let j = 2 * i as u32;
            mesh.add_triangle(j - 2, j - 1, j);
            mesh.add_triangle(j - 1, j, j + 1);
            painter.line_segment([pos(points[i - 1]), point], Stroke::new(2_f32, p.blue));
        } else {
            painter.circle_filled(point, 2., p.blue);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
    if let Some(&last) = points.last() {
        painter.circle_filled(pos(last), 3.5, p.blue);
    }
    if let Some(cursor) = response.hover_pos()
        && let Some(&q) = points
            .iter()
            .min_by_key(|(t, _)| (xpos(*t) - cursor.x).abs() as u32)
    {
        painter.vline(pos(q).x, area.y_range(), (1., p.dim));
        response.on_hover_text(format!("{:.1}{unit}  ·  {}", q.1, history::when(now, q.0)));
    }
}
pub(super) fn event_text(r: &Record) -> String {
    match r.event {
        Event::Recovery {
            target,
            action,
            outcome,
        } => format!(
            "PID {}  ·  {}  ·  {}",
            target.pid,
            action.map_or("Review", dialogs::action_name),
            history::outcome_name(outcome)
        ),
        Event::Growth {
            identity,
            score,
            from_bytes,
            to_bytes,
            ..
        } => format!(
            "PID {} · Growth score {score} · {} to {}",
            identity.pid,
            size(Some(from_bytes)),
            size(Some(to_bytes))
        ),
        Event::Guard {
            target,
            kill,
            outcome,
            processes,
        } => format!(
            "Freeze guard  ·  PID {}  ·  {}{}  ·  {}",
            target.pid,
            if kill { "Kill" } else { "Close request" },
            if processes > 1 {
                format!(" of its application ({processes} processes)")
            } else {
                String::new()
            },
            history::outcome_name(outcome)
        ),
        Event::BudgetWarning { target } => format!("Budget reached · PID {}", target.pid),
        Event::Transition { from } => format!("{from:?} {} {:?}", icon::ARROW_RIGHT, r.level),
        other => format!("{other:?}"),
    }
}
/// The height of a row of "Largest apps": its text and the bar below.
const APP: f32 = 54.;

const SPACE: f32 = 22.;
/// A window that is as high as a new one, or lower.
fn low(ctx: &egui::Context) -> bool {
    ctx.content_rect().height() < 860.
}
/// The edge of the panel with the answer, and the space between its parts.
const PANEL: f32 = 34.;
const GAP: f32 = 22.;

/// Keep a height for the next frame, which comes at once if it is another one.
fn remember(ui: &Ui, id: egui::Id, height: f32) {
    let last = ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or(id, 0.), height));
    if (last - height).abs() > 1. {
        ui.ctx().request_repaint();
    }
}

/// A title on the open page, without a card.
fn heading(text: &str) -> Text {
    Text::new(text).size(look::HEAD)
}

/// Where a button of the answer leads. Never further than to a page.
enum Go {
    App(usize),
    Apps,
}

/// What the panel with the answer shows, taken from the window before drawing.
struct Answer {
    verdict: verdict::Verdict,
    level: Option<Level>,
    used: Option<f32>,
    app: Option<(usize, String)>,
    closing: Option<&'static str>,
    /// The colour of a shortage.
    warning: Option<Color>,
    p: Palette,
}

impl Answer {
    fn new(app: &App) -> Self {
        let p = app.p;
        let facts = app.facts();
        let level = facts.level.filter(|_| facts.online);
        let alarm = p.alarm(level);
        let latest = app.status.as_ref().and_then(|s| s.latest);
        let largest = app.largest().map(|(i, a)| {
            let name = val(a.name.clone()).unwrap_or_else(|| "the largest app".into());
            (i, processes::shorten(&name, 22))
        });
        Self {
            verdict: verdict::verdict(facts),
            level,
            used: latest
                .and_then(|s| val(s.data.utilization_bps))
                .map(|n| f32::from(n) / 10_000.),
            app: largest.filter(|_| alarm.is_some()),
            closing: alarm.map(|_| app.closing_now().sentence()),
            warning: alarm,
            p,
        }
    }

    fn size(&self, room: f32) -> f32 {
        if self.warning.is_some() || room > 560. {
            look::LOUD
        } else {
            look::ANSWER
        }
    }

    fn gauge(&self, ui: &Ui, rect: egui::Rect) {
        use egui::{Align2, FontId};
        let p = self.p;
        let known = self.level.is_some();
        let mut figure = p.text;
        let mut ink = seal::Ink {
            // Bone or ink while all is well. The crimson is only its frame.
            band: if known { p.blue } else { p.edge },
            track: p.raised,
            disc: if known { p.accent } else { p.edge },
            plate: p.hero,
            locks: p.hero,
            width: 0.115,
            parts: 0,
        };
        if let Some(color) = self.warning {
            ink.band = color;
            ink.width = 0.15;
        }
        // The ring breaks and the star is filled. Without colour, too, this is
        // another picture than a high level.
        match self.level {
            Some(Level::Critical) => {
                (ink.plate, figure) = (p.text, p.hero);
                ink.parts = 24;
            }
            Some(Level::Emergency) => {
                (ink.plate, ink.disc, figure) = (p.text, p.hero, p.hero);
                ink.locks = p.text;
                (ink.parts, ink.width) = (12, 0.21);
            }
            _ => {}
        }
        let radius = rect.width() / 2.;
        let painter = ui.painter();
        seal::gauge(
            painter,
            rect.center(),
            radius,
            &ink,
            self.used.unwrap_or(0.),
        );
        // Few sizes, because every size needs its own glyphs in memory.
        let size = match radius {
            ..130. => 40.,
            130. ..230. => 84.,
            _ => 120.,
        };
        let text = self
            .used
            .map_or_else(|| "?".into(), |n| format!("{:.0}%", n * 100.));
        let up = Vec2::new(0., size * 0.12);
        let font = FontId::proportional(size);
        let middle = rect.center() - up;
        painter.text(middle, Align2::CENTER_CENTER, text, font, figure);
        let label = if known { "in use" } else { "not current" };
        let small = if radius > 130. {
            look::TITLE
        } else {
            look::SMALL
        };
        painter.text(
            middle + Vec2::new(0., size * 0.58),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(small),
            if figure == p.text { p.dim } else { figure },
        );
    }

    fn words(&self, ui: &mut Ui, size: f32) -> Option<Go> {
        let p = self.p;
        let v = &self.verdict;
        let mut to = None;
        ui.spacing_mut().item_spacing.y = 6.;
        ui.horizontal(|ui| {
            ui.spacing_mut().interact_size.y = 22.;
            let color = self.warning.unwrap_or(p.dim);
            let large = match self.level {
                Some(Level::Critical | Level::Emergency) => look::ANSWER,
                Some(Level::High) => look::DISPLAY,
                _ => look::HEAD,
            };
            ui.label(Text::new(sign(self.level)).size(large).color(color));
            if let Some(level) = self.level {
                let size = if self.warning.is_some() {
                    look::TITLE
                } else {
                    look::BODY
                };
                let name = format!("Memory pressure: {level:?}");
                ui.label(Text::new(name).size(size).color(color));
            }
        });
        ui.label(Text::new(v.answer).size(size));
        if !v.because.is_empty() {
            ui.colored_label(p.dim, &v.because);
        }
        ui.label(Text::new(&v.todo).size(look::TITLE));
        let Some(closing) = self.closing else {
            return to;
        };
        ui.colored_label(p.dim, closing);
        ui.add_space(4.);
        ui.horizontal_wrapped(|ui| {
            let tall = Vec2::new(0., 42.);
            if let Some((i, name)) = &self.app {
                let button = look::primary(p, &format!("Show {name}")).min_size(tall);
                if ui.add(button).clicked() {
                    to = Some(Go::App(*i));
                }
            }
            let button = egui::Button::new("Show all apps").min_size(tall);
            if ui.add(button).clicked() {
                to = Some(Go::Apps);
            }
        });
        to
    }
}

/// The sign of a level. Without a level, nothing is known.
fn sign(level: Option<Level>) -> &'static str {
    match level {
        None => icon::QUESTION,
        Some(Level::Normal) => icon::CHECK_CIRCLE,
        Some(Level::Elevated) => icon::INFO,
        Some(Level::High) => icon::WARNING,
        Some(Level::Critical) => icon::WARNING_OCTAGON,
        Some(Level::Emergency) => icon::SIREN,
    }
}

impl App {
    /// Everything beside the answer, or below it in a narrow window.
    pub(super) fn dashboard(&mut self, ui: &mut Ui, compact: bool) {
        let p = self.p;
        if compact {
            self.answer_above(ui);
        }
        self.earlier_shortage(ui);
        self.problems(ui);
        let (height, space) = if low(ui.ctx()) {
            (140., 14.)
        } else {
            (190., SPACE)
        };
        let show = self.largest_apps(ui);
        self.follow(show);
        ui.add_space(space);
        self.ram(ui);
        ui.add_space(space);
        titled_ranges(
            ui,
            p,
            heading("Memory in use"),
            &mut self.range,
            self.history.enabled,
        );
        let points = series(&self.history, &self.live, self.range, wall());
        plot(ui, p, &points, RANGES[self.range].1, height, "%", 100.);
        ui.add_space(SPACE);
        self.done_by_nerocore(ui);
        ui.add_space(SPACE / 2.);
        let name = ["Details", "Exact figures and the state of monitoring"];
        look::fold(ui, p, "details", name, |ui| self.details_for_experts(ui));
    }

    fn follow(&mut self, app: Option<usize>) {
        if let Some(app) = app {
            self.show_app(app);
        }
    }

    /// The largest app of the last scan that a person could close, and its
    /// position in it. Where the desktop starts each app in a unit of its own,
    /// what has none is mostly a part of the desktop, such as its panel. An app
    /// that holds next to nothing would not help. A program whose path cannot be
    /// read runs as another user, such as a system service.
    pub(super) fn largest(&self) -> Option<(usize, &nerocore_engine::apps::App)> {
        let scan = self.scan.as_ref().filter(|s| s.age.is_some())?;
        let apps = &scan.apps.apps;
        let units = apps.iter().any(|a| a.unit.is_some());
        let latest = self.status.as_ref().and_then(|s| s.latest);
        let total = latest.and_then(|s| val(s.data.physical_total_bytes));
        let least = total.unwrap_or_default() / 50;
        let mut readable = vec![false; apps.len()];
        for row in scan.rows.iter().map(|r| &r.data) {
            if let (Metric::Value(app), Metric::Value(_)) = (row.app, &row.executable)
                && let Some(known) = readable.get_mut(app as usize)
            {
                *known = true;
            }
        }
        let own = |a: &nerocore_engine::apps::App| matches!(&a.name, Metric::Value(n) if n.starts_with("nerocore"));
        apps.iter()
            .enumerate()
            .filter(|(i, a)| {
                val(a.app_bytes).is_some_and(|n| match units {
                    true => a.unit.is_some() && !own(a) && n >= least,
                    false => readable[*i],
                })
            })
            .max_by_key(|(_, a)| val(a.app_bytes))
    }

    pub(super) fn facts(&self) -> verdict::Facts<'_> {
        let s = self.status.as_deref();
        let m = s.and_then(|s| s.latest).map(|x| x.data).unwrap_or_default();
        let pressure = s.and_then(|s| s.pressure.as_ref());
        verdict::Facts {
            online: self.online(),
            connecting: self.offline == CONNECTING || self.starting(),
            level: pressure.map(|a| a.level),
            unsure: pressure
                .is_some_and(|a| a.confidence == nerocore_engine::pressure::Confidence::Low),
            available: val(m.available_bytes),
            total: val(m.physical_total_bytes),
            largest: self.largest().map(|(_, a)| {
                let name = match &a.name {
                    Metric::Value(n) if !n.is_empty() => n.as_str(),
                    _ => "an app without a name",
                };
                (name, val(a.app_bytes).unwrap_or_default(), a.estimate)
            }),
        }
    }

    /// The answer to "Is my computer fine?" and the gauge, in a panel of their
    /// own as high as the window, so that they are in sight at every place of the
    /// page.
    pub(super) fn answer_panel(&mut self, ctx: &egui::Context) {
        let p = self.p;
        let window = ctx.content_rect().width();
        let width = ((window - RAIL) * 0.45).clamp(380., 700.);
        let id = egui::Id::new("answer");
        let answer = Answer::new(self);
        egui::SidePanel::left(id)
            .exact_width(width)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(p.hero))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let room = rect.shrink2(Vec2::new(PANEL, 0.));
                // The gauge has the room that the words leave, by the last frame.
                let words = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(260.);
                let free = rect.height() - words - 3. * GAP;
                let side = free.min(room.width()).clamp(150., 640.);
                let spare = (free - side).max(0.);
                let corner = egui::pos2(room.left(), rect.top() + GAP + spare * 0.4);
                answer.gauge(ui, egui::Rect::from_min_size(corner, Vec2::splat(side)));
                let below = room.with_min_y(corner.y + side + GAP);
                let scope = egui::UiBuilder::new().max_rect(below);
                let used = ui.scope_builder(scope, |ui| {
                    let used = ui.scope(|ui| answer.words(ui, answer.size(room.width())));
                    let height = used.response.rect.height();
                    remember(ui, id, height);
                    used.inner
                });
                self.go(used.inner);
            });
    }

    /// The same above the page, in a narrow window.
    fn answer_above(&mut self, ui: &mut Ui) {
        let answer = Answer::new(self);
        let id = ui.id().with("answer above");
        let last = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(200.);
        let mut rect = ui.available_rect_before_wrap();
        rect.set_height(last);
        ui.painter().rect_filled(rect, 0., self.p.hero);
        let margin = egui::Margin {
            left: 14,
            right: 14,
            top: 12,
            bottom: 14,
        };
        let shown = egui::Frame::new().inner_margin(margin).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                let side = Vec2::splat(158.);
                let (rect, _) = ui.allocate_exact_size(side, egui::Sense::hover());
                answer.gauge(ui, rect);
                ui.add_space(8.);
                ui.vertical(|ui| answer.words(ui, look::DISPLAY)).inner
            })
            .inner
        });
        let height = shown.response.rect.height();
        remember(ui, id, height);
        ui.add_space(10.);
        self.go(shown.inner);
    }

    fn go(&mut self, to: Option<Go>) {
        match to {
            Some(Go::App(app)) => self.show_app(app),
            Some(Go::Apps) => self.page = 1,
            None => {}
        }
    }

    /// What does not work right now. Never hidden in the details.
    fn problems(&self, ui: &mut Ui) {
        let p = self.p;
        let Some(s) = self.status.as_deref() else {
            return;
        };
        let mut all = Vec::new();
        if let Some(e) = s.collection_error {
            all.push((p.red, format!("Collection failed: {e:?}")));
        }
        if let Some(e) = s.scan_error {
            all.push((p.yellow, format!("Process scan failed: {e:?}")));
        }
        for (color, text) in all {
            look::notice(ui, color, icon::WARNING, |ui| {
                ui.label(text);
            });
        }
    }

    /// Returns the app whose row was clicked.
    fn largest_apps(&self, ui: &mut Ui) -> Option<usize> {
        ui.label(heading("Largest apps"));
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            self.app_rows(ui, self.online())
        })
        .inner
    }

    fn app_rows(&self, ui: &mut Ui, online: bool) -> Option<usize> {
        let p = self.p;
        let Some(scan) = self.scan.as_ref().filter(|s| s.age.is_some()) else {
            ui.colored_label(p.dim, "Waiting for a process scan");
            return None;
        };
        let list = &scan.apps;
        let mut apps: Vec<_> = list.apps.iter().enumerate().collect();
        apps.sort_by_key(|(_, a)| std::cmp::Reverse(val(a.app_bytes)));
        // One less in a low window, so that the chart is in the first view.
        let low = low(ui.ctx());
        apps.truncate(if low { 4 } else { 5 });
        if apps.is_empty() {
            ui.colored_label(p.dim, "No apps in the latest scan");
        }
        let most = apps
            .first()
            .and_then(|(_, a)| val(a.app_bytes))
            .unwrap_or(0);
        let mut show = None;
        for (i, app) in &apps {
            let name = match &app.name {
                Metric::Value(n) if !n.is_empty() => n,
                _ => "Unknown",
            };
            let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), APP));
            let response = ui.interact(rect, ui.id().with(("app", i)), egui::Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name.to_owned())
            });
            look::row_back(ui, p, rect.expand2(Vec2::new(8., 0.)), &response, false);
            // Stale values are dimmed so they are not read as current.
            let ink = if online { p.text } else { p.dim };
            let font = egui::FontId::proportional(look::TITLE);
            let painter = ui.painter();
            let size = processes::app_size(val(app.app_bytes), app.estimate);
            let size = painter.layout_no_wrap(size, font.clone(), ink);
            let room = rect.width() - size.size().x - 16.;
            let mut job = egui::text::LayoutJob::simple_singleline(name.to_owned(), font, ink);
            job.wrap = egui::text::TextWrapping::truncate_at_width(room);
            let name = painter.layout_job(job);
            let y = rect.top() + 6.;
            painter.galley(egui::pos2(rect.left(), y), name, ink);
            painter.galley(egui::pos2(rect.right() - size.size().x, y), size, ink);
            let share = val(app.app_bytes).unwrap_or(0) as f32 / most.max(1) as f32;
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.left(), rect.bottom() - 21.),
                Vec2::new(rect.width(), 12.),
            );
            painter.rect_filled(bar, 0., p.raised);
            let bar = bar.with_max_x(bar.left() + (bar.width() * share).max(2.));
            let color = match online {
                true if response.hovered() => p.accent,
                true => p.blue,
                false => p.edge,
            };
            painter.rect_filled(bar, 0., color);
            let tip = format!(
                "{}\n\nClick to see it on the Processes page.",
                processes::about(app.estimate, list)
            );
            if response.on_hover_text(tip).clicked() {
                show = Some(*i);
            }
        }
        if apps.iter().any(|(_, a)| a.estimate) {
            let text = "~ Estimate. Shared memory counts more than once.";
            ui.label(Text::new(text).small().color(p.dim));
        }
        if scan.truncated || list.truncated {
            ui.colored_label(p.yellow, "Too many processes or apps. Some are missing.");
        }
        show
    }

    /// The last things NeroCore did to an app, or that it did nothing.
    fn done_by_nerocore(&mut self, ui: &mut Ui) {
        let p = self.p;
        let mut more = false;
        ui.label(heading("What NeroCore did"));
        ui.scope(|ui| {
            if self.audit.events.is_empty() {
                look::notice(ui, p.dim, icon::SHIELD_CHECK, |ui| {
                    let text = "No actions recorded. When NeroCore closes or pauses an app, you see it here.";
                    ui.colored_label(p.dim, text);
                });
                return;
            }
            for r in self.audit.events.iter().rev().take(5) {
                let when = history::when(wall(), r.unix_seconds);
                ui.label(format!("{when}  ·  {}", event_text(r)));
            }
            more = ui.button("Show all in History").clicked();
        });
        if more {
            self.page = 3;
        }
    }

    /// Every figure behind the answer, with what it means.
    fn details_for_experts(&self, ui: &mut Ui) {
        let p = self.p;
        let online = self.online();
        let Some(s) = self.status.as_deref() else {
            ui.colored_label(p.dim, "No daemon status yet");
            return;
        };
        let m = s.latest.map(|x| x.data).unwrap_or_default();
        if !online {
            ui.colored_label(p.yellow, "Last observed, not current");
        }
        if let Some(a) = &s.pressure {
            ui.label(&a.reason);
            if !a.suggestion.is_empty() {
                ui.label(&a.suggestion);
            }
        }
        let time = |e: Option<nerocore_engine::prediction::Estimate>| {
            e.map_or_else(
                || "Unavailable".into(),
                |e| format!("~{}m {}s", e.seconds / 60, e.seconds % 60),
            )
        };
        let age = |d: Option<Duration>| {
            d.map_or("never".into(), |d| {
                format!("{:.1}s ago", (d + self.received.elapsed()).as_secs_f32())
            })
        };
        let of = |a, b| format!("{} of {} total", size(val(a)), size(val(b)));
        let used = val(m.utilization_bps)
            .map_or_else(|| "—".into(), |n| format!("{:.1}%", n as f32 / 100.));
        let events = match () {
            () if !s.native_pressure_events => "Polling only",
            () if cfg!(windows) => "Low memory notification",
            () if cfg!(target_os = "macos") => "Dispatch",
            () => "Kernel PSI",
        };
        let truncated = if s.truncated { " (truncated)" } else { "" };
        let rows: [(&str, String, &str); 12] = [
            (
                "Memory pressure",
                s.pressure.as_ref().map_or_else(
                    || "No assessment".into(),
                    |a| format!("{:?}, {:?} confidence", a.level, a.confidence),
                ),
                "How short memory is, and how sure NeroCore is",
            ),
            (
                "RAM in use",
                format!("{}, {used} used", of(m.used_bytes, m.physical_total_bytes)),
                "Without the file cache, which Linux gives back",
            ),
            (
                "Available RAM",
                size(val(m.available_bytes)),
                "What your apps can still get",
            ),
            (
                if cfg!(windows) {
                    "Pagefile used"
                } else {
                    "Swap used"
                },
                of(m.swap_used_bytes, m.swap_total_bytes),
                "Memory that was moved to the disk or compressed",
            ),
            (
                "Growth",
                growth(val(m.growth_bytes_per_second)),
                "How fast the memory in use grows",
            ),
            (
                "Time to reserve",
                time(s.forecast.ram),
                "Until memory is critically low, if it goes on like this",
            ),
            (
                "Commit headroom",
                size(commit_remaining(&m)),
                "What programs may still ask for, if the system has such a limit",
            ),
            (
                "Commit limit in",
                time(s.forecast.commit),
                "Until that limit is reached, if it goes on like this",
            ),
            (
                "Daemon",
                if online {
                    format!("PID {} · up {} min", s.pid, s.uptime.as_secs() / 60)
                } else {
                    "Disconnected".into()
                },
                "The part of NeroCore that measures, also without this window",
            ),
            (
                "Sample",
                age(s.sample_age),
                "When the memory was last measured",
            ),
            (
                "Processes",
                format!(
                    "{} scanned {}{truncated}",
                    s.process_count,
                    age(s.process_age)
                ),
                "When the running programs were last measured",
            ),
            (
                "Pressure events",
                events.into(),
                "How NeroCore learns about a sudden shortage",
            ),
        ];
        let wide = ui.available_width() > 640.;
        egui::Grid::new("figures")
            .num_columns(if wide { 3 } else { 2 })
            .spacing([18., 2.])
            .min_row_height(24.)
            .show(ui, |ui| {
                for (name, value, meaning) in rows {
                    ui.colored_label(p.dim, name);
                    let label = ui.label(value);
                    if wide {
                        ui.label(Text::new(meaning).small().color(p.dim));
                    } else {
                        label.on_hover_text(meaning);
                    }
                    ui.end_row();
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_level_has_a_sign_of_its_own() {
        let levels = [
            None,
            Some(Level::Normal),
            Some(Level::Elevated),
            Some(Level::High),
            Some(Level::Critical),
            Some(Level::Emergency),
        ];
        let signs = std::collections::HashSet::from(levels.map(sign));
        assert_eq!(signs.len(), levels.len());
    }

    #[test]
    fn the_time_axis_has_round_numbers() {
        let labels = |seconds| -> Vec<String> {
            let n = steps(seconds, 700.);
            (0..=n).map(|i| ago_label(seconds * (n - i) / n)).collect()
        };
        assert_eq!(labels(60), ["-1 min", "-45 s", "-30 s", "-15 s", "Now"]);
        assert_eq!(
            labels(300),
            ["-5 min", "-4 min", "-3 min", "-2 min", "-1 min", "Now"]
        );
        assert_eq!(labels(3600)[..2], ["-1 h", "-45 min"]);
        assert_eq!(labels(86400)[..2], ["-24 h", "-18 h"]);
    }
}
