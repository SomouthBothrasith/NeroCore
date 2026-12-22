//! Virtualized process table. Only visible rows are laid out, and the sorted
//! view is rebuilt only when the scan or the view settings change.
use super::*;
use dialogs::{Dialog, RuleEditor, RuleMode};
use nerocore_engine::{
    growth::GrowthFinding,
    rules::{Action, Policy, Rule, installed_path},
    snapshot::{ProcessMetrics, ProcessSnapshot, Protection},
};
use nerocore_ipc::Target;
use std::collections::HashSet;

/// Per-process memory graphs are kept for the largest processes and the
/// selection only, so memory stays bounded on hosts with many processes.
pub const TRACKED: usize = 48;
pub const POINTS: usize = 240;
const ROW: f32 = 24.;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Sort {
    Name,
    Pid,
    #[default]
    Memory,
    Growth,
    Cpu,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Filter {
    #[default]
    All,
    Growing,
    Suspicious,
    OverBudget,
    Ruled,
    Protected,
}
const FILTERS: [(Filter, &str); 6] = [
    (Filter::All, "All"),
    (Filter::Growing, "Growing"),
    (Filter::Suspicious, "Suspicious growth"),
    (Filter::OverBudget, "Over budget"),
    (Filter::Ruled, "With rule"),
    (Filter::Protected, "Protected"),
];

#[derive(Clone, PartialEq, Debug)]
pub enum Line {
    Group {
        key: String,
        name: String,
        count: usize,
        rss: u64,
        open: bool,
    },
    Row {
        index: usize,
        nested: bool,
    },
}

/// Everything the sorted view depends on: scan generation, view settings and policy.
type Key = (u64, String, Sort, bool, Filter, bool, usize, u64);

#[derive(Default)]
pub struct View {
    pub query: String,
    pub sort: Sort,
    pub ascending: bool,
    pub filter: Filter,
    pub group: bool,
    pub expanded: HashSet<String>,
    pub selected: Option<ProcessIdentity>,
    key: Option<Key>,
    pub lines: Vec<Line>,
    jump: bool,
}

impl View {
    /// Drop the sorted and grouped rows. The next frame rebuilds them.
    pub fn forget(&mut self) {
        self.lines = Vec::new();
        self.key = None;
    }
}

pub struct Context<'a> {
    pub policy: &'a Policy,
    pub budgets: &'a [nerocore_engine::budget::Usage],
    pub findings: &'a [GrowthFinding],
}

impl Context<'_> {
    /// The rule to show for a process, even after its program was upgraded.
    /// Use `approval` for anything that offers or describes an action.
    pub fn rule(&self, row: &ProcessMetrics) -> Option<&Rule> {
        let Metric::Value(exe) = &row.executable else {
            return None;
        };
        let exe = installed_path(exe);
        self.policy
            .rules
            .iter()
            .find(|r| r.executables.iter().any(|p| p == exe))
    }
    /// The rule whose approvals cover this process. The daemon never extends
    /// one to a replaced program.
    pub fn approval(&self, row: &ProcessMetrics) -> Option<&Rule> {
        self.rule(row).filter(|_| !replaced(row))
    }
    pub fn over(&self, row: &ProcessMetrics) -> bool {
        self.rule(row)
            .is_some_and(|r| self.budgets.iter().any(|u| u.rule == r.name && u.exceeded))
    }
    pub fn finding(&self, row: &ProcessMetrics) -> Option<&GrowthFinding> {
        let id = row.identity().ok()?;
        self.findings.iter().find(|f| f.identity == id)
    }
    pub fn protected(&self, row: &ProcessMetrics) -> bool {
        matches!(
            row.protection,
            Metric::Value(Protection::System | Protection::NeroCore | Protection::UserProtected)
        ) || matches!(&row.executable, Metric::Value(p) if self.policy.protected_path(p))
            || self.rule(row).is_some_and(|r| r.protected)
    }
    pub fn budget(&self, row: &ProcessMetrics) -> String {
        let Some(r) = self.rule(row) else {
            return "—".into();
        };
        let limit = match (r.soft_mib, r.hard_mib) {
            (Some(s), Some(h)) => format!("{s}/{h} MiB"),
            (Some(n), None) | (None, Some(n)) => format!("{n} MiB"),
            (None, None) => "No limit".into(),
        };
        let enforce = self
            .approval(row)
            .is_some_and(|r| r.actions.contains(&Action::Enforce));
        let kind = if cfg!(target_os = "linux") && enforce {
            "Enforce opt-in"
        } else {
            "Advisory"
        };
        format!(
            "{kind} {limit}{}",
            if self.over(row) { " · over" } else { "" }
        )
    }
}

