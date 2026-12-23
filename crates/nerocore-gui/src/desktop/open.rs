//! "Open app with limit…": choose an installed app and a memory limit. Files,
//! systemd and `/proc` are only used in threads, never while drawing. An
//! opened app does not depend on this window, but only this window can tell
//! that the app reached its limit.
use super::*;
use nerocore_engine::{
    entry::sandbox,
    limit::{Kill, Limits, size_text},
};
use nerocore_platform::linux::{
    entries::{self, Apps, Places},
    limit::{Effective, Host, available_ram, total_ram},
    open::{self, Checks, Event as Step, Failure, Place},
};
use std::sync::mpsc::SyncSender;

const TITLE: &str = "Open app with limit";
pub const RISK: &str =
    "If the app reaches this limit, Linux may close it and unsaved work may be lost.";
/// One step of the slider.
const STEP: u64 = 256 << 20;
/// Below this, the dialog doubts that the app can open.
const SMALL: u64 = 1 << 30;
/// Apps that are watched at the same time, each by its own threads.
const MAX_WATCHED: usize = 16;
/// How often the RAM and the running copies are looked up while choosing.
const LOOK: Duration = Duration::from_secs(2);

/// Total and available RAM in bytes.
#[derive(Clone, Copy, Default)]
pub struct Ram {
    pub total: Option<u64>,
    pub available: Option<u64>,
}

impl Ram {
    fn now() -> Self {
        Self {
            total: total_ram(),
            available: available_ram(),
        }
    }
}

pub enum Request {
    Load,
    /// Look for a running copy.
    Check(entries::App),
    Open {
        id: u64,
        app: entries::App,
        limits: Limits,
    },
}

pub enum Reply {
    Loaded {
        apps: Apps,
        ram: Ram,
        /// Why no limit can be set on this computer.
        problem: Option<String>,
    },
    Checked {
        app: String,
        running: bool,
        ram: Ram,
    },
    Step(u64, Step),
    Failed(u64, Failure),
}

/// Where a thread sends its replies.
#[derive(Clone)]
pub struct Post {
    replies: SyncSender<Reply>,
    ctx: egui::Context,
}

impl Post {
    pub fn send(&self, reply: Reply) {
        // Without a receiver, the window is gone.
        if self.replies.send(reply).is_ok() {
            self.ctx.request_repaint();
        }
    }
}

/// Carries out a request in a thread.
fn work(request: Request, post: Post) {
    std::thread::spawn(move || match request {
        Request::Load => {
            let host = Host::current().map_err(|e| e.to_string());
            post.send(Reply::Loaded {
                problem: host.and_then(|h| h.check().map(drop)).err(),
                apps: Places::current().apps(),
                ram: Ram::now(),
            });
        }
        Request::Check(app) => post.send(Reply::Checked {
            running: entries::running(&app, &Places::current()),
            ram: Ram::now(),
            app: app.id,
        }),
        Request::Open { id, app, limits } => {
            if let Err(e) = start(app, limits, |step| post.send(Reply::Step(id, step))) {
                post.send(Reply::Failed(id, e));
            }
        }
    });
}

fn start(app: entries::App, limits: Limits, report: impl Fn(Step) + Sync) -> Result<(), Failure> {
    let mut host = Host::current().map_err(|e| Failure::NotOpened(e.to_string()))?;
    // This program is the gate. Unlike its path, this link still leads to it
    // after an update replaced the file.
    host.gate[0] = format!("/proc/{}/exe", std::process::id()).into();
    let app = open::App {
        command: app.command.map_err(Failure::NotOpened)?,
        folder: app.folder,
        name: app.id.trim_end_matches(".desktop").to_owned(),
    };
    let prepare = |command: &mut std::process::Command| {
        command.env_clear_gpu_choice();
    };
    open::open(host, &app, limits, Checks::default(), prepare, report)
}

/// An app that was opened here.
struct Opened {
    id: u64,
    name: String,
    limits: Limits,
    state: State,
    /// Nothing of it is left in the scope.
    over: bool,
}

enum State {
    Starting,
    Checking(Effective),
    Placed(Effective, Place),
    /// What to tell the user, if anything.
    Ended(Option<String>),
    Failed(Failure),
}

