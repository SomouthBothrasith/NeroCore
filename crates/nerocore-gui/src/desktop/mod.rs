mod automation;
mod client;
mod dashboard;
mod dialogs;
#[cfg(target_os = "linux")]
mod gpu;
mod history;
#[cfg(target_os = "linux")]
mod hotkey;
#[cfg(unix)]
mod instance;
#[cfg(windows)]
#[path = "instance_windows.rs"]
mod instance;
#[cfg(target_os = "linux")]
mod libraries;
mod memory;
#[cfg(target_os = "linux")]
mod open;
mod processes;
mod ram;
mod records;
mod seal;
mod settings;
mod tray;
mod unsaved;
mod update;
mod welcome;
use client::{Client, Job, Message};
use eframe::egui::{self, Color32 as Color, RichText as Text, Ui, Vec2};
use egui_phosphor::regular as icon;
use nerocore_engine::{
    breakdown::Kind,
    config::{Config, Theme},
    metrics::Metric,
    pressure::Level,
};
use nerocore_engine::{recovery::Decision, snapshot::ProcessIdentity};
use nerocore_ipc::{Event, HistoryPage, Operation, ProcessList, Record, Response, Status};
use nerocore_platform::storage::Paths;
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc, OnceLock,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn wall() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn val<T>(m: Metric<T>) -> Option<T> {
    match m {
        Metric::Value(x) => Some(x),
        _ => None,
    }
}
fn size(v: Option<u64>) -> String {
    match v {
        Some(n) if n >= 1 << 30 => format!("{:.2} GiB", n as f64 / 1073741824.),
        Some(n) => format!("{:.1} MiB", n as f64 / 1048576.),
        None => "—".into(),
    }
}
fn growth(v: Option<i64>) -> String {
    v.map_or_else(
        || "—".into(),
        |n| format!("{:+.2} MiB/s", n as f64 / 1048576.),
    )
}
fn rgb(n: u32) -> Color {
    Color::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)
}
#[derive(Clone, Copy)]
struct Palette {
    bg: Color,
    side: Color,
    card: Color,
    raised: Color,
    border: Color,
    text: Color,
    dim: Color,
    blue: Color,
    green: Color,
    yellow: Color,
    red: Color,
    /// The groups of RAM in the order of [`Kind`]. Every pair stays apart for
    /// people with red-green colour blindness, which a test checks.
    ram: [Color; 9],
}
impl Palette {
    fn new(light: bool) -> Self {
        let [
            bg,
            side,
            card,
            raised,
            border,
            text,
            dim,
            blue,
            green,
            yellow,
            red,
        ] = if light {
            [
                0xf2f5fa, 0xffffff, 0xffffff, 0xe6edfa, 0xd5dce8, 0x182133, 0x536177, 0x315dc4,
                0x08744c, 0x966000, 0xb92740,
            ]
        } else {
            [
                0x101114, 0x15171b, 0x1b1e24, 0x252b37, 0x30343d, 0xf1f3f5, 0xa5adba, 0x86a7ff,
                0x42d392, 0xf5bd4a, 0xff747e,
            ]
        }
        .map(rgb);
        let ram = if light {
            [
                0x315dc4, 0x58290a, 0x4e186c, 0x913f82, 0x7b8798, 0x6cba96, 0xc9d1de, 0x21763c,
                0xa09600,
            ]
        } else {
            [
                0x86a7ff, 0x9d5c36, 0x8754ab, 0xb76c84, 0x99a2b0, 0x78d2e4, 0x4a5160, 0x89da9b,
                0xe7bf4a,
            ]
        }
        .map(rgb);
        Self {
            bg,
            side,
            card,
            raised,
            border,
            text,
            dim,
            blue,
            green,
            yellow,
            red,
            ram,
        }
    }
    fn ram(self, kind: Kind) -> Color {
        self.ram[kind as usize]
    }
    fn pressure(self, l: Level) -> Color {
        match l {
            Level::Normal => self.green,
            Level::High | Level::Elevated => self.yellow,
            _ => self.red,
        }
    }
    fn card(self) -> egui::Frame {
        egui::Frame::new()
            .fill(self.card)
            .inner_margin(16)
            .corner_radius(10)
            .stroke((1., self.border))
    }
    fn paint(self, ctx: &egui::Context, light: bool) {
        let mut v = if light {
            egui::Visuals::light()
        } else {
            egui::Visuals::dark()
        };
        v.panel_fill = self.bg;
        v.window_fill = self.card;
        v.extreme_bg_color = self.bg;
        v.faint_bg_color = self.raised;
        v.widgets.inactive.bg_fill = self.raised;
        v.widgets.inactive.weak_bg_fill = self.raised;
        v.widgets.noninteractive.bg_stroke.color = self.border;
        v.override_text_color = Some(self.text);
        v.selection.bg_fill = self.blue.gamma_multiply(0.23);
        v.selection.stroke.color = self.blue;
        v.hyperlink_color = self.blue;
        ctx.set_visuals(v);
    }
}
const NAV: [(&str, &str); 5] = [
    (icon::SQUARES_FOUR, "Dashboard"),
    (icon::STACK, "Processes"),
    (icon::LIGHTNING, "Automation"),
    (icon::CLOCK_COUNTER_CLOCKWISE, "History"),
    (icon::GEAR_SIX, "Settings"),
];