pub fn name(row: &ProcessMetrics) -> String {
    match (&row.name, &row.executable) {
        (Metric::Value(n), _) if !n.is_empty() => n.clone(),
        (_, Metric::Value(p)) => p
            .file_name()
            .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into()),
        _ => format!("PID {}", row.pid),
    }
}

fn protection(row: &ProcessMetrics, c: &Context) -> &'static str {
    match row.protection {
        Metric::Value(Protection::System) => "System",
        Metric::Value(Protection::NeroCore) => "NeroCore",
        Metric::Value(Protection::UserProtected) => "Protected",
        _ if c.protected(row) => "Protected",
        Metric::Value(Protection::Unprotected) => "Unprotected",
        // The scanner does not classify protection. The daemon checks it before any action.
        Metric::Missing(_) => "Not checked",
    }
}

/// Whether the program's file was replaced or removed while it runs.
fn replaced(row: &ProcessMetrics) -> bool {
    matches!(&row.executable, Metric::Value(p) if installed_path(p) != p)
}

fn group_key(row: &ProcessMetrics) -> String {
    match &row.executable {
        Metric::Value(p) => installed_path(p).display().to_string(),
        _ => format!("name:{}", name(row)),
    }
}

fn keep(row: &ProcessMetrics, c: &Context, filter: Filter, query: &str) -> bool {
    let ok = match filter {
        Filter::All => true,
        Filter::Growing => val(row.growth_bytes_per_second).is_some_and(|g| g > 0),
        Filter::Suspicious => c.finding(row).is_some(),
        Filter::OverBudget => c.over(row),
        Filter::Ruled => c.rule(row).is_some(),
        Filter::Protected => c.protected(row),
    };
    ok && (query.is_empty()
        || name(row).to_lowercase().contains(query)
        || row.pid.to_string() == query
        || matches!(&row.executable, Metric::Value(p) if p.to_string_lossy().to_lowercase().contains(query)))
}

fn cmp(a: &ProcessMetrics, b: &ProcessMetrics, sort: Sort) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // Missing values sort after measured ones in both directions.
    fn opt<T: Ord>(a: Option<T>, b: Option<T>) -> Ordering {
        match (a, b) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => Ordering::Greater,
            (None, Some(_)) => Ordering::Less,
            (None, None) => Ordering::Equal,
        }
    }
    match sort {
        Sort::Name => name(b).to_lowercase().cmp(&name(a).to_lowercase()),
        Sort::Pid => a.pid.cmp(&b.pid),
        Sort::Memory => opt(val(a.resident_bytes), val(b.resident_bytes)),
        Sort::Growth => opt(
            val(a.growth_bytes_per_second),
            val(b.growth_bytes_per_second),
        ),
        Sort::Cpu => opt(val(a.cpu_bps), val(b.cpu_bps)),
    }
}

/// Filter, sort (largest first unless ascending) and optionally group rows.
pub fn build(rows: &[ProcessSnapshot], c: &Context, v: &View) -> Vec<Line> {
    let query = v.query.trim().to_lowercase();
    let mut idx: Vec<usize> = (0..rows.len())
        .filter(|&i| keep(&rows[i].data, c, v.filter, &query))
        .collect();
    let order = |a: &usize, b: &usize| {
        let o = cmp(&rows[*a].data, &rows[*b].data, v.sort);
        let o = if v.ascending { o } else { o.reverse() };
        o.then(rows[*a].data.pid.cmp(&rows[*b].data.pid))
    };
    idx.sort_by(order);
    if !v.group {
        return idx
            .into_iter()
            .map(|index| Line::Row {
                index,
                nested: false,
            })
            .collect();
    }
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for i in idx {
        let key = group_key(&rows[i].data);
        match at.get(&key) {
            Some(&g) => groups[g].1.push(i),
            None => {
                at.insert(key.clone(), groups.len());
                groups.push((key, vec![i]));
            }
        }
    }
    let mut out = Vec::new();
    for (key, members) in groups {
        if members.len() == 1 {
            out.push(Line::Row {
                index: members[0],
                nested: false,
            });
            continue;
        }
        let open = v.expanded.contains(&key);
        out.push(Line::Group {
            name: name(&rows[members[0]].data),
            count: members.len(),
            rss: members
                .iter()
                .filter_map(|&i| val(rows[i].data.resident_bytes))
                .sum(),
            key,
            open,
        });
        if open {
            out.extend(members.into_iter().map(|index| Line::Row {
                index,
                nested: true,
            }));
        }
    }
    out
}