impl Opened {
    fn step(&mut self, step: Step) {
        self.state = match (step, &self.state) {
            (Step::Started(limits), _) => State::Checking(limits),
            (Step::Placed(place), State::Checking(e) | State::Placed(e, _)) => {
                State::Placed(*e, place)
            }
            (Step::Placed(_), _) => return,
            (Step::Ended { early, code, kill }, state) => {
                self.over = true;
                let text = self.end(early, code, kill);
                // Parts of it may live on outside, which matters more.
                if let State::Placed(_, Place::Partly { .. } | Place::Outside { .. }) = state
                    && text.is_none()
                {
                    return;
                }
                State::Ended(text)
            }
        };
    }

    fn end(&self, early: bool, code: u8, kill: Kill) -> Option<String> {
        let name = &self.name;
        let kill = match kill {
            // Do not raise doubts about an app that ended by itself.
            Kill::Unknown if !matches!(code, 137 | 143) => None,
            kill => kill.text(self.limits, code != 0),
        };
        // The same unit as on the slider.
        let limit = self.limits.hard;
        let kill = kill.map(|text| text.replace(&size_text(limit), &size(Some(limit))));
        match (kill, early) {
            (Some(text), _) => Some(format!("{name}: {text}")),
            (None, false) => None,
            (None, true) if code == 0 => Some(format!(
                "{name} ended right after it started, without an error. If you see its window, another copy shows it, and the limit does not apply there."
            )),
            (None, true) => Some(format!(
                "{name} ended right after it started, with exit code {code}. Nothing runs with the limit."
            )),
        }
    }

    /// What to say now, and whether it is bad news.
    fn text(&self) -> (String, bool) {
        let name = &self.name;
        let limit = size(Some(self.limits.hard));
        let (does, applies) = match self.over {
            false => ("does", "applies"),
            true => ("did", "applied"),
        };
        let units = |units: &[String]| match units {
            [] => "another group".to_owned(),
            units => units.join(", "),
        };
        match &self.state {
            State::Starting => (format!("Opening {name}…"), false),
            State::Checking(_) => (
                format!("{name} was started. Checking whether the limit applies…"),
                false,
            ),
            State::Placed(e, Place::Inside) => {
                let mut text = format!("The limit of {limit} applies to {name}.");
                if let Some(outer) = e.outer {
                    let outer = size(Some(outer));
                    text += &format!(" A group around it has a lower limit of {outer}.");
                }
                if e.swap != Some(0) {
                    text += " It can still use swap.";
                }
                (text, false)
            }
            State::Placed(_, Place::Partly { outside, units: u }) => (
                format!(
                    "The limit of {limit} {applies} only to a part of {name}. Processes that moved to {}: {outside}. The limit {does} not apply there.",
                    units(u)
                ),
                true,
            ),
            State::Placed(_, Place::Outside { units: u }) => (
                format!(
                    "The limit {does} not apply to {name}, because it moved to {} after it started.",
                    units(u)
                ),
                true,
            ),
            State::Ended(Some(text)) => (text.clone(), true),
            State::Ended(None) => (format!("{name} no longer runs with the limit."), false),
            State::Failed(Failure::NotOpened(e)) => (format!("{name} was not opened: {e}."), true),
            State::Failed(Failure::Lost(e)) => (
                format!("NeroCore lost track of {name}, which may still run ({e})."),
                true,
            ),
        }
    }
}

struct Loaded {
    apps: Vec<entries::App>,
    /// The name to show for each app.
    names: Vec<String>,
    unusable: usize,
    truncated: bool,
    problem: Option<String>,
}

struct Dialog {
    loaded: Option<Loaded>,
    ram: Ram,
    search: String,
    /// Positions of the apps that match the search.
    matches: Vec<usize>,
    selected: Option<usize>,
    /// The selected app seems to run already.
    running: bool,
    /// When the last look was asked for, and whether it is unanswered.
    looked: Option<Instant>,
    looking: bool,
    steps: u64,
    /// Bring the selected app into view, and the search field into focus.
    reveal: bool,
    focus: bool,
    /// The app that was opened from this dialog.
    result: Option<u64>,
}

impl Dialog {
    fn new() -> Self {
        Self {
            loaded: None,
            ram: Ram::default(),
            search: String::new(),
            matches: Vec::new(),
            selected: None,
            running: false,
            looked: None,
            looking: false,
            steps: 1,
            reveal: false,
            focus: true,
            result: None,
        }
    }

    fn app(&self) -> Option<&entries::App> {
        self.loaded.as_ref()?.apps.get(self.selected?)
    }