const USAGE: &str =
    "Usage: nerocore-gui [--history | --minimized | --tray | --login | --run-recovery | --quit]

  (no option)     Open the dashboard
  --history       Open History in a new or existing dashboard
  --minimized     Open the dashboard minimized
  --tray          Run the lightweight desktop agent (tray icon and hotkey) without a window
  --login         Start monitoring and the desktop integrations configured for login
  --run-recovery  Ask the daemon to run the configured recovery policy now, then exit.
                  Bind this to a compositor shortcut where global hotkeys are unavailable.
  --quit          Close this user's dashboard and desktop agent. Monitoring continues.
  --version       Print the version";

pub fn main() -> ExitCode {
    // This program becomes the apps that it opens with a limit.
    #[cfg(target_os = "linux")]
    if let Some(code) = nerocore_platform::linux::limit::gate() {
        return code;
    }
    memory::tune();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let paths = match Paths::discover() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("nerocore-gui: {e}");
            return ExitCode::FAILURE;
        }
    };
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => open_dashboard(&paths, false, None),
        ["--history"] => open_dashboard(&paths, false, Some(3)),
        ["--minimized"] => open_dashboard(&paths, true, None),
        ["--tray"] => run_agent(&paths, false),
        ["--login"] => login(&paths),
        ["--run-recovery"] => run_recovery(&paths.runtime),
        ["--quit"] => quit_desktop(&paths.runtime),
        ["--help" | "-h"] => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        ["--version" | "-V"] => {
            println!("nerocore-gui {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Settings as the daemon reports them, or the local file when it is offline.
fn current_config(paths: &Paths) -> Config {
    match nerocore_ipc::local::query(
        &paths.runtime,
        nerocore_ipc::Request::Control(Box::new(Operation::Settings)),
    ) {
        Ok(Response::Settings(c)) => *c,
        _ => nerocore_platform::storage::load(&paths.config).unwrap_or_default(),
    }
}

fn wants_agent(c: &Config) -> bool {
    c.ui.tray || !c.ui.hotkey.is_empty()
}

/// Programs the dashboard starts get the user's graphics driver choice, not
/// the dashboard's own restriction.
trait ClearGpuChoice {
    fn env_clear_gpu_choice(&mut self) -> &mut Self;
}
impl ClearGpuChoice for std::process::Command {
    fn env_clear_gpu_choice(&mut self) -> &mut Self {
        #[cfg(target_os = "linux")]
        gpu::clean(self);
        self
    }
}

/// Start the desktop agent as a separate process unless it is already running.
fn ensure_agent(dir: &Path) {
    if instance::send(dir, instance::AGENT, "ping").is_ok() {
        return;
    }
    if let Ok(mut command) = nerocore_platform::background("nerocore-gui")
        && let Ok(mut child) = command
            .arg("--tray")
            .env_clear_gpu_choice()
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    {
        std::thread::spawn(move || child.wait());
    }
}

/// Linux keeps the original PID, including when started at login. The
/// dashboard and its graphics stack can then be completely unmapped.
#[cfg(target_os = "linux")]
fn run_agent(_: &Paths, open: bool) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let error = std::env::current_exe().map_or_else(
        |e| e,
        |exe| {
            std::process::Command::new(exe.with_file_name("nerocore-agent"))
                .arg(if open { "--open" } else { "--tray" })
                .env_clear_gpu_choice()
                .exec()
        },
    );
    eprintln!("nerocore-gui: could not start sibling nerocore-agent: {error}");
    ExitCode::FAILURE
}

#[cfg(not(target_os = "linux"))]
fn run_agent(paths: &Paths, open: bool) -> ExitCode {
    tray::run(paths, open)
}

const AGENT_USAGE: &str = "Usage: nerocore-agent [--tray | --open | --help | --version]\n\nShows the tray icon. 'nerocore-gui --tray' starts it. --open also opens the\ndashboard.";
pub fn agent() -> ExitCode {
    memory::tune();
    let mut args = std::env::args_os().skip(1);
    let open = match (args.next().as_deref(), args.next()) {
        (None, None) => false,
        (Some(a), None) if a == "--tray" => false,
        (Some(a), None) if a == "--open" => true,
        (Some(a), None) if a == "--help" || a == "-h" => {
            println!("{AGENT_USAGE}");
            return ExitCode::SUCCESS;
        }
        (Some(a), None) if a == "--version" || a == "-V" => {
            println!("nerocore-agent {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("{AGENT_USAGE}");
            return ExitCode::from(2);
        }
    };
    match Paths::discover() {
        Ok(paths) => tray::run(&paths, open),
        Err(e) => {
            eprintln!("nerocore-agent: {e}");
            ExitCode::FAILURE
        }
    }
}

fn login(paths: &Paths) -> ExitCode {
    if let Err(e) = client::start_daemon(&paths.runtime) {
        eprintln!("nerocore-gui: {e}");
    }
    // Wait briefly so the agent and dashboard see current settings.
    for _ in 0..20 {
        if matches!(
            nerocore_ipc::local::query(&paths.runtime, nerocore_ipc::Request::Status),
            Ok(Response::Status(_))
        ) {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let c = current_config(paths);
    if wants_agent(&c) {
        run_agent(paths, !c.ui.start_minimized)
    } else {
        open_dashboard(paths, c.ui.start_minimized, None)
    }
}

/// Ask each running desktop role to exit. The daemon is left running.
fn quit_desktop(dir: &Path) -> ExitCode {
    for role in [instance::DASHBOARD, instance::AGENT] {
        match instance::send(dir, role, "quit") {
            Ok(reply) if reply != "ok" => eprintln!("nerocore-gui: {role} replied {reply}"),
            _ => {}
        }
    }
    ExitCode::SUCCESS
}

fn run_recovery(dir: &Path) -> ExitCode {
    let op = nerocore_ipc::Request::Control(Box::new(Operation::Run));
    match nerocore_ipc::local::query(dir, op) {
        Ok(Response::Decisions(d)) => {
            for d in d {
                println!(
                    "PID {}: {}",
                    d.target.pid,
                    if d.dry_run {
                        format!("{} (dry run)", d.reason)
                    } else {
                        d.reason
                    }
                );
            }
            ExitCode::SUCCESS
        }
        Ok(Response::Error(e)) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
        Ok(_) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{}", refusal(&e));
            ExitCode::FAILURE
        }
    }
}

/// The IPC client reports daemon refusals as `Other` errors. Anything else
/// means the daemon could not be reached.
fn refusal(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::Other {
        e.to_string()
    } else {
        format!("Monitoring daemon unavailable: {e}")
    }
}

/// Frames drawn by this process. Reported by the `frames` command so idle
/// rendering can be measured from outside.
// Only the local dashboard diagnostic role reads this. Zero means offline.
static CONNECTED_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn open_dashboard(paths: &Paths, minimized: bool, page: Option<usize>) -> ExitCode {
    #[cfg(target_os = "linux")]
    gpu::restrict(|| current_config(paths).ui.gpu_drivers);
    let (tx, commands) = mpsc::sync_channel::<String>(8);
    let waker: Arc<OnceLock<egui::Context>> = Default::default();
    let wake = waker.clone();
    let held = instance::acquire(&paths.runtime, instance::DASHBOARD, move |cmd| {
        if cmd == "daemon-pid" {
            return CONNECTED_PID
                .load(std::sync::atomic::Ordering::Relaxed)
                .to_string();
        }
        if cmd == "frames" {
            return FRAMES
                .load(std::sync::atomic::Ordering::Relaxed)
                .to_string();
        }
        if cmd == "heap" || cmd == "trim" {
            if cmd == "trim" {
                memory::release();
            }
            let h = memory::heap();
            return format!("in_use={} free={} mapped={}", h.in_use, h.free, h.mapped);
        }
        if !matches!(
            cmd,
            "focus" | "quit" | "ping" | "page:0" | "page:1" | "page:2" | "page:3" | "page:4"
        ) {
            return "unknown".into();
        }
        if cmd != "ping" {
            let _ = tx.try_send(cmd.to_owned());
            if let Some(ctx) = wake.get() {
                ctx.request_repaint();
            }
        }
        "ok".into()
    });
    let held = match held {
        Ok(Some(held)) => held,
        Ok(None) => {
            // Already open: bring the existing window forward instead.
            let _ = instance::send(
                &paths.runtime,
                instance::DASHBOARD,
                &page.map_or("focus".into(), |n| format!("page:{n}")),
            );
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("nerocore-gui: {e}");
            return ExitCode::FAILURE;
        }
    };
    let config = current_config(paths);
    if wants_agent(&config) {
        ensure_agent(&paths.runtime);
    }
    #[cfg(target_os = "linux")]
    if let Some(e) = libraries::missing() {
        eprintln!("nerocore-gui: {e}");
        return ExitCode::FAILURE;
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("NeroCore")
            .with_app_id("org.nerocore.NeroCore")
            .with_icon(Arc::new(window_icon()))
            .with_inner_size([1120., 764.])
            .with_min_inner_size([640., 480.]),
        ..Default::default()
    };
    let runtime = paths.runtime.clone();
    let incidents = paths.incidents.clone();
    // Whoever asked for a page came for that page.
    let welcome = (page.is_none() && welcome::wanted(paths))
        .then(|| welcome::View::new(welcome::seen_file(paths)));
    let result = eframe::run_native(
        "NeroCore",
        options,
        Box::new(move |cc| {
            let _ = waker.set(cc.egui_ctx.clone());
            style(&cc.egui_ctx);
            let client = Client::new(cc.egui_ctx.clone(), runtime.clone(), incidents);
            let mut app = App::new(client, config, runtime);
            app.page = page.unwrap_or_default();
            app.commands = Some(commands);
            app.minimize_once = minimized;
            app.welcome = welcome;
            Ok(Box::new(app))
        }),
    );
    // The window, its GPU context and all page state are released here.
    drop(held);
    #[cfg(target_os = "linux")]
    if let Err(e) = &result {
        gpu::fall_back(e);
    }
    let after = current_config(paths);
    if !after.ui.close_to_tray {
        let _ = instance::send(&paths.runtime, instance::AGENT, "quit");
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nerocore-gui: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The window icon: the seal, small. Without one, eframe decodes and keeps
/// its own 512 by 512 icon, 1 MiB.
fn window_icon() -> egui::IconData {
    const SIDE: u32 = 64;
    egui::IconData {
        rgba: seal::app_icon(SIDE as i32)
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|[a, r, g, b]| [*r, *g, *b, *a])
            .collect(),
        width: SIDE,
        height: SIDE,
    }
}

/// Install the fonts. Doing it again empties the font atlas and the text
/// layout cache, which the next frames refill with the glyphs they draw.
fn fonts(ctx: &egui::Context, generation: u32) {
    // egui ignores identical definitions. Alternate the internal face name
    // so the next frame discards both the atlas and cached text layouts.
    let name = if generation.is_multiple_of(2) {
        "Ubuntu"
    } else {
        "Ubuntu-Light"
    };
    let mut fonts = egui::FontDefinitions::empty();
    let text = egui::FontData::from_static(epaint_default_fonts::UBUNTU_LIGHT);
    fonts.font_data.insert(name.into(), text.into());
    for family in fonts.families.values_mut() {
        family.push(name.into());
    }
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
}

fn style(ctx: &egui::Context) {
    fonts(ctx, 0);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(10., 9.);
        s.spacing.button_padding = Vec2::new(10., 6.);
        s.animation_time = 0.08;
    });
}

fn fresh(s: &Status, elapsed: Duration) -> bool {
    s.collection_error.is_none()
        && s.sample_age.is_some_and(|age| {
            age.saturating_add(elapsed) <= Duration::from_millis((s.interval_ms * 2).max(7000))
        })
}

const CONNECTING: &str = "Connecting to daemon…";

/// When the banner stops being true and goes away by itself. Without this it
/// stays until it is dismissed or replaced.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outdated {
    /// Monitoring was asked to start. Any answer ends this.
    Started,
    /// Monitoring does not run. The daemon with this PID was asked to stop and
    /// can answer a little longer.
    Running(Option<u32>),
}

struct App {
    client: Client,
    runtime: PathBuf,
    commands: Option<Receiver<String>>,
    minimize_once: bool,
    page: usize,
    p: Palette,
    light: bool,
    status: Option<Box<Status>>,
    received: Instant,
    history: HistoryPage,
    audit: HistoryPage,
    scan: Option<ProcessList>,
    generation: u64,
    live: VecDeque<(u64, f32)>,
    tracks: HashMap<ProcessIdentity, VecDeque<(u64, f32)>>,
    range: usize,
    saved: Config,
    draft: Config,
    draft_base: u64,
    banner: String,
    failed: bool,
    outdated: Option<Outdated>,
    offline: String,
    /// Set while the daemon that runs has another version.
    update: Option<update::Step>,
    dialog: Option<dialogs::Dialog>,
    /// The user chose to close the window without saving.
    leaving: bool,
    decisions: Vec<Decision>,
    budget: Option<(ProcessIdentity, nerocore_engine::budget::Report)>,
    procs: processes::View,
    hist: history::View,
    prefs: settings::View,
    ram: ram::View,
    records: records::View,
    #[cfg(target_os = "linux")]
    open: open::View,
    /// Only for a new user.
    welcome: Option<welcome::View>,
    release: memory::Release,
}
impl App {
    fn new(client: Client, c: Config, runtime: PathBuf) -> Self {
        let light = c.ui.theme == Theme::Light;
        Self {
            client,
            runtime,
            commands: None,
            minimize_once: false,
            page: 0,
            p: Palette::new(light),
            light,
            status: None,
            received: Instant::now(),
            history: Default::default(),
            audit: Default::default(),
            scan: None,
            generation: 0,
            live: Default::default(),
            tracks: Default::default(),
            range: 1,
            saved: c.clone(),
            draft_base: c.fingerprint(),
            draft: c,
            banner: String::new(),
            failed: false,
            outdated: None,
            offline: CONNECTING.into(),
            update: None,
            dialog: None,
            leaving: false,
            decisions: Vec::new(),
            budget: None,
            procs: processes::View::new(),
            hist: history::View::new(),
            prefs: settings::View::new(),
            ram: Default::default(),
            records: Default::default(),
            #[cfg(target_os = "linux")]
            open: Default::default(),
            welcome: None,
            release: memory::Release::new(Instant::now()),
        }
    }
    fn online(&self) -> bool {
        self.offline.is_empty()
            && self
                .status
                .as_ref()
                .is_some_and(|s| fresh(s, self.received.elapsed()))
    }
    fn notify(&mut self, text: impl Into<String>, failed: bool) {
        self.banner = text.into();
        self.failed = failed;
        self.outdated = None;
    }
    /// Start or restart monitoring. The banner goes away by itself when the
    /// daemon answers, and an error replaces it.
    fn begin(&mut self, job: Job) {
        let text = match job {
            Job::Restart => "Restarting monitoring…",
            _ => "Starting monitoring…",
        };
        self.notify(text, false);
        self.outdated = Some(Outdated::Started);
        self.act(job);
    }
    /// Whether monitoring was asked to start and did not answer yet.
    fn starting(&self) -> bool {
        self.outdated == Some(Outdated::Started)
    }
    fn act(&mut self, job: Job) {
        if self.client.jobs.try_send(job).is_err() {
            self.notify(
                "Still busy with a previous request. Try again shortly.",
                true,
            );
        }
    }
    fn refresh(&mut self) {
        self.ram.refresh();
        let _ = self.client.records.try_send(records::Ask::Read);
        self.act(Job::Refresh);
    }
    fn operate(&mut self, op: Operation) {
        self.act(Job::Action(op));
    }
    /// Validate locally, then let the daemon validate and persist. Changes that
    /// make recovery more likely or disruptive are confirmed first.
    fn submit(&mut self, config: Config) {
        if self.draft_base != self.saved.fingerprint() {
            return self.notify(
                "Settings changed elsewhere. Discard the old draft before saving.",
                true,
            );
        }
        if let Err(e) = config.validate() {
            return self.notify(format!("Not saved: {e}"), true);
        }
        let changes = config.loosened(&self.saved);
        if changes.is_empty() {
            self.save(config, self.draft_base, false);
        } else {
            self.dialog = Some(dialogs::Dialog::Save {
                config,
                changes,
                base: self.draft_base,
            });
        }
    }
    fn save(&mut self, config: Config, base: u64, confirmed: bool) {
        if base != self.saved.fingerprint() {
            return self.notify(
                "Settings changed during confirmation. Review the current settings.",
                true,
            );
        }
        self.operate(Operation::Update {
            config: Box::new(config),
            base,
            confirmed,
        });
    }
    /// Take new settings from the daemon without discarding unsaved edits.
    fn adopt(&mut self, c: Config) {
        if self.saved != c {
            self.budget = None;
        }
        if self.draft == self.saved || self.draft == c {
            self.draft = c.clone();
            self.draft_base = c.fingerprint();
        } else if self.saved != c {
            self.notify(
                "Settings changed elsewhere. Discard the old draft to load the current settings.",
                true,
            );
        }
        self.light = c.ui.theme == Theme::Light;
        self.saved = c;
    }
    fn track(&mut self, list: &ProcessList) {
        let at = wall().saturating_sub(list.age.unwrap_or_default().as_secs());
        let mut rows: Vec<_> = list
            .rows
            .iter()
            .filter_map(|r| Some((r.data.identity().ok()?, val(r.data.resident_bytes)?)))
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.1));
        let keep: HashMap<_, _> = rows
            .iter()
            .take(processes::TRACKED)
            .chain(rows.iter().filter(|r| Some(r.0) == self.procs.selected))
            .copied()
            .collect();
        self.tracks.retain(|id, _| keep.contains_key(id));
        for (id, bytes) in keep {
            let t = self.tracks.entry(id).or_default();
            if t.back().is_none_or(|p| p.0 < at) {
                t.push_back((at, bytes as f32 / 1048576.));
            }
            if t.len() > processes::POINTS {
                t.pop_front();
            }
        }
    }
    fn receive(&mut self, msg: Message) {
        match msg {
            Message::Sample(s) => {
                if self
                    .status
                    .as_ref()
                    .is_some_and(|old| old.pid != s.pid || old.sequence > s.sequence)
                {
                    self.live.clear();
                    self.tracks.clear();
                    self.scan = None;
                    self.budget = None;
                    self.decisions.clear();
                    self.ram.restarted();
                }
                if let Some(outdated) = self.outdated
                    && outdated != Outdated::Running(Some(s.pid))
                {
                    self.outdated = None;
                    self.banner.clear();
                }
                self.received = Instant::now();
                self.offline.clear();
                self.update = None;
                if let Some(value) = s.latest.and_then(|x| val(x.data.utilization_bps))
                    && s.collection_error.is_none()
                {
                    let t = wall().saturating_sub(s.sample_age.unwrap_or_default().as_secs());
                    if self.live.back().is_some_and(|p| p.0 == t) {
                        self.live.pop_back();
                    }
                    self.live.push_back((t, value as f32 / 100.));
                    if self.live.len() > 3601 {
                        self.live.pop_front();
                    }
                }
                self.status = Some(s)
            }
            Message::Config(c) => self.adopt(*c),
            Message::History(h) => self.history = h,
            Message::Audit(a) => self.audit = a,
            Message::Scan(p) => {
                self.track(&p);
                self.generation += 1;
                self.scan = Some(p);
            }
            Message::Records(r) => {
                self.records.receive(r);
                self.release.after_work(Instant::now());
            }
            Message::Memory(at, answer) => self.ram.receive(at, answer),
            Message::Offline(s) => {
                self.offline = s;
                self.update = None;
            }
            Message::OtherVersion(s) => {
                self.offline = s;
                self.update.get_or_insert(update::Step::Offer);
            }
            Message::Budget(target, report) => {
                if self.procs.selected == Some(target.identity)
                    && self.scan.as_ref().is_some_and(|s| {
                        s.rows
                            .iter()
                            .any(|r| processes::target(&r.data).as_ref() == Some(&target))
                    })
                {
                    self.budget = Some((target.identity, report));
                }
            }
            Message::Notice(s) => self.notify(s, false),
            Message::Result(r) => match r {
                Ok(Response::Settings(c)) => {
                    let old = std::mem::replace(&mut self.saved, (*c).clone());
                    if self.draft == old || self.draft == *c {
                        self.draft = *c;
                    }
                    self.draft_base = self.saved.fingerprint();
                    self.budget = None;
                    self.light = self.saved.ui.theme == Theme::Light;
                    let note = settings::apply_desktop(&old, &self.saved, &self.runtime);
                    self.notify(
                        match note {
                            Some(n) => format!("Saved. {n}"),
                            None => "Saved".into(),
                        },
                        false,
                    );
                }
                Ok(Response::Rules { policy, automation }) => {
                    let mut c = self.saved.clone();
                    c.policy = policy;
                    c.automation = automation;
                    let edited = self.draft != self.saved;
                    self.adopt(c);
                    if !edited {
                        self.notify("Saved", false);
                    }
                }
                Ok(Response::Decisions(d)) => {
                    let summary = match d.as_slice() {
                        [] => "No running application matches a rule with actions.".into(),
                        [one] => format!(
                            "PID {}: {}{}",
                            one.target.pid,
                            one.reason,
                            if one.dry_run && one.eligible {
                                " (dry run, nothing was executed)"
                            } else {
                                ""
                            }
                        ),
                        many => format!(
                            "Daemon evaluated {} processes. See the preview.",
                            many.len()
                        ),
                    };
                    self.notify(summary, false);
                    self.decisions = d;
                }
                Ok(Response::Stopping) => {
                    self.notify("Monitoring stopped.", false);
                    let pid = self.status.as_ref().map(|s| s.pid);
                    self.outdated = Some(Outdated::Running(pid));
                }
                Ok(Response::Error(e)) => self.notify(e, true),
                Ok(_) => {}
                Err(e) => {
                    let starting = self.starting();
                    self.notify(e, true);
                    if starting {
                        self.outdated = Some(Outdated::Running(None));
                    }
                }
            },
        }
    }
    fn draw(&mut self, ctx: &egui::Context) {
        FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        while let Ok(m) = self.client.replies.try_recv() {
            self.receive(m);
        }
        while let Some(cmd) = self.commands.as_ref().and_then(|c| c.try_recv().ok()) {
            match cmd.as_str() {
                "focus" => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                "quit" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                other => {
                    // `page:N` shows a page, for example from the tray's status menu.
                    if let Some(n) = other.strip_prefix("page:").and_then(|n| n.parse().ok())
                        && n < NAV.len()
                    {
                        self.page = n;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                }
            }
        }
        if std::mem::take(&mut self.minimize_once) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        let p = Palette::new(self.light);
        self.p = p;
        p.paint(ctx, self.light);
        let compact = ctx.content_rect().width() < 880.;
        let typing = ctx.memory(|m| m.focused().is_some()) && ctx.wants_keyboard_input();
        for (i, k) in [
            egui::Key::Num1,
            egui::Key::Num2,
            egui::Key::Num3,
            egui::Key::Num4,
            egui::Key::Num5,
        ]
        .iter()
        .enumerate()
        {
            if ctx.input_mut(|x| x.consume_key(egui::Modifiers::CTRL, *k)) {
                self.page = i;
            }
        }
        if ctx.input_mut(|x| x.consume_key(egui::Modifiers::NONE, egui::Key::F5)) {
            self.refresh();
        }
        let online = self.online();
        CONNECTED_PID.store(
            self.status.as_ref().filter(|_| online).map_or(0, |s| s.pid),
            std::sync::atomic::Ordering::Relaxed,
        );
        self.show_report();
        self.ask_before_closing(ctx);
        if self.welcome.is_some() {
            self.welcome_screen(ctx);
            return self.dialogs(ctx);
        }
        egui::SidePanel::left("nav")
            .exact_width(if compact { 67. } else { 194. })
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(p.side)
                    .inner_margin(10)
                    .stroke((1., p.border)),
            )
            .show(ctx, |ui| {
                ui.add_space(10.);
                ui.horizontal(|ui| {
                    ui.add_space(4.);
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.), egui::Sense::hover());
                    seal::paint(ui.painter(), rect.center(), 15., ui.visuals().dark_mode);
                    if !compact {
                        ui.label(Text::new("NeroCore").strong().size(20.));
                    }
                });
                ui.add_space(25.);
                for (i, (ic, name)) in NAV.iter().enumerate() {
                    let selected = self.page == i;
                    let text = if compact {
                        ic.to_string()
                    } else {
                        format!("{ic}   {name}")
                    };
                    let btn = egui::Button::new(
                        Text::new(text)
                            .size(if compact { 21. } else { 16. })
                            .color(if selected { p.blue } else { p.dim }),
                    )
                    .fill(if selected {
                        p.raised
                    } else {
                        Color::TRANSPARENT
                    })
                    .corner_radius(7.);
                    if ui
                        .add_sized([ui.available_width(), 41.], btn)
                        .on_hover_text(format!("{name}   Ctrl+{}", i + 1))
                        .clicked()
                    {
                        self.page = i;
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    ui.add_space(8.);
                    let label = if online { "Connected" } else { "Offline" };
                    ui.colored_label(
                        if online { p.green } else { p.yellow },
                        if compact {
                            icon::CIRCLE.into()
                        } else {
                            format!("{}  {label}", icon::CIRCLE)
                        },
                    );
                    if !compact {
                        ui.colored_label(p.dim, "Monitoring daemon");
                    }
                    ui.separator();
                    if ui
                        .button(if self.light { icon::MOON } else { icon::SUN })
                        .on_hover_text("Switch theme")
                        .clicked()
                    {
                        let mut c = self.saved.clone();
                        c.ui.theme = if self.light {
                            Theme::Dark
                        } else {
                            Theme::Light
                        };
                        self.light = !self.light;
                        if self.draft != self.saved {
                            self.draft.ui.theme = c.ui.theme;
                            self.notify("Save your changes to keep the new theme.", false);
                        } else if online {
                            self.save(c, self.saved.fingerprint(), false);
                        }
                    }
                });
            });
        self.unsaved_bar(ctx);
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.bg)
                    .inner_margin(if compact { 14 } else { 24 }),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(Text::new(NAV[self.page].1).size(25.).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(Text::new(icon::ARROW_CLOCKWISE).size(17.))
                            .on_hover_text("Refresh   F5")
                            .clicked()
                        {
                            self.refresh();
                        }
                        #[cfg(target_os = "linux")]
                        self.open_button(ui, compact);
                        ui.colored_label(
                            p.dim,
                            format!("{}  {}", icon::SHIELD, self.protection(online)),
                        );
                    });
                });
                ui.add_space(7.);
                if !online {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(
                            p.yellow,
                            if self.offline.is_empty() {
                                "Samples stale or unavailable. Showing last observations."
                            } else {
                                &self.offline
                            },
                        );
                        if let Some(step) = self.update {
                            self.offer_restart(ui, step);
                        } else if !self.offline.is_empty()
                            && ui
                                .add_enabled(
                                    !self.starting(),
                                    egui::Button::new("Start monitoring"),
                                )
                                .clicked()
                        {
                            self.begin(Job::Start);
                        }
                    });
                }
                if self.status.as_ref().is_some_and(|s| s.config_fallback) {
                    ui.colored_label(
                        p.red,
                        "Invalid configuration. Daemon is using safe defaults.",
                    );
                }
                if !self.banner.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Dismiss").clicked() {
                            self.banner.clear();
                            self.outdated = None;
                        }
                        ui.colored_label(if self.failed { p.red } else { p.green }, &self.banner);
                    });
                }
                if self.page == 1 {
                    self.processes(ui, typing);
                } else {
                    // The scan owns the data. Only keep its sorted index while visible.
                    self.procs.forget();
                    egui::ScrollArea::vertical()
                        .id_salt(self.page)
                        .auto_shrink([false, false])
                        .show(ui, |ui| match self.page {
                            0 => self.dashboard(ui),
                            2 => self.automation(ui),
                            3 => self.history_page(ui),
                            _ => self.settings(ui),
                        });
                }
            });
        self.dialogs(ctx);
        #[cfg(target_os = "linux")]
        self.open_with_limit(ctx);
    }
    fn protection(&self, online: bool) -> &'static str {
        let (a, g) = (&self.saved.automation, &self.saved.guard);
        if !online {
            "Status unknown"
        } else if a.paused {
            "Automation paused"
        } else if a.enabled && !a.dry_run {
            "Automation active"
        } else if g.enabled && !g.dry_run {
            "Freeze guard active"
        } else if a.enabled || g.enabled {
            "Dry run"
        } else {
            "Monitor only"
        }
    }
}
/// The widest font atlas. egui makes the atlas as wide as the GPU allows,
/// 16,384 pixels on many, and allocates whole rows of it. A narrower atlas
/// grows in height only as glyphs need it.
const ATLAS_SIDE: usize = 1024;

impl App {
    /// Return memory after large transient work, and drop rebuildable
    /// caches once per episode of High pressure while in the background.
    /// Nothing here waits for the daemon, and it never asks for an extra
    /// frame: status updates already redraw about once a second.
    fn release_memory(&mut self, ctx: &egui::Context) {
        let background = ctx.input(|i| {
            let v = i.viewport();
            v.minimized == Some(true) || v.focused == Some(false)
        });
        let pressure = self
            .status
            .as_ref()
            .and_then(|s| s.pressure.as_ref())
            .map(|p| p.level);
        let step = self
            .release
            .tick(Instant::now(), self.page, pressure, background);
        if step.drop {
            self.procs.forget();
            fonts(ctx, self.release.drops);
        }
        if step.trim {
            memory::release();
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.draw(ctx);
        self.release_memory(ctx);
    }
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.close_welcome();
    }
    fn raw_input_hook(&mut self, _: &egui::Context, input: &mut egui::RawInput) {
        input.max_texture_side = Some(
            input
                .max_texture_side
                .map_or(ATLAS_SIDE, |s| s.min(ATLAS_SIDE)),
        );
    }
}

#[cfg(test)]
mod tests;