pub fn target(row: &ProcessMetrics) -> Option<Target> {
    match (row.identity(), &row.executable) {
        (Ok(identity), Metric::Value(executable)) => Some(Target {
            identity,
            executable: executable.clone(),
        }),
        _ => None,
    }
}

fn percent(bytes: Option<u64>, total: Option<u64>) -> String {
    match (bytes, total) {
        (Some(b), Some(t)) if t > 0 => format!("{:.1}%", b as f64 * 100. / t as f64),
        _ => "—".into(),
    }
}

fn cpu(row: &ProcessMetrics) -> String {
    val(row.cpu_bps).map_or_else(|| "—".into(), |n| format!("{:.1}%", n as f32 / 100.))
}

const COLUMNS: [(&str, Option<Sort>, f32); 8] = [
    ("Application", Some(Sort::Name), 0.),
    ("PID", Some(Sort::Pid), 64.),
    ("Memory", Some(Sort::Memory), 92.),
    ("% RAM", None, 60.),
    ("Growth", Some(Sort::Growth), 100.),
    ("CPU", Some(Sort::Cpu), 60.),
    ("Budget", None, 150.),
    ("Protection", None, 96.),
];

/// Column x offsets for the given width. Narrow windows drop the rightmost
/// columns before squeezing the application name.
fn layout(width: f32) -> Vec<(usize, f32, f32)> {
    let mut shown: Vec<usize> = (0..COLUMNS.len()).collect();
    let fixed = |s: &[usize]| s.iter().map(|&i| COLUMNS[i].2).sum::<f32>();
    while shown.len() > 3 && width - fixed(&shown) < 160. {
        shown.remove(
            if shown.contains(&6) {
                6
            } else {
                shown.len() - 1
            }
            .min(shown.len() - 1),
        );
    }
    let name = (width - fixed(&shown)).max(120.);
    let mut x = 0.;
    shown
        .into_iter()
        .map(|i| {
            let w = if i == 0 { name } else { COLUMNS[i].2 };
            let r = (i, x, w);
            x += w;
            r
        })
        .collect()
}

impl App {
    fn context(&self) -> Option<(&ProcessList, Context<'_>)> {
        let scan = self.scan.as_ref()?;
        Some((
            scan,
            Context {
                policy: &self.saved.policy,
                budgets: &scan.budgets,
                findings: &scan.findings,
            },
        ))
    }

    fn refresh_lines(&mut self) {
        let Some((scan, c)) = self.context() else {
            self.procs.lines.clear();
            return;
        };
        let v = &self.procs;
        let key = (
            self.generation,
            v.query.clone(),
            v.sort,
            v.ascending,
            v.filter,
            v.group,
            v.expanded.len(),
            self.saved.fingerprint(),
        );
        if v.key.as_ref() == Some(&key) {
            return;
        }
        let lines = build(&scan.rows, &c, v);
        self.procs.lines = lines;
        self.procs.key = Some(key);
    }

