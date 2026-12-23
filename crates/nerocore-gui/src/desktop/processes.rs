//! Virtualized process table. Only visible rows are laid out, and the sorted
//! view is rebuilt only when the scan or the view settings change.
use super::*;
use dialogs::{Dialog, RuleEditor, RuleMode};
use nerocore_engine::{
    apps::AppList,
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
const ROW: f32 = look::TARGET;
const HEADER: f32 = 28.;
/// The size of the text in the table.
const CELL: f32 = look::BODY;
/// The least and the most room for the details beside the table.
const DETAILS: [f32; 2] = [312., 520.];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Sort {
    Name,
    Pid,
    #[default]
    Memory,
    Swap,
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
const FILTERS: [(Filter, &str, &str); 6] = [
    (Filter::All, "Show all", "Everything that runs"),
    (
        Filter::Growing,
        "Growing",
        "Uses more memory than a moment ago",
    ),
    (
        Filter::Suspicious,
        "Suspicious growth",
        "Has grown for minutes without a pause",
    ),
    (
        Filter::OverBudget,
        "Over budget",
        "Uses more than its rule on the Automation page",
    ),
    (
        Filter::Ruled,
        "With rule",
        "Has a rule on the Automation page",
    ),
    (
        Filter::Protected,
        "Protected",
        "NeroCore never acts on these",
    ),
];

/// What a group is in every scan. Its name and its position in the list of
/// apps can change.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum GroupKey {
    /// The systemd unit of an app.
    Unit(String),
    /// The installed path of a program outside such units.
    Program(PathBuf),
    /// The name of a process whose program cannot be read.
    Name(String),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Group {
    pub key: GroupKey,
    pub name: String,
    /// Its processes in the scan. The totals are for all of them.
    pub count: usize,
    /// The processes that match the search and the filter.
    pub shown: usize,
    pub memory: Option<u64>,
    pub cache: Option<u64>,
    pub swap: Option<u64>,
    pub cpu: Option<u64>,
    /// Memory and swap are added up over the processes.
    pub estimate: bool,
    pub open: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Line {
    Group(Group),
    Row { index: usize, nested: bool },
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
    /// Every column that fits, not only the most useful ones.
    pub all_columns: bool,
    pub expanded: HashSet<GroupKey>,
    pub selected: Option<ProcessIdentity>,
    /// The selected group. A selected process comes first.
    pub selected_group: Option<GroupKey>,
    key: Option<Key>,
    pub lines: Vec<Line>,
    jump: bool,
}

impl View {
    /// What a new window shows: whole apps, largest first.
    pub fn new() -> Self {
        Self {
            group: true,
            ..Default::default()
        }
    }

    /// Drop the sorted and grouped rows. The next frame rebuilds them.
    pub fn forget(&mut self) {
        self.lines = Vec::new();
        self.key = None;
    }

    /// The selected line. A process in a closed group is found at its group.
    fn cursor(&self, scan: &ProcessList, lines: &[Line]) -> Option<usize> {
        let group = |key: &GroupKey| {
            lines
                .iter()
                .position(|l| matches!(l, Line::Group(g) if g.key == *key))
        };
        let Some(id) = self.selected else {
            return group(self.selected_group.as_ref()?);
        };
        let is = |r: &ProcessSnapshot| r.data.identity() == Ok(id);
        lines
            .iter()
            .position(|l| matches!(l, Line::Row { index, .. } if is(&scan.rows[*index])))
            .or_else(|| {
                let row = scan.rows.iter().find(|r| is(r))?;
                group(&group_key(&row.data, &scan.apps))
            })
    }

    fn group_selection(&self) -> Option<&GroupKey> {
        self.selected_group
            .as_ref()
            .filter(|_| self.group && self.selected.is_none())
    }

    fn select(&mut self, scan: &ProcessList, line: &Line) {
        match line {
            Line::Group(g) => {
                self.selected = None;
                self.selected_group = Some(g.key.clone());
            }
            Line::Row { index, .. } => {
                self.selected = scan.rows[*index].data.identity().ok();
                self.selected_group = None;
            }
        }
        self.jump = true;
    }

    /// Up and Down move the selection. Right opens a group. Left closes it,
    /// or goes from a process to its group.
    fn press(&mut self, scan: &ProcessList, lines: &[Line], key: egui::Key) {
        let at = self.cursor(scan, lines);
        // A process without a start time cannot be told from a later one.
        let selectable = |n: &usize| match &lines[*n] {
            Line::Group(_) => true,
            Line::Row { index, .. } => scan.rows[*index].data.identity().is_ok(),
        };
        let to = match (key, at) {
            (egui::Key::ArrowUp, Some(n)) => (0..n).rev().find(selectable),
            (egui::Key::ArrowDown, Some(n)) => (n + 1..lines.len()).find(selectable),
            (egui::Key::ArrowUp | egui::Key::ArrowDown, None) => (0..lines.len()).find(selectable),
            (_, Some(n)) => match &lines[n] {
                Line::Group(g) => {
                    if key == egui::Key::ArrowRight {
                        self.expanded.insert(g.key.clone());
                        self.jump = true;
                    } else {
                        self.expanded.remove(&g.key);
                    }
                    None
                }
                Line::Row { nested: true, .. } if key == egui::Key::ArrowLeft => {
                    lines[..n].iter().rposition(|l| matches!(l, Line::Group(_)))
                }
                Line::Row { .. } => None,
            },
            _ => None,
        };
        if let Some(n) = to {
            self.select(scan, &lines[n]);
        }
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

fn group_key(row: &ProcessMetrics, apps: &AppList) -> GroupKey {
    let app = val(row.app).and_then(|n| apps.apps.get(n as usize));
    match (app.and_then(|a| a.unit.as_ref()), &row.executable) {
        (Some(unit), _) => GroupKey::Unit(unit.clone()),
        (None, Metric::Value(p)) => GroupKey::Program(installed_path(p).to_owned()),
        (None, Metric::Missing(_)) => GroupKey::Name(name(row)),
    }
}

/// All groups of a scan, and the group of each row.
fn groups(rows: &[ProcessSnapshot], apps: &AppList) -> (Vec<Group>, Vec<usize>) {
    fn add(sum: &mut Option<u64>, n: Option<u64>) {
        if let Some(n) = n {
            *sum = Some(sum.unwrap_or(0).saturating_add(n));
        }
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut at: HashMap<GroupKey, usize> = HashMap::with_capacity(rows.len());
    let of = rows
        .iter()
        .map(|row| {
            let row = &row.data;
            let n = *at.entry(group_key(row, apps)).or_insert_with_key(|key| {
                let app = val(row.app).and_then(|n| apps.apps.get(n as usize));
                let measured = app.filter(|a| a.unit.is_some());
                groups.push(Group {
                    key: key.clone(),
                    name: app
                        .and_then(|a| val(a.name.clone()))
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| name(row)),
                    count: 0,
                    shown: 0,
                    memory: measured.and_then(|a| val(a.app_bytes)),
                    cache: measured.and_then(|a| val(a.cache_bytes)),
                    swap: measured.and_then(|a| val(a.swap_bytes)),
                    cpu: None,
                    estimate: measured.is_none_or(|a| a.estimate),
                    open: false,
                });
                groups.len() - 1
            });
            let g = &mut groups[n];
            g.count += 1;
            add(&mut g.cpu, val(row.cpu_bps).map(u64::from));
            if !matches!(g.key, GroupKey::Unit(_)) {
                add(&mut g.memory, val(row.resident_bytes));
                add(&mut g.swap, val(row.swap_bytes));
            }
            n
        })
        .collect();
    (groups, of)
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

/// What a line is sorted by. A missing value is below every measured one.
type Rank = (Option<i128>, String);

fn rank(row: &ProcessMetrics, sort: Sort) -> Rank {
    let n = match sort {
        Sort::Name => return (None, name(row).to_lowercase()),
        Sort::Pid => Some(row.pid.into()),
        Sort::Memory => val(row.resident_bytes).map(i128::from),
        Sort::Swap => val(row.swap_bytes).map(i128::from),
        Sort::Growth => val(row.growth_bytes_per_second).map(i128::from),
        Sort::Cpu => val(row.cpu_bps).map(i128::from),
    };
    (n, String::new())
}

/// Filter, sort (largest first unless ascending) and optionally group rows.
pub fn build(rows: &[ProcessSnapshot], apps: &AppList, c: &Context, v: &View) -> Vec<Line> {
    let query = v.query.trim().to_lowercase();
    let order = |a: &Rank, b: &Rank| if v.ascending { a.cmp(b) } else { b.cmp(a) };
    let mut found: Vec<(Rank, usize)> = (0..rows.len())
        .filter(|&i| keep(&rows[i].data, c, v.filter, &query))
        .map(|i| (rank(&rows[i].data, v.sort), i))
        .collect();
    found.sort_by(|a, b| {
        order(&a.0, &b.0).then_with(|| rows[a.1].data.pid.cmp(&rows[b.1].data.pid))
    });
    if !v.group {
        return found
            .into_iter()
            .map(|(_, index)| Line::Row {
                index,
                nested: false,
            })
            .collect();
    }
    let (groups, of) = groups(rows, apps);
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); groups.len()];
    let mut shown: Vec<(Rank, usize)> = Vec::new();
    for (first, i) in found {
        let n = of[i];
        if members[n].is_empty() {
            let g = &groups[n];
            let total = |n: Option<u64>| (n.map(i128::from), String::new());
            let rank = match v.sort {
                Sort::Name => (None, g.name.to_lowercase()),
                Sort::Memory => total(g.memory),
                Sort::Swap => total(g.swap),
                Sort::Cpu => total(g.cpu),
                // A group has no such value, so its first process counts.
                Sort::Pid | Sort::Growth => first,
            };
            shown.push((rank, n));
        }
        members[n].push(i);
    }
    shown.sort_by(|a, b| order(&a.0, &b.0));
    let mut out = Vec::new();
    for (_, n) in shown {
        let (g, members) = (&groups[n], &members[n]);
        // The figures of a single process say the same as its estimate.
        let alone = g.count == 1 && g.estimate;
        let open = v.expanded.contains(&g.key);
        if !alone {
            out.push(Line::Group(Group {
                shown: members.len(),
                open,
                ..g.clone()
            }));
        }
        if alone || open {
            out.extend(members.iter().map(|&index| Line::Row {
                index,
                nested: !alone,
            }));
        }
    }
    out
}

/// The size of an app. Estimates are marked as in `nerocore apps`.
pub fn app_size(bytes: Option<u64>, estimate: bool) -> String {
    let mark = if estimate && bytes.is_some() { "~" } else { "" };
    format!("{mark}{}", size(bytes))
}

/// What the memory of an app means, for tooltips and details.
pub fn about(estimate: bool, apps: &AppList) -> &'static str {
    if !estimate {
        "App memory is what the programs need, with shared memory counted once. File cache holds copies of files from the disk. Linux can free it when apps need RAM, so it is not part of app memory."
    } else if apps.unavailable.is_some() {
        "~ Estimate: the memory of all processes added up. Memory they share counts more than once. This system does not measure memory for each app."
    } else {
        "~ Estimate: the memory of all processes added up. Memory they share counts more than once, so it looks larger than a measured app."
    }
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

fn cpu(bps: Option<u64>) -> String {
    bps.map_or_else(|| "—".into(), |n| format!("{:.1}%", n as f32 / 100.))
}

fn cache(g: &Group) -> String {
    g.cache
        .map_or_else(|| "Not measured".into(), |n| size(Some(n)))
}

const COLUMNS: [(&str, Option<Sort>, f32); 9] = [
    ("Application", Some(Sort::Name), 0.),
    ("PID", Some(Sort::Pid), 68.),
    ("Memory", Some(Sort::Memory), 100.),
    ("% RAM", None, 66.),
    ("Swap", Some(Sort::Swap), 100.),
    ("Growth", Some(Sort::Growth), 104.),
    ("CPU", Some(Sort::Cpu), 72.),
    ("Budget", None, 150.),
    ("Protection", None, 100.),
];

/// The columns that answer "which app uses the most". The rest is in the
/// details of a process, or shown with "All columns".
const USEFUL: [usize; 4] = [0, 2, 3, 6];
/// Columns with text, which starts at the left.
const WORDS: [usize; 3] = [0, 7, 8];

/// The columns that narrow windows drop, first to last.
const OPTIONAL: [usize; 6] = [4, 7, 8, 6, 5, 3];

/// Column x offsets for the given width. Narrow windows drop columns before
/// squeezing the application name.
fn layout(width: f32, all: bool) -> Vec<(usize, f32, f32)> {
    let mut shown: Vec<usize> = if all {
        (0..COLUMNS.len()).collect()
    } else {
        USEFUL.to_vec()
    };
    let fixed = |s: &[usize]| s.iter().map(|&i| COLUMNS[i].2).sum::<f32>();
    for column in OPTIONAL {
        if width - fixed(&shown) >= 150. {
            break;
        }
        shown.retain(|&i| i != column);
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
        let lines = build(&scan.rows, &scan.apps, &c, v);
        self.procs.lines = lines;
        self.procs.key = Some(key);
    }

    fn controls(&mut self, ui: &mut Ui) {
        let p = self.p;
        ui.horizontal_wrapped(|ui| {
            let hint = format!("{}  Search name, path or PID", icon::MAGNIFYING_GLASS);
            let search = look::field(p, &mut self.procs.query, &hint).desired_width(230.);
            ui.add(search);
            let of = |f: Filter| {
                FILTERS
                    .iter()
                    .find(|x| x.0 == f)
                    .map_or("Show all", |x| x.1)
            };
            egui::ComboBox::from_id_salt("filter")
                .width(150.)
                .selected_text(of(self.procs.filter))
                .show_ui(ui, |ui| {
                    for (f, label, what) in FILTERS {
                        ui.selectable_value(&mut self.procs.filter, f, label)
                            .on_hover_text(what);
                    }
                });
            ui.checkbox(&mut self.procs.group, "Group by application")
                .on_hover_text("One line for each app instead of one for each process");
            ui.checkbox(&mut self.procs.all_columns, "All columns")
                .on_hover_text("Also swap, growth, budget, protection and PID, if there is room");
        });
        if let Some(scan) = &self.scan {
            let note = format!(
                "{} processes · scanned {} ago{}{}",
                scan.rows.len(),
                scan.age
                    .map_or_else(|| "—".into(), |a| format!("{}s", a.as_secs())),
                if scan.truncated {
                    " · list truncated"
                } else {
                    ""
                },
                if self.procs.group {
                    " · ~ marks estimates"
                } else {
                    ""
                }
            );
            let color = if scan.truncated { p.yellow } else { p.dim };
            ui.label(Text::new(note).small().color(color));
        }
    }

    fn header(&mut self, ui: &mut Ui, cols: &[(usize, f32, f32)]) {
        let p = self.p;
        let size = Vec2::new(ui.available_width(), HEADER);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        for &(i, x, w) in cols {
            let (label, sort, _) = COLUMNS[i];
            let cell = egui::Rect::from_min_size(rect.min + Vec2::new(x, 0.), Vec2::new(w, HEADER));
            let sorted = sort.is_some_and(|s| s == self.procs.sort);
            let arrow = match self.procs.ascending {
                _ if !sorted => "",
                true => icon::CARET_UP,
                false => icon::CARET_DOWN,
            };
            let sense = if sort.is_some() {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            };
            let resp = ui.interact(cell, ui.id().with(("column", i)), sense);
            if sort.is_some() {
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label)
                });
                look::row_back(ui, p, cell, &resp, false);
            }
            // Above the text of the column.
            let (at, align) = if WORDS.contains(&i) {
                (
                    cell.left_center() + Vec2::new(4., 0.),
                    egui::Align2::LEFT_CENTER,
                )
            } else {
                (
                    cell.right_center() - Vec2::new(10., 0.),
                    egui::Align2::RIGHT_CENTER,
                )
            };
            let text = match (sorted, WORDS.contains(&i)) {
                (false, _) => label.to_owned(),
                (true, true) => format!("{label} {arrow}"),
                (true, false) => format!("{arrow} {label}"),
            };
            let font = egui::FontId::proportional(look::SMALL);
            let ink = if sorted { p.text } else { p.dim };
            ui.painter().text(at, align, text, font, ink);
            let tip = if sort == Some(Sort::Memory) && self.procs.group {
                "Sort. Apps show app memory without file cache. Processes show resident memory, which includes shared memory and program files."
            } else {
                "Sort"
            };
            if let Some(s) = sort
                && resp.on_hover_text(tip).clicked()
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
        let p = self.p;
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
        let label = if protected {
            "Remove protection…"
        } else {
            "Protect application"
        };
        if ui
            .add_enabled(exe.is_some(), egui::Button::new(label))
            .clicked()
        {
            if let Some(e) = &exe {
                if protected {
                    self.dialog = Some(Dialog::Unprotect(e.clone()));
                } else {
                    self.operate(Operation::Protect {
                        path: e.clone(),
                        protected: true,
                        confirmed: false,
                    });
                }
            }
            ui.close();
        }
        let note = |ui: &mut Ui, text: &str| {
            if !menu {
                ui.add_space(-4.);
                ui.label(Text::new(text).small().color(p.dim));
            }
        };
        note(
            ui,
            if protected {
                "NeroCore never acts on it."
            } else {
                "NeroCore then never acts on it."
            },
        );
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
        note(
            ui,
            "To get a warning at a size, or to allow steps when memory is low.",
        );
        let protected = self.context().is_some_and(|(_, c)| c.protected(row));
        if menu {
            ui.separator();
        } else {
            ui.add_space(8.);
            ui.label(Text::new("Close it").size(look::TITLE));
            let text = "The safe way is to save your work and close the app in its own window.";
            let refusal = match () {
                () if !cfg!(target_os = "linux") => None,
                () if protected => Some("It is protected, so NeroCore does not close it."),
                () => self.refusal_of(row),
            };
            let text = refusal.map_or(text.into(), |why| format!("{text} {why}"));
            ui.label(Text::new(text).small().color(p.dim));
        }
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

    /// Why the daemon would refuse to close a process with these settings, so
    /// that nobody learns it only after the question.
    fn refusal_of(&self, row: &ProcessMetrics) -> Option<&'static str> {
        let a = &self.saved.automation;
        let (_, c) = self.context()?;
        let allowed = |x| c.approval(row).is_some_and(|r| r.actions.contains(&x));
        Some(match () {
            () if a.paused => "NeroCore refuses to close it while automation is paused.",
            () if !a.enabled => "NeroCore refuses to close it while automatic recovery is off.",
            () if a.dry_run => "In dry run, NeroCore only writes down what it would do.",
            () if !allowed(Action::Close) && !allowed(Action::Terminate) => {
                "NeroCore refuses to close it until a rule allows it."
            }
            () => return None,
        })
    }

    fn table(&mut self, ui: &mut Ui, height: f32, typing: bool) {
        let p = self.p;
        self.refresh_lines();
        ui.spacing_mut().item_spacing.y = 0.;
        let cols = layout(ui.available_width(), self.procs.all_columns);
        self.header(ui, &cols);
        ui.add_space(3.);
        let Some(scan) = self.scan.take() else {
            ui.colored_label(p.dim, "Waiting for a process scan");
            return;
        };
        if self.procs.lines.is_empty() {
            self.nothing_found(ui);
        }
        let total = self
            .status
            .as_ref()
            .and_then(|s| s.latest)
            .and_then(|s| val(s.data.physical_total_bytes));
        let lines = std::mem::take(&mut self.procs.lines);
        // Arrow keys move the selection when no text field has focus.
        if !typing && self.dialog.is_none() && !lines.is_empty() {
            use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
            let keys = [ArrowDown, ArrowUp, ArrowRight, ArrowLeft];
            for key in &keys[..if self.procs.group { 4 } else { 2 }] {
                if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, *key)) {
                    self.procs.press(&scan, &lines, *key);
                }
            }
        }
        let spacing = ui.spacing().item_spacing.y;
        let mut area = egui::ScrollArea::vertical()
            .id_salt("process-rows")
            .max_height(height)
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.procs.jump)
            && let Some(n) = self.procs.cursor(&scan, &lines)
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
                let font = egui::FontId::proportional(CELL);
                let cell = |i: usize| {
                    cols.iter()
                        .find(|c| c.0 == i)
                        .map(|c| (rect.left() + c.1, c.2))
                };
                let text = |i: usize, s: String, color: Color, right: bool| {
                    if let Some((x, w)) = cell(i) {
                        let mut job =
                            egui::text::LayoutJob::simple_singleline(s, font.clone(), color);
                        job.wrap = egui::text::TextWrapping::truncate_at_width(w - 10.);
                        let galley = painter.layout_job(job);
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
                    Line::Group(g) => {
                        let selected = self.procs.group_selection() == Some(&g.key);
                        look::row_back(ui, p, rect, &resp, selected);
                        let arrow = if g.open {
                            icon::CARET_DOWN
                        } else {
                            icon::CARET_RIGHT
                        };
                        let count = if g.shown < g.count {
                            format!("{} of {}", g.shown, g.count)
                        } else {
                            g.count.to_string()
                        };
                        text(0, format!("{arrow}  {}  ({count})", g.name), p.text, false);
                        text(2, app_size(g.memory, g.estimate), p.text, true);
                        text(3, percent(g.memory, total), p.dim, true);
                        text(4, app_size(g.swap, g.estimate), p.dim, true);
                        text(6, cpu(g.cpu), p.dim, true);
                        if resp.clicked() {
                            toggle = Some(g);
                        }
                        // Only over the sizes, so that it does not hide the names.
                        let sizes = resp.hover_pos().is_some_and(|at| {
                            [2, 3, 4]
                                .into_iter()
                                .filter_map(cell)
                                .any(|(x, w)| (x..x + w).contains(&at.x))
                        });
                        if sizes {
                            resp.on_hover_ui(|ui| {
                                ui.set_max_width(360.);
                                ui.strong(&g.name);
                                ui.label(format!("App memory: {}", app_size(g.memory, g.estimate)));
                                ui.label(format!("File cache: {}", cache(g)));
                                ui.label(format!("Swap: {}", app_size(g.swap, g.estimate)));
                                ui.colored_label(p.dim, about(g.estimate, &scan.apps));
                            });
                        }
                    }
                    Line::Row { index, nested } => {
                        let row = &scan.rows[*index].data;
                        let id = row.identity().ok();
                        let selected = id.is_some() && id == self.procs.selected;
                        look::row_back(ui, p, rect, &resp, selected);
                        let suspicious = c.finding(row).is_some();
                        let prefix = if *nested { "        " } else { "" };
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
                        // Beside apps, a process on its own is an estimate too.
                        let alone = self.procs.group && !nested;
                        text(2, app_size(val(row.resident_bytes), alone), p.text, true);
                        text(3, percent(val(row.resident_bytes), total), p.dim, true);
                        text(4, app_size(val(row.swap_bytes), alone), p.dim, true);
                        let g = val(row.growth_bytes_per_second);
                        text(
                            5,
                            growth(g),
                            if suspicious { p.yellow } else { p.dim },
                            true,
                        );
                        text(6, cpu(val(row.cpu_bps).map(u64::from)), p.dim, true);
                        text(
                            7,
                            c.budget(row),
                            if c.over(row) { p.red } else { p.dim },
                            false,
                        );
                        let prot = protection(row, &c);
                        text(
                            8,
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
        if let Some(g) = toggle {
            if !self.procs.expanded.remove(&g.key) {
                self.procs.expanded.insert(g.key.clone());
            }
            self.procs.selected = None;
            self.procs.selected_group = Some(g.key.clone());
        }
        if let Some(id) = select {
            self.procs.selected = id;
            self.procs.selected_group = None;
            self.budget = None;
        }
        self.procs.lines = lines;
        self.scan = Some(scan);
    }

    fn nothing_found(&mut self, ui: &mut Ui) {
        let v = &mut self.procs;
        ui.add_space(12.);
        if v.query.trim().is_empty() && v.filter == Filter::All {
            ui.colored_label(self.p.dim, "The latest scan found no processes.");
            return;
        }
        ui.colored_label(self.p.dim, "No process matches the search and the filter.");
        ui.add_space(8.);
        if ui.button("Show everything").clicked() {
            v.query.clear();
            v.filter = Filter::All;
        }
    }

    /// Select an app of the last scan on the Processes page.
    pub(super) fn show_app(&mut self, app: usize) {
        self.page = 1;
        let Some(scan) = &self.scan else { return };
        let mut rows = scan
            .rows
            .iter()
            .filter(|r| val(r.data.app) == Some(app as u32));
        let v = &mut self.procs;
        v.query.clear();
        v.filter = Filter::All;
        v.group = true;
        v.jump = true;
        let Some(first) = rows.next() else { return };
        let alone = rows.next().is_none() && scan.apps.apps.get(app).is_none_or(|a| a.estimate);
        // An estimate for a single process has no group of its own.
        if alone {
            v.selected = first.data.identity().ok();
            v.selected_group = None;
        } else {
            v.selected = None;
            v.selected_group = Some(group_key(&first.data, &scan.apps));
        }
        self.budget = None;
    }

    /// The figures of a group. Actions are for one exact process only.
    fn group_details(&mut self, ui: &mut Ui, key: &GroupKey) {
        let p = self.p;
        let group = self.procs.lines.iter().find_map(|l| match l {
            Line::Group(g) if g.key == *key => Some(g),
            _ => None,
        });
        let (Some(g), Some(scan)) = (group, &self.scan) else {
            ui.colored_label(p.dim, "The selected app is not in the list now.");
            return;
        };
        ui.add(egui::Label::new(look::title(&g.name)).wrap());
        ui.label(Text::new(app_size(g.memory, g.estimate)).size(look::DISPLAY));
        ui.add_space(6.);
        ui.label(Text::new("Its processes").size(look::TITLE));
        ui.add(
            egui::Label::new(
                Text::new("To protect, limit or close something, select the process. NeroCore never acts on a whole app from here.")
                    .small()
                    .color(p.dim),
            )
            .wrap(),
        );
        let mut rows: Vec<_> = scan
            .rows
            .iter()
            .filter(|r| r.data.identity().is_ok() && group_key(&r.data, &scan.apps) == *key)
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(val(r.data.resident_bytes)));
        const FIRST: usize = 6;
        let mut chosen = None;
        for row in rows.iter().take(FIRST) {
            let row = &row.data;
            let text = [
                format!("{}  ·  PID {}", name(row), row.pid),
                size(val(row.resident_bytes)),
            ];
            if pick(ui, p, &text).clicked() {
                chosen = row.identity().ok();
            }
        }
        if rows.len() > FIRST {
            let more = rows.len() - FIRST;
            let text = format!("{more} smaller ones are in the list. Open the app there.");
            ui.label(Text::new(text).small().color(p.dim));
        }
        ui.add_space(6.);
        ui.add(
            egui::Label::new(
                Text::new(about(g.estimate, &scan.apps))
                    .small()
                    .color(p.dim),
            )
            .wrap(),
        );
        figures(
            ui,
            p,
            &[
                ("App memory", app_size(g.memory, g.estimate)),
                ("File cache", cache(g)),
                ("Swap", app_size(g.swap, g.estimate)),
                ("CPU", cpu(g.cpu)),
                ("Processes", g.count.to_string()),
            ],
        );
        let origin = match key {
            GroupKey::Unit(unit) => unit.clone(),
            GroupKey::Program(path) => path.display().to_string(),
            GroupKey::Name(_) => "Program unavailable".into(),
        };
        ui.add(egui::Label::new(Text::new(origin).small().color(p.dim)).wrap());
        if let Some(id) = chosen {
            self.procs.selected = Some(id);
            self.procs.selected_group = None;
            self.procs.expanded.insert(key.clone());
            self.procs.jump = true;
            self.budget = None;
        }
    }

    fn details(&mut self, ui: &mut Ui) {
        let p = self.p;
        let Some(id) = self.procs.selected else {
            if let Some(key) = self.procs.group_selection().cloned() {
                return self.group_details(ui, &key);
            }
            ui.label(look::title("Select an app"));
            for text in [
                "Click an app in the list to see what it uses and which processes it has.",
                "Select one process to protect it, to give it a memory rule or to close it.",
                "The Up and Down keys move through the list. Right opens an app, Left closes it in the list.",
            ] {
                ui.colored_label(p.dim, text);
            }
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
        if let Some(scan) = &self.scan {
            let key = group_key(&row, &scan.apps);
            let mut lines = self.procs.lines.iter();
            let app = lines.any(|l| matches!(l, Line::Group(g) if g.key == key));
            if app
                && ui
                    .button(format!("{}  Whole app", icon::ARROW_LEFT))
                    .clicked()
            {
                self.procs.selected = None;
                self.procs.selected_group = Some(key);
                self.procs.jump = true;
                return;
            }
        }
        ui.add(egui::Label::new(look::title(name(&row))).wrap());
        ui.label(Text::new(size(val(row.resident_bytes))).size(look::DISPLAY));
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
        if points.len() < 2 {
            ui.label(
                Text::new("The graph fills as new scans arrive.")
                    .small()
                    .color(p.dim),
            );
        } else {
            dashboard::plot(ui, p, &points, span, 100., " MiB", max);
        }
        // The same actions as the row menu, reachable by keyboard.
        self.row_menu(ui, &row, false);
        if approval.is_some()
            && let Some(t) = target(&row)
            && ui
                .button("Check limit")
                .on_hover_text(
                    "Ask the daemon whether this rule's limit is advisory, eligible or enforced",
                )
                .clicked()
        {
            self.operate(Operation::Budget { target: t });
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
        ui.add_space(6.);
        let exe = match &row.executable {
            Metric::Value(path) => path.display().to_string(),
            Metric::Missing(r) => format!("Unavailable ({r:?})"),
        };
        ui.add(egui::Label::new(Text::new(exe).small().color(p.dim)).wrap());
        figures(
            ui,
            p,
            &[
                ("Protection", prot.into()),
                ("Budget", budget_label),
                ("PID", row.pid.to_string()),
                (
                    "Parent PID",
                    val(row.parent_pid).map_or("—".into(), |n| n.to_string()),
                ),
                ("Resident", size(val(row.resident_bytes))),
                ("Private", size(val(row.private_bytes))),
                ("Swap", size(val(row.swap_bytes))),
                ("Virtual", size(val(row.virtual_bytes))),
                ("Growth", growth(val(row.growth_bytes_per_second))),
                ("CPU", cpu(val(row.cpu_bps).map(u64::from))),
                (
                    "Owner UID",
                    match &row.owner_id {
                        Metric::Value(u) => u.clone(),
                        _ => "—".into(),
                    },
                ),
            ],
        );
    }

    pub(super) fn processes(&mut self, ui: &mut Ui, typing: bool) {
        self.controls(ui);
        ui.add_space(2.);
        let p = self.p;
        let height = ui.available_height();
        let details = |app: &mut Self, ui: &mut Ui| {
            egui::ScrollArea::vertical()
                .id_salt("details")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(ui.available_width() - 6.);
                    app.details(ui);
                });
        };
        if ui.available_width() > 760. {
            // Always in the same place, so that nothing moves after a click.
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 16.;
                let [least, most] = DETAILS;
                let beside = (ui.available_width() * 0.34).clamp(least, most);
                let w = ui.available_width() - beside - 16.;
                ui.allocate_ui_with_layout(
                    Vec2::new(w, height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| self.table(ui, height - HEADER - 3., typing),
                );
                let margin = egui::Margin::symmetric(16, 14);
                p.card().inner_margin(margin).show(ui, |ui| {
                    ui.set_height(height - 30.);
                    ui.vertical(|ui| details(self, ui));
                });
            });
            return;
        }
        let shown = self.procs.selected.is_some() || self.procs.group_selection().is_some();
        let split = if shown { height * 0.45 } else { height };
        ui.scope(|ui| self.table(ui, split - HEADER - 3., typing));
        if shown {
            ui.separator();
            details(self, ui);
        }
    }
}

/// Names and values below each other.
fn figures(ui: &mut Ui, p: Palette, all: &[(&str, String)]) {
    egui::Grid::new("figures")
        .num_columns(2)
        .spacing([16., 2.])
        .min_row_height(22.)
        .show(ui, |ui| {
            for (name, value) in all {
                ui.colored_label(p.dim, *name);
                ui.label(value);
                ui.end_row();
            }
        });
}

/// A line with a name and a size that leads to a process.
fn pick(ui: &mut Ui, p: Palette, [name, size]: &[String; 2]) -> egui::Response {
    let wide = Vec2::new(ui.available_width(), look::TARGET);
    let (rect, response) = ui.allocate_exact_size(wide, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
    let line = egui::Stroke::new(1_f32, p.border);
    ui.painter().hline(rect.x_range(), rect.bottom(), line);
    look::row_back(ui, p, rect, &response, false);
    let font = egui::FontId::proportional(CELL);
    let painter = ui.painter();
    let right = rect.right_center() - Vec2::new(4., 0.);
    let text = format!("{size}  {}", icon::CARET_RIGHT);
    let used = painter.text(
        right,
        egui::Align2::RIGHT_CENTER,
        text,
        font.clone(),
        p.text,
    );
    let mut job = egui::text::LayoutJob::simple_singleline(name.clone(), font, p.text);
    job.wrap = egui::text::TextWrapping::truncate_at_width(used.left() - rect.left() - 14.);
    let galley = painter.layout_job(job);
    let y = rect.center().y - galley.size().y / 2.;
    painter.galley(egui::pos2(rect.left() + 4., y), galley, p.text);
    response
}

/// The beginning of a name that is too long for a button.
pub fn shorten(name: &str, most: usize) -> String {
    if name.chars().count() <= most {
        return name.into();
    }
    let start: String = name.chars().take(most - 1).collect();
    format!("{}…", start.trim_end())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use nerocore_engine::{
        apps::App,
        metrics::{Metric, Sample, Unavailable},
    };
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
            indices(&build(&rows, &AppList::default(), &c, &v)),
            [1, 0, 2, 3],
            "largest first, missing last"
        );
        v.ascending = true;
        assert_eq!(
            indices(&build(&rows, &AppList::default(), &c, &v)),
            [3, 2, 0, 1]
        );
        v.ascending = false;
        v.query = "WEB".into();
        assert_eq!(indices(&build(&rows, &AppList::default(), &c, &v)), [1, 2]);
        v.query = "4".into();
        assert_eq!(indices(&build(&rows, &AppList::default(), &c, &v)), [3]);
        v.query.clear();
        v.filter = Filter::OverBudget;
        assert_eq!(indices(&build(&rows, &AppList::default(), &c, &v)), [1, 2]);
        v.filter = Filter::Protected;
        assert_eq!(indices(&build(&rows, &AppList::default(), &c, &v)), [0]);
        assert_eq!(c.budget(&rows[1].data), "Advisory 500 MiB · over");
        assert_eq!(c.budget(&rows[0].data), "—");
        v.filter = Filter::All;
        v.group = true;
        let lines = build(&rows, &AppList::default(), &c, &v);
        assert!(
            matches!(&lines[0], Line::Group(g) if g.count == 2 && !g.open && g.estimate && g.memory == Some(1000 << 20))
        );
        assert_eq!(indices(&lines), [0, 3]);
        v.expanded.insert(GroupKey::Program(path("/usr/bin/web")));
        assert_eq!(
            indices(&build(&rows, &AppList::default(), &c, &v)),
            [1, 2, 0, 3]
        );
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
        let lines = build(&rows, &AppList::default(), &c, &v);
        assert!(matches!(&lines[0], Line::Group(g) if g.count == 2
                && g.key == GroupKey::Program(path("/opt/db"))
                && g.memory == Some(400 << 20)));
        assert_eq!(indices(&lines), [2]);
        v.group = false;
        for filter in [Filter::Ruled, Filter::OverBudget] {
            v.filter = filter;
            assert_eq!(indices(&build(&rows, &AppList::default(), &c, &v)), [1, 0]);
        }
        // The limit is shown, but the approval to enforce it does not apply.
        let [current, upgraded, other] = &rows;
        assert_eq!(c.budget(&upgraded.data), "Advisory 64 MiB · over");
        assert_eq!(c.rule(&upgraded.data).unwrap().name, "db");
        assert!(c.approval(&upgraded.data).is_none());
        assert_eq!(c.approval(&current.data).unwrap().name, "db");
        assert!(c.rule(&other.data).is_none());
    }

    fn mib(n: u64) -> Metric<u64> {
        Metric::Value(n << 20)
    }

    fn unit(name: &str, memory: Metric<u64>, swap: Metric<u64>) -> App {
        App {
            unit: Some(name.into()),
            app_bytes: memory,
            cache_bytes: mib(40),
            swap_bytes: swap,
            ..Default::default()
        }
    }

    #[test]
    fn apps_show_their_totals_and_every_process_stays_reachable() {
        let gone = Metric::Missing(Unavailable::ProcessExited);
        let outside = Metric::Missing(Unavailable::Unsupported);
        let make = |pid, name, exe, mib_, swap, cpu, app| {
            let mut r = row(pid, name, exe, Some(mib_));
            r.data.swap_bytes = mib(swap);
            r.data.cpu_bps = Metric::Value(cpu);
            r.data.app = app;
            r
        };
        let mut rows = vec![
            // One app with two programs, whose processes share memory.
            make(1, "shell", "/usr/bin/shell", 300, 1, 100, Metric::Value(0)),
            make(2, "tool", "/usr/bin/tool", 290, 2, 250, Metric::Value(0)),
            // The same program in an app of its own.
            make(3, "tool", "/usr/bin/tool", 50, 9, 5, Metric::Value(1)),
            // A program outside every app, also after an upgrade.
            make(4, "panel", "/usr/bin/panel", 100, 3, 7, outside),
            make(5, "panel", "/usr/bin/panel (deleted)", 200, 4, 8, outside),
            make(6, "single", "/usr/bin/single", 20, 0, 0, outside),
            // Its app ended or was over the limit. The program is the same.
            make(7, "panel", "/usr/bin/panel", 1, 0, 0, gone),
            make(8, "kernel", "/", 0, 0, 0, outside),
        ];
        rows[7].data.executable = Metric::Missing(Unavailable::PermissionDenied);
        rows[7].data.resident_bytes = Metric::Missing(Unavailable::Unsupported);
        let mut apps = AppList {
            apps: vec![
                unit("app-shell.scope", mib(310), mib(5)),
                unit(
                    "app-tool.scope",
                    mib(400),
                    Metric::Missing(Unavailable::Unsupported),
                ),
            ],
            ..Default::default()
        };
        apps.finish(&mut rows);
        let c = Context {
            policy: &Policy::default(),
            budgets: &[],
            findings: &[],
        };
        let mut v = View {
            group: true,
            ..Default::default()
        };
        // Each line as a group with its name and size, or as a process.
        let show = |v: &View| -> Vec<String> {
            build(&rows, &apps, &c, v)
                .iter()
                .map(|l| match l {
                    Line::Group(g) => format!("{} {}", g.name, app_size(g.memory, g.estimate)),
                    Line::Row { index, .. } => rows[*index].data.pid.to_string(),
                })
                .collect()
        };
        let [tool, shell, panel] = ["tool 400.0 MiB", "shell 310.0 MiB", "panel ~301.0 MiB"];
        assert_eq!(show(&v), [tool, shell, panel, "6", "8"]);
        let lines = build(&rows, &apps, &c, &v);
        let Line::Group(g) = &lines[1] else { panic!() };
        assert_eq!((g.count, g.cpu, g.swap), (2, Some(350), Some(5 << 20)));
        assert_eq!((g.cache, g.estimate), (Some(40 << 20), false));
        let Line::Group(g) = &lines[2] else { panic!() };
        assert_eq!((g.count, g.swap, g.cache), (3, Some(7 << 20), None));

        v.sort = Sort::Swap;
        assert_eq!(show(&v), [panel, shell, "6", "8", tool], "missing last");
        v.sort = Sort::Cpu;
        assert_eq!(show(&v), [shell, panel, tool, "6", "8"]);
        v.sort = Sort::Name;
        v.ascending = true;
        assert_eq!(show(&v), ["8", panel, shell, "6", tool], "A to Z");
        v.group = false;
        assert_eq!(show(&v), ["8", "4", "5", "7", "1", "6", "2", "3"]);
        v.sort = Sort::Swap;
        v.ascending = false;
        assert_eq!(show(&v), ["3", "5", "4", "2", "1", "6", "7", "8"]);

        // Every process appears once when all groups are open.
        v.group = true;
        v.expanded = build(&rows, &apps, &c, &v)
            .into_iter()
            .filter_map(|l| match l {
                Line::Group(g) => Some(g.key),
                _ => None,
            })
            .collect();
        let mut all = indices(&build(&rows, &apps, &c, &v));
        all.sort();
        assert_eq!(all, (0..8).collect::<Vec<_>>());
        // A search shows the matching processes with the total of the app.
        v.query = "shell".into();
        assert_eq!(show(&v), [shell, "1"]);
        let Line::Group(g) = &build(&rows, &apps, &c, &v)[0] else {
            panic!()
        };
        assert_eq!((g.shown, g.count), (1, 2));
    }

    /// As many processes as in a large scan, most of them programs of their
    /// own, which is the most work for the groups.
    #[test]
    fn building_the_list_of_4096_rows_is_fast() {
        const ROWS: u32 = 4096;
        let mut apps = AppList {
            apps: (0..400)
                .map(|i| unit(&format!("app-{i}.scope"), mib(i), mib(i)))
                .collect(),
            ..Default::default()
        };
        let mut rows: Vec<_> = (0..ROWS)
            .map(|i| {
                let exe = format!("/usr/lib/programs/some-long-folder/program-{i}");
                let mut r = row(i + 1, &format!("Program {i}"), &exe, Some(i as u64 % 700));
                r.data.app = if i < 800 {
                    Metric::Value(i % 400)
                } else {
                    Metric::Missing(Unavailable::Unsupported)
                };
                r
            })
            .collect();
        apps.finish(&mut rows);
        let c = Context {
            policy: &Policy::default(),
            budgets: &[],
            findings: &[],
        };
        for group in [false, true] {
            for sort in [Sort::Memory, Sort::Name] {
                let v = View {
                    group,
                    sort,
                    query: "program".into(),
                    ..Default::default()
                };
                let mut lines = 0;
                // The fastest of several runs, because other tests also run.
                let time = (0..5)
                    .map(|_| {
                        let start = std::time::Instant::now();
                        lines = build(&rows, &apps, &c, &v).len();
                        start.elapsed()
                    })
                    .min()
                    .unwrap();
                eprintln!("4,096 rows, grouped {group}, by {sort:?}: {time:?}");
                assert_eq!(lines, if group { 400 + 4096 - 800 } else { 4096 });
                // A search through all groups for each row takes far longer.
                let limit = if cfg!(debug_assertions) { 250 } else { 100 };
                assert!(time < Duration::from_millis(limit), "{time:?}");
            }
        }
    }

    #[test]
    fn the_longest_figures_are_not_cut() {
        let ctx = egui::Context::default();
        style(&ctx);
        let _ = ctx.run(Default::default(), |ctx| {
            for (column, text) in [
                (1, "4194304".to_owned()),
                (2, app_size(Some((1 << 30) - 1), true)),
                (2, app_size(Some(1023 << 30), true)),
                (3, percent(Some(1), Some(1))),
                (4, app_size(Some((1 << 30) - 1), true)),
                (6, cpu(Some(32_000))),
            ] {
                let font = egui::FontId::proportional(CELL);
                let galley = ctx.fonts_mut(|f| f.layout_no_wrap(text, font, Color::WHITE));
                let room = COLUMNS[column].2 - 10.;
                assert!(galley.size().x <= room, "{} of {room}", galley.size().x);
            }
        });
    }

    #[test]
    fn narrow_tables_drop_columns() {
        let shown = |width| -> Vec<usize> { layout(width, true).iter().map(|c| c.0).collect() };
        assert_eq!(shown(1200.), [0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(shown(910.), [0, 1, 2, 3, 4, 5, 6, 7, 8]);
        // The table in a window of the default size answers "what uses the most".
        let simple: Vec<_> = layout(544., false).iter().map(|c| COLUMNS[c.0].0).collect();
        assert_eq!(simple, ["Application", "Memory", "% RAM", "CPU"]);
        assert_eq!(COLUMNS[4].0, "Swap");
        assert_eq!(shown(850.), [0, 1, 2, 3, 5, 6, 7, 8], "swap goes first");
        assert_eq!(shown(700.), [0, 1, 2, 3, 5, 6, 8], "then the budget");
        assert_eq!(shown(300.), [0, 1, 2]);
        let narrow = layout(500., true);
        assert!(narrow.iter().all(|c| c.1 + c.2 <= 500.));
    }
}