    fn max_steps(&self) -> u64 {
        (self.ram.total.unwrap_or(16 << 30) / STEP).max(2)
    }

    fn filter(&mut self) {
        let Some(loaded) = &self.loaded else { return };
        let query = self.search.trim().to_lowercase();
        let hit = |text: &str| text.to_lowercase().contains(&query);
        self.matches = (0..loaded.apps.len())
            .filter(|i| {
                let app = &loaded.apps[*i];
                hit(&loaded.names[*i]) || hit(&app.name) || hit(&app.id)
            })
            .collect();
    }

    fn select(&mut self, app: Option<usize>) {
        if self.selected != app {
            self.selected = app;
            self.running = false;
            self.looked = None;
        }
    }

    /// Move the selection by one match.
    fn step(&mut self, down: bool) {
        let at = self.matches.iter().position(|i| Some(*i) == self.selected);
        let next = match at {
            None => 0,
            Some(i) if down => i + 1,
            Some(i) => i.saturating_sub(1),
        };
        if let Some(app) = self.matches.get(next) {
            self.select(Some(*app));
            self.reveal = true;
        }
    }
}

/// Half of the RAM, or less if less is available, in steps of the slider.
fn suggested(ram: Ram) -> u64 {
    let half = ram.total.unwrap_or(4 << 30) / 2;
    let free = ram.available.unwrap_or(half);
    (half.min(free).max(SMALL) / STEP).max(1)
}

