use super::*;
use nerocore_engine::prediction::commit_remaining;
pub(super) const RANGES: [(&str, u64); 5] = [
    ("1 min", 60),
    ("5 min", 300),
    ("15 min", 900),
    ("1 hr", 3600),
    ("24 hr", 86400),
];
pub(super) fn ranges(ui: &mut Ui, range: &mut usize, history: bool) {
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
            let b = egui::Button::selectable(*range == i, RANGES[i].0);
            if ui
                .add_enabled(i != 4 || history, b)
                .on_disabled_hover_text("Enable history to retain a full day")
                .clicked()
            {
                *range = i;
            }
        }
    });
}

/// A card title with the range selector on the right, or below when narrow.
pub(super) fn titled_ranges(ui: &mut Ui, title: Text, range: &mut usize, history: bool) {
    if ui.available_width() < 560. {
        ui.label(title);
        ranges(ui, range, history);
    } else {
        ui.horizontal(|ui| {
            ui.label(title);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ranges(ui, range, history)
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
    let font = FontId::proportional(12.);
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
    for i in 0..=4 {
        let ago = seconds * (4 - i) / 4;
        let label = if ago == 0 {
            "Now".to_owned()
        } else if ago >= 3600 {
            format!("-{:.1}h", ago as f32 / 3600.)
        } else if ago >= 60 {
            format!("-{:.1}m", ago as f32 / 60.)
        } else {
            format!("-{ago}s")
        };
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
            area.center(),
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
    for (i, &q) in points.iter().enumerate() {
        let point = pos(q);
        mesh.colored_vertex(point, p.blue.gamma_multiply(0.3));
        mesh.colored_vertex(pos2(point.x, area.bottom()), p.blue.gamma_multiply(0.02));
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
        response.on_hover_text(format!(
            "{:.2}{unit}  ·  {}s ago",
            q.1,
            now.saturating_sub(q.0)
        ));
    }
}
pub(super) fn event_text(r: &Record) -> String {
    match r.event {
        Event::Recovery {
            target,
            action,
            outcome,
        } => format!(
            "PID {}  ·  {}  ·  {outcome:?}",
            target.pid,
            action.map_or_else(|| "Review".into(), |a| format!("{a:?}"))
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
            "Freeze guard  ·  PID {}  ·  {}{}  ·  {outcome:?}",
            target.pid,
            if kill { "Kill" } else { "Close request" },
            if processes > 1 {
                format!(" of its application ({processes} processes)")
            } else {
                String::new()
            }
        ),
        Event::BudgetWarning { target } => format!("Budget reached · PID {}", target.pid),
        Event::Transition { from } => format!("{from:?} {} {:?}", icon::ARROW_RIGHT, r.level),
        other => format!("{other:?}"),
    }
}
impl App {
    pub(super) fn dashboard(&mut self, ui: &mut Ui) {
        self.earlier_shortage(ui);
        let p = self.p;
        let online = self.online();
        let s = self.status.as_deref();
        let m = s.and_then(|s| s.latest).map(|x| x.data).unwrap_or_default();
        let pressure = s.and_then(|s| s.pressure.as_ref());
        let color = pressure.map_or(p.dim, |a| p.pressure(a.level));
        let pct = val(m.utilization_bps)
            .map_or_else(|| "—".into(), |n| format!("{:.1}%", n as f32 / 100.));
        let estimate = s.and_then(|s| s.forecast.ram).map_or_else(
            || "Unavailable".into(),
            |e| format!("~{}m {}s", e.seconds / 60, e.seconds % 60),
        );
        let stats = [
            (
                "Memory pressure",
                pressure.map_or_else(|| "—".into(), |a| format!("{:?}", a.level)),
                color,
                match pressure {
                    None => "No assessment".into(),
                    Some(_) if !online => "Last observed, not current".into(),
                    Some(a) => format!("{:?} confidence", a.confidence),
                },
            ),
            (
                "RAM in use",
                size(val(m.used_bytes)),
                p.text,
                format!("of {} total", size(val(m.physical_total_bytes))),
            ),
            (
                "Available RAM",
                size(val(m.available_bytes)),
                p.text,
                format!("{} used", pct),
            ),
            (
                if cfg!(windows) {
                    "Pagefile used"
                } else {
                    "Swap used"
                },
                size(val(m.swap_used_bytes)),
                p.text,
                format!("of {} total", size(val(m.swap_total_bytes))),
            ),
        ];
        let n = if ui.available_width() < 753. { 2 } else { 4 };
        for row in stats.chunks(n) {
            ui.columns(n, |cols| {
                for (col, (label, value, c, note)) in cols.iter_mut().zip(row) {
                    // Stale values are dimmed so they are not read as current.
                    let c = if online { *c } else { p.dim };
                    p.card().show(col, |ui| {
                        ui.set_width(ui.available_width());
                        ui.colored_label(p.dim, *label);
                        ui.label(Text::new(value).size(22.).color(c).strong());
                        ui.colored_label(p.dim, note);
                    });
                }
            });
        }
        p.card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            titled_ranges(
                ui,
                Text::new(format!("{}  RAM utilization", icon::CHART_LINE_UP))
                    .size(17.)
                    .strong(),
                &mut self.range,
                self.history.enabled,
            );
            let points = series(&self.history, &self.live, self.range, wall());
            plot(ui, p, &points, RANGES[self.range].1, 183., "%", 100.);
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let commit = s.and_then(|s| s.forecast.commit).map_or_else(
                    || "Unavailable".into(),
                    |e| format!("~{}m {}s", e.seconds / 60, e.seconds % 60),
                );
                for (k, v) in [
                    ("Growth", growth(val(m.growth_bytes_per_second))),
                    ("Time to reserve", estimate),
                    ("Commit headroom", size(commit_remaining(&m))),
                    ("Commit limit in", commit),
                ] {
                    ui.colored_label(p.dim, k);
                    ui.strong(v);
                    ui.add_space(10.);
                }
            });
        });
        if let Some(a) = pressure {
            ui.colored_label(p.dim, &a.reason);
            if !a.suggestion.is_empty() {
                ui.colored_label(p.dim, &a.suggestion);
            }
        }
        self.ram(ui);
        self.health(ui);
        let top = |ui: &mut Ui| {
            p.card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(Text::new("Largest apps").size(16.).strong());
                ui.separator();
                self.largest_apps(ui, online);
            });
        };
        let audit = |ui: &mut Ui| {
            p.card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(Text::new("Recent recovery").size(16.).strong());
                ui.separator();
                if self.audit.events.is_empty() {
                    ui.add_space(19.);
                    ui.vertical_centered(|ui| {
                        ui.label(Text::new(icon::SHIELD_CHECK).size(29.).color(p.dim));
                        ui.colored_label(p.dim, "No recovery events recorded");
                    });
                    ui.add_space(19.);
                }
                for r in self.audit.events.iter().rev().take(5) {
                    ui.label(event_text(r));
                }
            });
        };
        if n == 4 {
            ui.columns(2, |u| {
                top(&mut u[0]);
                audit(&mut u[1]);
            });
        } else {
            top(ui);
            audit(ui);
        }
    }
}
impl App {
    fn largest_apps(&self, ui: &mut Ui, online: bool) {
        let p = self.p;
        let Some(scan) = self.scan.as_ref().filter(|s| s.age.is_some()) else {
            ui.colored_label(p.dim, "Waiting for a process scan");
            return;
        };
        let list = &scan.apps;
        let mut apps: Vec<_> = list.apps.iter().collect();
        apps.sort_by_key(|a| std::cmp::Reverse(val(a.app_bytes)));
        apps.truncate(5);
        if apps.is_empty() {
            ui.colored_label(p.dim, "No apps in the latest scan");
        }
        for app in &apps {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                let size = processes::app_size(val(app.app_bytes), app.estimate);
                // Stale values are dimmed so they are not read as current.
                let color = if online { p.text } else { p.dim };
                ui.label(Text::new(size).strong().color(color))
                    .on_hover_text(processes::about(app.estimate, list));
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                    let name = match &app.name {
                        Metric::Value(n) if !n.is_empty() => n,
                        _ => "Unknown",
                    };
                    ui.add(egui::Label::new(name).truncate());
                });
            });
        }
        if apps.iter().any(|a| a.estimate) {
            ui.colored_label(p.dim, "~ Estimate. Shared memory counts more than once.");
        }
        if scan.truncated || list.truncated {
            ui.colored_label(p.yellow, "Too many processes or apps. Some are missing.");
        }
    }

    /// Daemon health: what is being measured, how fresh it is and what failed.
    fn health(&self, ui: &mut Ui) {
        let p = self.p;
        let online = self.online();
        p.card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(Text::new("Monitoring").size(16.).strong());
                let Some(s) = self.status.as_deref() else {
                    ui.colored_label(p.dim, "No daemon status yet");
                    return;
                };
                let age = |d: Option<Duration>| {
                    d.map_or("never".into(), |d| {
                        format!("{:.1}s ago", (d + self.received.elapsed()).as_secs_f32())
                    })
                };
                let items = [
                    (
                        "Daemon",
                        if online {
                            format!("PID {} · up {} min", s.pid, s.uptime.as_secs() / 60)
                        } else {
                            "Disconnected".into()
                        },
                        if online { p.green } else { p.yellow },
                    ),
                    ("Sample", age(s.sample_age), p.text),
                    (
                        "Processes",
                        format!(
                            "{} scanned {}{}",
                            s.process_count,
                            age(s.process_age),
                            if s.truncated { " (truncated)" } else { "" }
                        ),
                        if s.truncated || s.scan_error.is_some() {
                            p.yellow
                        } else {
                            p.text
                        },
                    ),
                    (
                        "Pressure events",
                        if s.native_pressure_events {
                            if cfg!(windows) {
                                "Low memory notification"
                            } else if cfg!(target_os = "macos") {
                                "Dispatch"
                            } else {
                                "Kernel PSI"
                            }
                        } else {
                            "Polling only"
                        }
                        .into(),
                        p.text,
                    ),
                ];
                for (k, v, c) in items {
                    ui.add_space(8.);
                    ui.colored_label(p.dim, k);
                    ui.colored_label(c, v);
                }
                if let Some(e) = s.collection_error {
                    ui.colored_label(p.red, format!("Collection failed: {e:?}"));
                }
                if let Some(e) = s.scan_error {
                    ui.colored_label(p.yellow, format!("Process scan failed: {e:?}"));
                }
            });
        });
    }
}