    fn controls(&mut self, ui: &mut Ui) {
        let p = self.p;
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.procs.query)
                    .hint_text(format!(
                        "{}  Search name, path or PID",
                        icon::MAGNIFYING_GLASS
                    ))
                    .desired_width(230.),
            );
            egui::ComboBox::from_id_salt("filter")
                .selected_text(
                    FILTERS
                        .iter()
                        .find(|f| f.0 == self.procs.filter)
                        .map_or("All", |f| f.1),
                )
                .show_ui(ui, |ui| {
                    for (f, label) in FILTERS {
                        ui.selectable_value(&mut self.procs.filter, f, label);
                    }
                });
            ui.checkbox(&mut self.procs.group, "Group by application");
            if let Some(scan) = &self.scan {
                let note = format!(
                    "{} processes · scanned {} ago{}",
                    scan.rows.len(),
                    scan.age
                        .map_or_else(|| "—".into(), |a| format!("{}s", a.as_secs())),
                    if scan.truncated {
                        " · list truncated"
                    } else {
                        ""
                    }
                );
                ui.colored_label(if scan.truncated { p.yellow } else { p.dim }, note);
            }
        });
    }

    fn header(&mut self, ui: &mut Ui, cols: &[(usize, f32, f32)]) {
        let p = self.p;
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW), egui::Sense::hover());
        for &(i, x, w) in cols {
            let (label, sort, _) = COLUMNS[i];
            let cell = egui::Rect::from_min_size(rect.min + Vec2::new(x, 0.), Vec2::new(w, ROW));
            let arrow = match sort {
                Some(s) if s == self.procs.sort => {
                    if self.procs.ascending {
                        icon::CARET_UP
                    } else {
                        icon::CARET_DOWN
                    }
                }
                _ => "",
            };
            let text = Text::new(format!("{label} {arrow}")).color(p.dim).strong();
            let resp = ui.put(cell, egui::Button::new(text).frame(false));
            if let Some(s) = sort
                && resp.on_hover_text("Sort").clicked()
            {
                if self.procs.sort == s {
                    self.procs.ascending = !self.procs.ascending;
                } else {
                    self.procs.sort = s;
                    self.procs.ascending = s == Sort::Name;
                }
            }
        }
    }

    fn row_menu(&mut self, ui: &mut Ui, row: &ProcessMetrics, menu: bool) {
        let t = target(row);
        if menu {
            if ui.button("Details").clicked() {
                self.procs.selected = row.identity().ok();
                ui.close();
            }
            ui.separator();
        }
        // Rules and protection name the installed program, even if this copy
        // was replaced while running.
        let exe = match &row.executable {
            Metric::Value(p) => Some(installed_path(p).to_owned()),
            _ => None,
        };
        let protected = exe
            .as_ref()
            .is_some_and(|e| self.saved.policy.protected.contains(e));
        if ui
            .add_enabled(exe.is_some(), egui::Button::new("Create memory rule…"))
            .clicked()
        {
            if let Some(e) = &exe {
                self.dialog = Some(Dialog::Rule(RuleEditor::for_path(
                    RuleMode::Add,
                    e,
                    &self.saved.policy,
                )));
            }
            ui.close();
        }
        let label = if protected {
            "Remove protection…"
        } else {
            "Protect application"
        };
        if ui
            .add_enabled(exe.is_some(), egui::Button::new(label))
            .clicked()
        {
            if let Some(e) = exe {
                if protected {
                    self.dialog = Some(Dialog::Unprotect(e));
                } else {
                    self.operate(Operation::Protect {
                        path: e,
                        protected: true,
                        confirmed: false,
                    });
                }
            }
            ui.close();
        }
        if menu {
            ui.separator();
        }
        let protected = self.context().is_some_and(|(_, c)| c.protected(row));
        for (action, label) in [
            (Action::Close, "Request graceful shutdown…"),
            (Action::Terminate, "Terminate…"),
        ] {
            if ui
                .add_enabled(
                    cfg!(target_os = "linux")
                        && self.online()
                        && t.is_some()
                        && !protected
                        && !replaced(row),
                    egui::Button::new(label),
                )
                .on_disabled_hover_text(if cfg!(target_os = "linux") && replaced(row) {
                    "This program was updated or removed while running. Restart it first"
                } else if cfg!(target_os = "linux") {
                    "Requires a connected daemon and a known, unprotected target"
                } else {
                    "Only cooperative release is available on this platform"
                })
                .clicked()
            {
                if let Some(target) = t.clone() {
                    self.dialog = Some(Dialog::Act {
                        target,
                        name: name(row),
                        action,
                        understood: false,
                    });
                }
                ui.close();
            }
        }
    }

    fn table(&mut self, ui: &mut Ui, height: f32, typing: bool) {
        let p = self.p;
        self.refresh_lines();
        let cols = layout(ui.available_width());
        self.header(ui, &cols);
        ui.separator();
        let Some(scan) = self.scan.take() else {
            ui.colored_label(p.dim, "Waiting for a process scan");
            return;
        };
        let total = self
            .status
            .as_ref()
            .and_then(|s| s.latest)
            .and_then(|s| val(s.data.physical_total_bytes));
        let lines = std::mem::take(&mut self.procs.lines);
        // Arrow keys move the selection when no text field has focus.
        if !typing && self.dialog.is_none() && !lines.is_empty() {
            let step = ui.input_mut(|i| {
                if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                    1
                } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                    -1
                } else {
                    0
                }
            });
            if step != 0 {
                let pos = lines.iter().position(|l| matches!(l, Line::Row { index, .. } if scan.rows[*index].data.identity().ok() == self.procs.selected));
                let mut n = pos.map_or(0, |n| {
                    (n as isize + step).clamp(0, lines.len() as isize - 1) as usize
                });
                while let Some(Line::Group { .. }) = lines.get(n) {
                    if step > 0 && n + 1 < lines.len() {
                        n += 1
                    } else if step < 0 && n > 0 {
                        n -= 1
                    } else {
                        break;
                    }
                }
                if let Some(Line::Row { index, .. }) = lines.get(n) {
                    self.procs.selected = scan.rows[*index].data.identity().ok();
                    self.procs.jump = true;
                }
            }
        }
        let spacing = ui.spacing().item_spacing.y;
        let mut area = egui::ScrollArea::vertical()
            .id_salt("process-rows")
            .max_height(height)
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.procs.jump)
            && let Some(n) = lines.iter().position(|l| matches!(l, Line::Row { index, .. } if scan.rows[*index].data.identity().ok() == self.procs.selected))
        {
            let y = n as f32 * (ROW + spacing);
            area = area.vertical_scroll_offset((y - height / 2.).max(0.));
        }
        let policy = self.saved.policy.clone();
        let c = Context {
            policy: &policy,
            budgets: &scan.budgets,
            findings: &scan.findings,
        };
        let mut toggle = None;
        let mut select = None;
        area.show_rows(ui, ROW, lines.len(), |ui, range| {
            for line in &lines[range] {
                let (rect, resp) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), ROW),
                    egui::Sense::click(),
                );
                let painter = ui.painter_at(rect);
                let font = egui::FontId::proportional(13.5);
                let cell = |i: usize| {
                    cols.iter()
                        .find(|c| c.0 == i)
                        .map(|c| (rect.left() + c.1, c.2))
                };
                let text = |i: usize, s: String, color: Color, right: bool| {
                    if let Some((x, w)) = cell(i) {
                        let galley = painter.layout(s, font.clone(), color, w - 10.);
                        let pos = if right {
                            egui::pos2(
                                x + w - 10. - galley.size().x,
                                rect.center().y - galley.size().y / 2.,
                            )
                        } else {
                            egui::pos2(x + 4., rect.center().y - galley.size().y / 2.)
                        };
                        painter.galley(pos, galley, color);
                    }
                };
                match line {
                    Line::Group {
                        key,
                        name,
                        count,
                        rss,
                        open,
                    } => {
                        if resp.hovered() {
                            painter.rect_filled(rect, 4., p.raised.gamma_multiply(0.6));
                        }
                        let arrow = if *open {
                            icon::CARET_DOWN
                        } else {
                            icon::CARET_RIGHT
                        };
                        text(0, format!("{arrow}  {name}  ({count})"), p.text, false);
                        text(2, size(Some(*rss)), p.text, true);
                        text(3, percent(Some(*rss), total), p.dim, true);
                        if resp.clicked() {
                            toggle = Some(key.clone());
                        }
                    }
                    Line::Row { index, nested } => {
                        let row = &scan.rows[*index].data;
                        let id = row.identity().ok();
                        let selected = id.is_some() && id == self.procs.selected;
                        if selected {
                            painter.rect_filled(rect, 4., p.blue.gamma_multiply(0.22));
                        } else if resp.hovered() {
                            painter.rect_filled(rect, 4., p.raised.gamma_multiply(0.6));
                        }
                        let suspicious = c.finding(row).is_some();
                        let prefix = if *nested { "      " } else { "" };
                        let mark = if suspicious {
                            format!("  {}", icon::WARNING)
                        } else {
                            String::new()
                        };
                        text(
                            0,
                            format!("{prefix}{}{mark}", name(row)),
                            if suspicious { p.yellow } else { p.text },
                            false,
                        );
                        text(1, row.pid.to_string(), p.dim, true);
                        text(2, size(val(row.resident_bytes)), p.text, true);
                        text(3, percent(val(row.resident_bytes), total), p.dim, true);
                        let g = val(row.growth_bytes_per_second);
                        text(
                            4,
                            growth(g),
                            if g.is_some_and(|g| g > 0) {
                                p.yellow
                            } else {
                                p.dim
                            },
                            true,
                        );
                        text(5, cpu(row), p.dim, true);
                        text(
                            6,
                            c.budget(row),
                            if c.over(row) { p.red } else { p.dim },
                            false,
                        );
                        let prot = protection(row, &c);
                        text(
                            7,
                            prot.into(),
                            if matches!(prot, "Unprotected" | "Not checked") {
                                p.dim
                            } else {
                                p.green
                            },
                            false,
                        );
                        if resp.clicked() || resp.secondary_clicked() {
                            select = Some(id);
                        }
                        resp.context_menu(|ui| self.row_menu(ui, row, true));
                    }
                }
            }
        });
        if let Some(key) = toggle
            && !self.procs.expanded.remove(&key)
        {
            self.procs.expanded.insert(key);
        }
        if let Some(id) = select {
            self.procs.selected = id;
            self.budget = None;
        }
        self.procs.lines = lines;
        self.scan = Some(scan);
    }

    fn details(&mut self, ui: &mut Ui) {
        let p = self.p;
        let Some(id) = self.procs.selected else {
            ui.colored_label(
                p.dim,
                "Select a process to see details and actions. Right-click a row for its menu.",
            );
            return;
        };
        let Some(row) = self
            .scan
            .as_ref()
            .and_then(|s| s.rows.iter().find(|r| r.data.identity().ok() == Some(id)))
            .map(|r| r.data.clone())
        else {
            ui.colored_label(
                p.yellow,
                format!(
                    "PID {} is no longer in the latest scan. It may have exited.",
                    id.pid
                ),
            );
            return;
        };
        let (finding, approval, budget_label, prot) = match self.context() {
            Some((_, c)) => (
                c.finding(&row).cloned(),
                c.approval(&row).cloned(),
                c.budget(&row),
                protection(&row, &c),
            ),
            None => (None, None, "—".into(), "Unknown"),
        };
        ui.label(Text::new(name(&row)).size(18.).strong());
        let exe = match &row.executable {
            Metric::Value(path) => path.display().to_string(),
            Metric::Missing(r) => format!("Unavailable ({r:?})"),
        };
        ui.add(egui::Label::new(Text::new(exe).color(p.dim)).wrap());
        egui::Grid::new("details")
            .num_columns(2)
            .spacing([16., 5.])
            .show(ui, |ui| {
                let mut kv = |k: &str, v: String| {
                    ui.colored_label(p.dim, k);
                    ui.label(v);
                    ui.end_row();
                };
                kv("PID", row.pid.to_string());
                kv(
                    "Parent PID",
                    val(row.parent_pid).map_or("—".into(), |n| n.to_string()),
                );
                kv("Resident", size(val(row.resident_bytes)));
                kv("Private", size(val(row.private_bytes)));
                kv("Virtual", size(val(row.virtual_bytes)));
                kv("Growth", growth(val(row.growth_bytes_per_second)));
                kv("CPU", cpu(&row));
                kv(
                    "Owner UID",
                    match &row.owner_id {
                        Metric::Value(u) => u.clone(),
                        _ => "—".into(),
                    },
                );
                kv("Protection", prot.into());
                kv("Budget", budget_label);
            });
        if let Some(f) = finding {
            ui.colored_label(
                p.yellow,
                format!(
                    "{}  Growth score {}: {}",
                    icon::WARNING,
                    f.score,
                    f.explanation
                ),
            );
        }
        let points: Vec<_> = self
            .tracks
            .get(&id)
            .map(|t| t.iter().copied().collect())
            .unwrap_or_default();
        let top = points.iter().map(|q| q.1).fold(1f32, f32::max);
        let max = (top * 1.25 / 64.).ceil() * 64.;
        let span = points
            .first()
            .map_or(300, |f| wall().saturating_sub(f.0).clamp(60, 3600));
        ui.label(Text::new("Resident memory").strong());
        dashboard::plot(ui, p, &points, span, 120., " MiB", max);
        if points.len() < 2 {
            ui.colored_label(p.dim, "The graph fills as new scans arrive.");
        }
        if let Some((rid, report)) = &self.budget
            && *rid == id
        {
            ui.colored_label(
                if report.mode == nerocore_engine::budget::Mode::Enforced {
                    p.green
                } else {
                    p.dim
                },
                format!("Limit: {:?}. {}", report.mode, report.reason),
            );
            if let (Some(h), Some(m)) = (&report.memory_high, &report.memory_max) {
                ui.colored_label(p.dim, format!("memory.high {h} · memory.max {m}"));
            }
        }
        ui.horizontal_wrapped(|ui| {
            if approval.is_some()
                && let Some(t) = target(&row)
                && ui.button("Check limit").on_hover_text("Ask the daemon whether this rule's limit is advisory, eligible or enforced").clicked()
            {
                self.operate(Operation::Budget { target: t });
            }
            // The same actions as the row menu, reachable by keyboard.
            self.row_menu(ui, &row, false);
        });
    }

    pub(super) fn processes(&mut self, ui: &mut Ui, typing: bool) {
        self.controls(ui);
        ui.add_space(4.);
        let wide = ui.available_width() > 1000.;
        let height = ui.available_height();
        if wide {
            ui.horizontal_top(|ui| {
                let w = ui.available_width() - 330.;
                ui.allocate_ui_with_layout(
                    Vec2::new(w, height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| self.table(ui, height - ROW - 20., typing),
                );
                ui.separator();
                ui.vertical(|ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("details")
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            self.details(ui);
                        });
                });
            });
        } else {
            let split = if self.procs.selected.is_some() {
                height * 0.55
            } else {
                height - ROW - 20.
            };
            self.table(ui, split, typing);
            if self.procs.selected.is_some() {
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("details")
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.details(ui);
                    });
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use nerocore_engine::metrics::{Metric, Sample};
    use std::time::Duration;

    fn path(exe: &str) -> PathBuf {
        if cfg!(windows) {
            format!("C:{exe}").into()
        } else {
            exe.into()
        }
    }
    pub fn row(pid: u32, name: &str, exe: &str, mib: Option<u64>) -> ProcessSnapshot {
        let mut m = ProcessMetrics::new(pid);
        m.start_ticks = Metric::Value(pid as u64 * 10);
        m.name = Metric::Value(name.into());
        m.executable = Metric::Value(path(exe));
        m.resident_bytes = mib.map_or(
            Metric::Missing(nerocore_engine::metrics::Unavailable::PermissionDenied),
            |n| Metric::Value(n << 20),
        );
        m.protection = Metric::Value(Protection::Unprotected);
        Sample {
            collected_at: Duration::ZERO,
            data: m,
        }
    }

    fn indices(lines: &[Line]) -> Vec<u32> {
        lines
            .iter()
            .filter_map(|l| match l {
                Line::Row { index, .. } => Some(*index as u32),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn sorting_filtering_and_grouping() {
        let rows = vec![
            row(1, "editor", "/usr/bin/editor", Some(300)),
            row(2, "web", "/usr/bin/web", Some(900)),
            row(3, "web", "/usr/bin/web", Some(100)),
            row(4, "hidden", "/usr/bin/hidden", None),
        ];
        let mut policy = Policy::default();
        policy.rules.push(toml_rule(
            "name='web'\nexecutables=['/usr/bin/web']\nsoft_mib=500",
        ));
        policy.protected.push(path("/usr/bin/editor"));
        let budgets = vec![nerocore_engine::budget::Usage {
            rule: "web".into(),
            representative: rows[1].data.identity().unwrap(),
            members: 2,
            rss_bytes: 1000 << 20,
            exceeded: true,
            warn: true,
        }];
        let c = Context {
            policy: &policy,
            budgets: &budgets,
            findings: &[],
        };
        let mut v = View::default();
        assert_eq!(
            indices(&build(&rows, &c, &v)),
            [1, 0, 2, 3],
            "largest first, missing last"
        );
        v.ascending = true;
        assert_eq!(indices(&build(&rows, &c, &v)), [3, 2, 0, 1]);
        v.ascending = false;
        v.query = "WEB".into();
        assert_eq!(indices(&build(&rows, &c, &v)), [1, 2]);
        v.query = "4".into();
        assert_eq!(indices(&build(&rows, &c, &v)), [3]);
        v.query.clear();
        v.filter = Filter::OverBudget;
        assert_eq!(indices(&build(&rows, &c, &v)), [1, 2]);
        v.filter = Filter::Protected;
        assert_eq!(indices(&build(&rows, &c, &v)), [0]);
        assert_eq!(c.budget(&rows[1].data), "Advisory 500 MiB · over");
        assert_eq!(c.budget(&rows[0].data), "—");
        v.filter = Filter::All;
        v.group = true;
        let lines = build(&rows, &c, &v);
        assert!(
            matches!(&lines[0], Line::Group { count: 2, rss, open: false, .. } if *rss == 1000 << 20)
        );
        assert_eq!(indices(&lines), [0, 3]);
        v.expanded
            .insert(path("/usr/bin/web").display().to_string());
        assert_eq!(indices(&build(&rows, &c, &v)), [1, 2, 0, 3]);
    }

    pub fn toml_rule(s: &str) -> Rule {
        let s = if cfg!(windows) {
            s.replace("'/", "'C:/")
        } else {
            s.to_owned()
        };
        let c = Config::parse(&format!("version=1\n[[policy.rules]]\n{s}")).unwrap();
        c.policy.rules[0].clone()
    }

    #[test]
    fn enforcement_label_and_targets_pin_identity() {
        let rows = [row(7, "db", "/opt/db", Some(10))];
        let mut policy = Policy::default();
        policy.rules.push(toml_rule("name='db'\nexecutables=['/opt/db']\nhard_mib=64\nactions=['enforce']\nscope='nerocore-db.scope'\naccept_limit_risk=true"));
        let c = Context {
            policy: &policy,
            budgets: &[],
            findings: &[],
        };
        assert_eq!(
            c.budget(&rows[0].data),
            if cfg!(target_os = "linux") {
                "Enforce opt-in 64 MiB"
            } else {
                "Advisory 64 MiB"
            }
        );
        let t = target(&rows[0].data).unwrap();
        assert_eq!((t.identity.pid, t.identity.start_ticks), (7, 70));
        let mut unknown = rows[0].data.clone();
        unknown.start_ticks = Metric::Missing(nerocore_engine::metrics::Unavailable::ProcessExited);
        assert!(target(&unknown).is_none());
    }

    #[test]
    fn an_upgraded_program_keeps_its_group_and_budget_but_no_approval() {
        let rows = [
            row(1, "db", "/opt/db", Some(100)),
            row(2, "db", "/opt/db (deleted)", Some(300)),
            row(3, "other", "/opt/other (deleted)", Some(10)),
        ];
        let mut policy = Policy::default();
        policy.rules.push(toml_rule("name='db'\nexecutables=['/opt/db']\nhard_mib=64\nactions=['enforce']\nscope='nerocore-db.scope'\naccept_limit_risk=true"));
        let budgets = [nerocore_engine::budget::Usage {
            rule: "db".into(),
            representative: rows[1].data.identity().unwrap(),
            members: 2,
            rss_bytes: 400 << 20,
            exceeded: true,
            warn: true,
        }];
        let c = Context {
            policy: &policy,
            budgets: &budgets,
            findings: &[],
        };
        let mut v = View {
            group: true,
            ..Default::default()
        };
        let lines = build(&rows, &c, &v);
        assert!(matches!(&lines[0], Line::Group { key, count: 2, rss, .. }
                if *key == path("/opt/db").display().to_string() && *rss == 400 << 20));
        assert_eq!(indices(&lines), [2]);
        v.group = false;
        for filter in [Filter::Ruled, Filter::OverBudget] {
            v.filter = filter;
            assert_eq!(indices(&build(&rows, &c, &v)), [1, 0]);
        }
        // The limit is shown, but the approval to enforce it does not apply.
        let [current, upgraded, other] = &rows;
        assert_eq!(c.budget(&upgraded.data), "Advisory 64 MiB · over");
        assert_eq!(c.rule(&upgraded.data).unwrap().name, "db");
        assert!(c.approval(&upgraded.data).is_none());
        assert_eq!(c.approval(&current.data).unwrap().name, "db");
        assert!(c.rule(&other.data).is_none());
    }

    #[test]
    fn narrow_tables_drop_columns() {
        assert_eq!(layout(1200.).len(), 8);
        let narrow = layout(500.);
        assert!(narrow.len() < 8 && narrow[0].0 == 0);
        assert!(
            narrow
                .iter()
                .all(|c| c.1 + c.2 <= 500f32.max(120. + 64. + 92. + 60.))
        );
    }
}