/// The command as someone would type it in a terminal.
fn typed(command: &[String]) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-+=./:,@%".contains(c);
    let words = command.iter().map(|w| {
        if !w.is_empty() && w.chars().all(plain) {
            w.clone()
        } else {
            format!("'{}'", w.replace('\'', r"'\''"))
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

pub struct View {
    work: Box<dyn Fn(Request, Post)>,
    replies: Receiver<Reply>,
    sender: SyncSender<Reply>,
    dialog: Option<Dialog>,
    /// Only one thread at a time reads the application folders.
    loading: bool,
    opened: Vec<Opened>,
    next: u64,
}

impl Default for View {
    fn default() -> Self {
        let (sender, replies) = mpsc::sync_channel(32);
        Self {
            work: Box::new(work),
            replies,
            sender,
            dialog: None,
            loading: false,
            opened: Vec::new(),
            next: 0,
        }
    }
}

impl View {
    fn ask(&self, ctx: &egui::Context, request: Request) {
        let post = Post {
            replies: self.sender.clone(),
            ctx: ctx.clone(),
        };
        (self.work)(request, post);
    }

    fn open(&mut self, ctx: &egui::Context) {
        self.dialog = Some(Dialog::new());
        if !self.loading {
            self.loading = true;
            self.ask(ctx, Request::Load);
        }
    }

    /// Something to show outside of the dialog.
    fn receive(&mut self, ctx: &egui::Context, reply: Reply) -> Option<(String, bool)> {
        let (id, step) = match reply {
            Reply::Loaded { apps, ram, problem } => {
                self.loading = false;
                let dialog = self.dialog.as_mut()?;
                let font = egui::FontId::proportional(14.);
                // The bundled font does not have every script.
                let name = |app: &entries::App| match &app.local_name {
                    Some(n) if ctx.fonts_mut(|f| f.has_glyphs(&font, n)) => n.clone(),
                    _ => app.name.clone(),
                };
                dialog.loaded = Some(Loaded {
                    names: apps.apps.iter().map(name).collect(),
                    apps: apps.apps,
                    unusable: apps.unusable,
                    truncated: apps.truncated,
                    problem,
                });
                dialog.ram = ram;
                dialog.steps = suggested(ram).min(dialog.max_steps());
                dialog.filter();
                return None;
            }
            Reply::Checked { app, running, ram } => {
                let dialog = self.dialog.as_mut()?;
                dialog.looking = false;
                if dialog.app().is_some_and(|a| a.id == app) {
                    dialog.running = running;
                    dialog.ram = ram;
                }
                return None;
            }
            Reply::Step(id, step) => (id, Ok(step)),
            Reply::Failed(id, error) => (id, Err(error)),
        };
        let shown = self.dialog.as_ref().and_then(|d| d.result) == Some(id);
        let opened = self.opened.iter_mut().find(|o| o.id == id)?;
        match step {
            Ok(step) => opened.step(step),
            Err(e) => {
                opened.state = State::Failed(e);
                opened.over = true;
            }
        }
        let quiet = matches!(opened.state, State::Checking(_) | State::Ended(None));
        (!shown && !quiet).then(|| opened.text())
    }
}

impl App {
    /// The button in the title row of every page.
    pub(super) fn open_button(&mut self, ui: &mut Ui, compact: bool) {
        let label = if compact {
            Text::new(icon::APP_WINDOW).size(look::TITLE)
        } else {
            Text::new(format!("{}  {TITLE}…", icon::APP_WINDOW))
        };
        if ui
            .button(label)
            .on_hover_text("Open an app that may use only a part of the RAM")
            .clicked()
        {
            self.open.open(ui.ctx());
        }
    }

    /// Handle news about opened apps and draw the dialog.
    pub(super) fn open_with_limit(&mut self, ctx: &egui::Context) {
        while let Ok(reply) = self.open.replies.try_recv() {
            if let Some((text, bad)) = self.open.receive(ctx, reply) {
                self.notify(text, bad);
            }
        }
        let shown = self.open.dialog.as_ref().and_then(|d| d.result);
        self.open.opened.retain(|o| !o.over || Some(o.id) == shown);
        let Some(mut dialog) = self.open.dialog.take() else {
            return;
        };
        let window = egui::Modal::new(egui::Id::new("open-with-limit")).frame(self.p.dialog());
        let modal = window.show(ctx, |ui| {
            let screen = ui.ctx().content_rect().size();
            ui.set_width(540f32.min(screen.x - 80.));
            ui.label(dialogs::title(TITLE));
            match dialog.result {
                Some(id) => self.open_result(ui, &mut dialog, id),
                None => self.open_choice(ui, &mut dialog, screen.y),
            }
        });
        if !modal.inner && !modal.should_close() {
            self.open.dialog = Some(dialog);
        }
    }

    /// What became of the app that was opened. Returns whether to close.
    fn open_result(&self, ui: &mut Ui, dialog: &mut Dialog, id: u64) -> bool {
        let p = self.p;
        if let Some(opened) = self.open.opened.iter().find(|o| o.id == id) {
            let (text, bad) = opened.text();
            let color = match opened.state {
                _ if bad => p.yellow,
                State::Placed(..) => p.green,
                _ => p.text,
            };
            ui.colored_label(color, text);
            let limited = !matches!(opened.state, State::Placed(_, Place::Outside { .. }));
            if limited && !opened.over {
                ui.colored_label(p.dim, "When you close NeroCore, the app stays open and keeps the limit, but NeroCore can no longer tell you if the app reaches it.");
            }
        }
        let mut close = false;
        ui.horizontal(|ui| {
            close = ui.button("Close").clicked();
            if ui.button("Open another app").clicked() {
                dialog.result = None;
                dialog.looked = None;
                dialog.focus = true;
            }
        });
        close
    }

    /// Returns whether to close.
    fn open_choice(&mut self, ui: &mut Ui, dialog: &mut Dialog, height: f32) -> bool {
        let p = self.p;
        let mut ready = false;
        let mut choosing = false;
        match &dialog.loaded {
            None => {
                ui.colored_label(p.dim, "Looking for installed apps…");
            }
            Some(Loaded {
                problem: Some(e), ..
            }) => {
                ui.colored_label(p.yellow, format!("NeroCore cannot limit apps here: {e}."));
            }
            Some(l) if l.apps.is_empty() => {
                ui.colored_label(p.yellow, "No installed apps were found.");
                unusable(ui, p, l);
            }
            Some(_) => {
                choosing = true;
                self.look(ui.ctx(), dialog);
                // The risk and the buttons stay visible in a small window.
                egui::ScrollArea::vertical()
                    .id_salt("open-body")
                    .max_height(height - 150.)
                    .min_scrolled_height(height - 150.)
                    .show(ui, |ui| {
                        list(ui, p, dialog, (height - 480.).clamp(82., 230.));
                        limit(ui, p, dialog);
                        // The list must not move under the mouse when the
                        // text changes.
                        ui.scope(|ui| {
                            ui.set_min_height(74.);
                            ready = selected(ui, p, dialog);
                        });
                    });
            }
        }
        if choosing {
            ui.label(RISK);
        }
        let full = self.open.opened.iter().filter(|o| !o.over).count() >= MAX_WATCHED;
        if full {
            ui.colored_label(p.yellow, format!("NeroCore already watches {MAX_WATCHED} apps with a limit. Close one of them first."));
        }
        let mut close = false;
        ui.horizontal(|ui| {
            let button = look::primary(p, "Open with this limit");
            if ui.add_enabled(ready && !full, button).clicked() {
                self.open_selected(ui.ctx(), dialog);
            }
            close = ui.button("Cancel").clicked();
        });
        close
    }

    /// Keep the figures and the warning about a running copy current.
    fn look(&self, ctx: &egui::Context, dialog: &mut Dialog) {
        let Some(app) = dialog.app() else { return };
        let due = dialog.looked.is_none_or(|t| t.elapsed() >= LOOK);
        if due && !dialog.looking {
            self.open.ask(ctx, Request::Check(app.clone()));
            dialog.looking = true;
            dialog.looked = Some(Instant::now());
        }
        ctx.request_repaint_after(LOOK);
    }

    fn open_selected(&mut self, ctx: &egui::Context, dialog: &mut Dialog) {
        let (Some(app), Some(i)) = (dialog.app().cloned(), dialog.selected) else {
            return;
        };
        let Ok(limits) = Limits::new(dialog.steps * STEP, None) else {
            return;
        };
        self.open.next += 1;
        let id = self.open.next;
        let names = dialog.loaded.as_ref().map(|l| &l.names);
        self.open.opened.push(Opened {
            id,
            name: names.map_or_else(|| app.name.clone(), |n| n[i].clone()),
            limits,
            state: State::Starting,
            over: false,
        });
        dialog.result = Some(id);
        self.open.ask(ctx, Request::Open { id, app, limits });
    }
}

fn unusable(ui: &mut Ui, p: Palette, loaded: &Loaded) {
    if loaded.unusable > 0 {
        ui.colored_label(
            p.dim,
            format!(
                "Left out because the file is damaged or the program is missing: {}",
                loaded.unusable
            ),
        );
    }
    if loaded.truncated {
        ui.colored_label(
            p.yellow,
            "There are too many app files. Some are missing here.",
        );
    }
}

/// The search field and the apps.
fn list(ui: &mut Ui, p: Palette, dialog: &mut Dialog, height: f32) {
    let id = egui::Id::new("open-search");
    // Take them before the search field moves its cursor.
    let typing = ui.memory(|m| m.has_focus(id));
    let pressed = |key| typing && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
    let (up, down) = (pressed(egui::Key::ArrowUp), pressed(egui::Key::ArrowDown));
    let hint = format!("{}  Search apps", icon::MAGNIFYING_GLASS);
    let search = ui.add(
        look::field(p, &mut dialog.search, &hint)
            .id(id)
            .desired_width(f32::INFINITY),
    );
    if std::mem::take(&mut dialog.focus) {
        search.request_focus();
    }
    if search.changed() {
        dialog.filter();
        let kept = dialog.selected.filter(|s| dialog.matches.contains(s));
        dialog.select(kept);
    }
    if up || down {
        dialog.step(down);
    }
    let row = look::TARGET;
    let mut area = egui::ScrollArea::vertical()
        .id_salt("open-apps")
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, false]);
    if std::mem::take(&mut dialog.reveal)
        && let Some(at) = dialog
            .matches
            .iter()
            .position(|i| Some(*i) == dialog.selected)
    {
        let top = at as f32 * row;
        area = area.vertical_scroll_offset((top - height / 2.).max(0.));
    }
    let Some(loaded) = &dialog.loaded else { return };
    let mut clicked = None;
    ui.scope(|ui| {
        // No gaps between the rows, where a click would do nothing.
        ui.spacing_mut().item_spacing.y = 0.;
        area.show_rows(ui, row, dialog.matches.len(), |ui, rows| {
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                for i in &dialog.matches[rows] {
                    let app = &loaded.apps[*i];
                    let usable = !app.terminal && app.command.is_ok();
                    let chosen = dialog.selected == Some(*i);
                    let color = match () {
                        () if chosen => p.on_accent,
                        () if usable => p.text,
                        () => p.dim,
                    };
                    let text = Text::new(&loaded.names[*i]).color(color);
                    let mut button = egui::Button::selectable(chosen, text)
                        .truncate()
                        .min_size(Vec2::new(0., row));
                    if chosen {
                        button = button.fill(p.accent);
                    }
                    if ui.add(button).on_hover_text(&app.id).clicked() {
                        clicked = Some(*i);
                    }
                }
            });
        });
    });
    if dialog.matches.is_empty() {
        ui.colored_label(p.dim, "No app matches the search.");
    }
    unusable(ui, p, loaded);
    if clicked.is_some() {
        dialog.select(clicked);
    }
}

/// The slider, above a bar that shows how much of the RAM is available.
fn limit(ui: &mut Ui, p: Palette, dialog: &mut Dialog) {
    ui.separator();
    let max = dialog.max_steps();
    ui.horizontal_wrapped(|ui| {
        ui.label("Memory limit");
        ui.label(
            Text::new(size(Some(dialog.steps * STEP)))
                .size(look::TITLE)
                .strong(),
        );
        ui.add_space(8.);
        ui.spacing_mut().item_spacing.x = 5.;
        ui.spacing_mut().button_padding.x = 9.;
        for gib in [1u64, 2, 4, 8, 16, 32] {
            let steps = (gib << 30) / STEP;
            if steps < max && ui.button(format!("{gib} GiB")).clicked() {
                dialog.steps = steps;
            }
        }
    });
    let width = ui.available_width();
    ui.spacing_mut().slider_width = width;
    let slider = egui::Slider::new(&mut dialog.steps, 1..=max).show_value(false);
    let rail = ui.add(slider).rect;
    let (bar, _) = ui.allocate_exact_size(Vec2::new(width, 6.), egui::Sense::hover());
    // The slider keeps room for its handle at both ends.
    let bar = bar.shrink2(Vec2::new(rail.height() / 2.5, 0.));
    if let (Some(available), Some(total)) = (dialog.ram.available, dialog.ram.total) {
        let share = (available as f32 / STEP as f32 - 1.) / (max - 1) as f32;
        let mut free = bar;
        free.set_width(bar.width() * share.clamp(0., 1.));
        ui.painter().rect_filled(bar, 3., p.border);
        ui.painter().rect_filled(free, 3., p.green);
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(p.green, "Available now");
            ui.label(size(Some(available)));
            ui.colored_label(p.dim, format!("of {} total", size(Some(total))));
        });
    } else {
        ui.colored_label(p.yellow, "The RAM of this computer could not be read.");
    }
}

/// Everything to know before opening. Returns whether the app can be opened.
fn selected(ui: &mut Ui, p: Palette, dialog: &Dialog) -> bool {
    let bytes = dialog.steps * STEP;
    let warn = |ui: &mut Ui, text: &str| {
        ui.colored_label(p.yellow, format!("{}  {text}", icon::WARNING));
    };

    if dialog.ram.available.is_some_and(|a| bytes > a) {
        warn(
            ui,
            "This limit is above the RAM that is available now. The computer can run out of memory before the app reaches it.",
        );
    }
    if bytes < SMALL {
        warn(ui, "Many apps need more than this to open.");
    }
    let (Some(app), Some(loaded)) = (dialog.app(), &dialog.loaded) else {
        ui.colored_label(p.dim, "Choose an app.");
        return false;
    };
    let name = &loaded.names[dialog.selected.unwrap_or_default()];
    let command = match &app.command {
        Ok(command) => command,
        Err(e) => {
            warn(ui, &format!("NeroCore cannot open {name}: {e}."));
            return false;
        }
    };
    if app.terminal {
        let limit = size_text(bytes).replace(" GiB", "G").replace(" MiB", "M");
        warn(
            ui,
            &format!(
                "{name} needs a terminal, which NeroCore cannot open. To limit it, run this in a terminal:"
            ),
        );
        ui.label(format!(
            "nerocore run --limit {limit} -- {}",
            typed(command)
        ));
        return false;
    }
    if dialog.running {
        warn(
            ui,
            &format!(
                "{name} seems to be running. It may open in the existing copy, where the limit does not apply. Close it first."
            ),
        );
    }
    if let Some(kind) = sandbox(command) {
        warn(
            ui,
            &format!(
                "{kind} normally moves its apps out of the limit. NeroCore checks this after the start and tells you."
            ),
        );
    } else {
        ui.colored_label(p.dim, "Some apps, such as Chrome, move out of the limit when they start. NeroCore checks this and tells you.");
    }
    true
}

#[cfg(test)]
#[path = "open_tests.rs"]
mod tests;
