//! Preferences live in the daemon's configuration so every client agrees.
//! Desktop side effects (login entry, agent) follow a successful save.
use super::*;
use dialogs::Dialog;
use look::{explained, number, section};

pub struct View {
    /// Which of [`TABS`] is open.
    pub tab: usize,
    pub protect: String,
    pub import: String,
    pub export: String,
    agent: Option<(Instant, String)>,
    /// Makes the diagnostics text. Tests replace it, because it reads the
    /// settings file and asks the daemon of this user.
    pub collect: fn(&Path) -> String,
    report: Option<Receiver<String>>,
}
impl View {
    pub fn new() -> Self {
        let home = directories::BaseDirs::new()
            .map(|d| d.home_dir().to_owned())
            .unwrap_or_default();
        Self {
            tab: 0,
            protect: String::new(),
            import: String::new(),
            export: home.join("nerocore-config.toml").display().to_string(),
            agent: None,
            collect: diagnostics,
            report: None,
        }
    }
}

/// The same text as `nerocore doctor --report`.
fn diagnostics(runtime: &Path) -> String {
    use nerocore_ipc::{Request, local::query};
    let paths = match Paths::discover() {
        Ok(paths) => paths,
        Err(e) => return format!("The diagnostics could not be read: {:?}", e.kind()),
    };
    let answer = query(runtime, Request::Status).and_then(|r| match r {
        Response::Status(s) => Ok(s),
        _ => Err(std::io::Error::other("invalid status response")),
    });
    let pid = answer.as_ref().ok().map(|s| s.pid);
    nerocore_engine::diagnostics::report(
        &nerocore_platform::diagnostics::local(&paths, pid),
        &nerocore_ipc::diagnostics(&answer),
    )
}

/// The settings by what people look for.
pub const TABS: [&str; 6] = [
    "General",
    "Warnings",
    "History and records",
    "Performance",
    "Backup and reset",
    "Help and about",
];

const ISSUES: &str = "github.com/SomouthBothrasith/NeroCore/issues";

#[cfg(target_os = "linux")]
const ENTRY: &str = "org.nerocore.NeroCore.desktop";

#[cfg(target_os = "linux")]
fn autostart_path() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.config_dir().join("autostart").join(ENTRY))
}

/// Quote an executable path for a desktop entry's Exec key.
#[cfg(target_os = "linux")]
fn exec_quote(path: &Path) -> String {
    let mut s = String::from("\"");
    for c in path.to_string_lossy().chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('"');
    s.replace('%', "%%")
}

#[cfg(target_os = "linux")]
pub fn autostart_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=NeroCore\nComment=Memory pressure monitor\nExec={} --login\nIcon=org.nerocore.NeroCore\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        exec_quote(exe)
    )
}

#[cfg(target_os = "macos")]
fn autostart_path() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| {
        d.home_dir()
            .join("Library/LaunchAgents/org.nerocore.NeroCore.plist")
    })
}
#[cfg(target_os = "macos")]
fn autostart_entry(exe: &Path) -> String {
    let path = exe
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>org.nerocore.NeroCore</string>
<key>ProgramArguments</key><array><string>{path}</string><string>--login</string></array>
<key>RunAtLoad</key><true/>
</dict></plist>
"#
    )
}
#[cfg(unix)]
pub fn sync_autostart(path: &Path, enabled: bool, exe: &Path) -> std::io::Result<()> {
    if !enabled {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let text = autostart_entry(exe);
    if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(());
    }
    use std::io::Write;
    nerocore_platform::storage::atomic_write(path, |file| file.write_all(text.as_bytes()))
}

#[cfg(unix)]
fn update_login(enabled: bool) -> std::io::Result<()> {
    let path =
        autostart_path().ok_or_else(|| std::io::Error::other("No user startup directory"))?;
    sync_autostart(&path, enabled, &std::env::current_exe()?)
}
#[cfg(windows)]
fn update_login(enabled: bool) -> std::io::Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
    if enabled {
        let mut value = std::ffi::OsString::from("\"");
        value.push(std::env::current_exe()?);
        value.push("\" --login");
        key.set_value("NeroCore", &value)
    } else {
        match key.delete_value("NeroCore") {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

/// Apply desktop-side effects of saved settings. Returns a note for the user.
pub fn apply_desktop(old: &Config, new: &Config, runtime: &Path) -> Option<String> {
    let mut notes = Vec::new();
    if old.ui.launch_at_login != new.ui.launch_at_login
        && let Err(e) = update_login(new.ui.launch_at_login)
    {
        notes.push(format!("Login entry not updated: {e}."));
    }
    if (old.ui.tray, &old.ui.hotkey, old.ui.low_resource)
        != (new.ui.tray, &new.ui.hotkey, new.ui.low_resource)
    {
        if wants_agent(new) {
            match instance::send(runtime, instance::AGENT, "reload") {
                Ok(reply) if reply == "ok" => {}
                // The agent's bounded command queue was full.
                Ok(_) => notes.push("The tray was busy. Restart it to apply tray changes.".into()),
                Err(_) => ensure_agent(runtime),
            }
        } else {
            let _ = instance::send(runtime, instance::AGENT, "quit");
        }
    }
    if old.monitor != new.monitor
        || old.pressure != new.pressure
        || old.history != new.history
        || old.notifications != new.notifications
        || old.growth != new.growth
    {
        notes.push(
            "Changes to measuring, warnings and history apply after monitoring restarts. The button is in Settings."
                .into(),
        );
    }
    (!notes.is_empty()).then(|| notes.join(" "))
}

fn grid(ui: &mut Ui, id: &str, rows: impl FnOnce(&mut Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([24., 4.])
        .show(ui, rows);
}

impl App {
    fn agent_status(&mut self) -> String {
        let fresh = self
            .prefs
            .agent
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(5));
        if !fresh {
            let s = instance::send(&self.runtime, instance::AGENT, "status")
                .unwrap_or_else(|_| "not running".into());
            self.prefs.agent = Some((Instant::now(), s));
        }
        self.prefs
            .agent
            .as_ref()
            .map(|a| a.1.clone())
            .unwrap_or_default()
    }

    /// The groups of settings beside the open one.
    pub(super) fn settings_panel(&mut self, ctx: &egui::Context) {
        look::panel(ctx, self.p, true, "settings", 270., |ui| {
            ui.label(Text::new("Settings").size(look::ANSWER));
            ui.add_space(18.);
            if let Some(tab) = look::list(ui, self.p, &TABS, self.prefs.tab) {
                self.prefs.tab = tab;
            }
        });
    }

    pub(super) fn settings(&mut self, ui: &mut Ui) {
        if look::compact(ui.ctx()) {
            if let Some(tab) = look::tabs(ui, self.p, &TABS, self.prefs.tab) {
                self.prefs.tab = tab;
            }
            ui.add_space(8.);
        }
        match self.prefs.tab {
            0 => self.general(ui),
            1 => self.warnings(ui),
            2 => self.storage(ui),
            3 => self.performance(ui),
            4 => self.transfer(ui),
            _ => {
                self.help(ui);
                self.about(ui);
            }
        }
    }

    fn general(&mut self, ui: &mut Ui) {
        let p = self.p;
        let agent = self.agent_status();
        let u = &mut self.draft.ui;
        section(ui, p, "Look", "", |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut u.theme, Theme::Dark, "Dark");
                ui.radio_value(&mut u.theme, Theme::Light, "Light");
            });
        });
        section(ui, p, "Start and tray", "", |ui| {
            explained(
                ui,
                p,
                &mut u.launch_at_login,
                "Launch at login",
                "Monitoring, the tray icon and the hotkey start by themselves when you log in.",
            );
            explained(
                ui,
                p,
                &mut u.start_minimized,
                "Start minimized",
                "At login, only the tray icon appears. Without a tray icon, the window opens minimized.",
            );
            explained(
                ui,
                p,
                &mut u.tray,
                "System tray icon",
                "A small icon in your panel shows how full the memory is and has a menu. It needs far less memory than this window.",
            );
            explained(
                ui,
                p,
                &mut u.close_to_tray,
                "Keep the tray running when this window closes",
                "Closing the window always frees its memory. Monitoring goes on either way.",
            );
            ui.label(
                Text::new(format!("Desktop agent: {agent}"))
                    .small()
                    .color(p.dim),
            );
        });
        section(
            ui,
            p,
            "Emergency hotkey",
            "Off while the field is empty. These keys run your automatic recovery once, right now, with every automatic check. They never go around dry run, pause, protection or the pressure that a step needs.",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        look::field(p, &mut u.hotkey, "for example Ctrl+Alt+M").desired_width(230.),
                    );
                    if !u.hotkey.is_empty()
                        && let Err(e) = nerocore_engine::config::hotkey(&u.hotkey)
                    {
                        ui.colored_label(p.red, e);
                    }
                });
                #[cfg(target_os = "linux")]
                if let Err(why) = hotkey::available() {
                    ui.colored_label(p.yellow, why);
                }
            },
        );
    }

    /// When NeroCore warns, and what it calls a shortage.
    fn warnings(&mut self, ui: &mut Ui) {
        let p = self.p;
        self.restart_hint(ui, "warnings and levels");
        let (n, g) = (&mut self.draft.notifications, &mut self.draft.growth);
        section(ui, p, "Desktop warnings", "", |ui| {
            explained(
                ui,
                p,
                &mut n.enabled,
                "Show desktop warnings",
                "A message on your desktop when memory runs low or an app reaches its budget, also while this window is closed.",
            );
            grid(ui, "warn", |ui| {
                number(
                    ui,
                    "Time between two warnings",
                    &mut n.cooldown_seconds,
                    10..=86400,
                    " s",
                    "The least time before the next warning",
                );
                number(
                    ui,
                    "Smallest suspicious growth",
                    &mut g.minimum_growth_mib,
                    1..=1048576,
                    " MiB",
                    "An app that grows steadily by less than this is not reported",
                );
            });
            ui.label("Look for growing apps over the last");
            ui.horizontal_wrapped(|ui| {
                for m in [1u64, 5, 15, 30, 60] {
                    let mut on = g.windows_minutes.contains(&m);
                    if ui.checkbox(&mut on, format!("{m} min")).changed() {
                        if on {
                            g.windows_minutes.push(m);
                            g.windows_minutes.sort_unstable();
                        } else {
                            g.windows_minutes.retain(|x| *x != m);
                        }
                    }
                }
            });
        });
        let pr = &mut self.draft.pressure;
        section(
            ui,
            p,
            "When is memory short?",
            "How much of the RAM is in use before NeroCore looks closer. This alone never triggers recovery: the daemon also needs a confident shortage below the critical reserve. The normal values suit most computers.",
            |ui| {
                grid(ui, "pressure", |ui| {
                    number(
                        ui,
                        "Elevated",
                        &mut pr.elevated_percent,
                        1..=100,
                        " %",
                        "Busy, but there is still room",
                    );
                    number(
                        ui,
                        "High",
                        &mut pr.high_percent,
                        1..=100,
                        " %",
                        "Warnings begin. Recovery can begin at High only for approved cooperative steps",
                    );
                    number(
                        ui,
                        "Critical",
                        &mut pr.critical_percent,
                        1..=100,
                        " %",
                        "Almost full. Graceful close requires Critical pressure",
                    );
                    number(
                        ui,
                        "Emergency",
                        &mut pr.emergency_percent,
                        1..=100,
                        " %",
                        "Nearly nothing left. Termination requires Emergency pressure",
                    );
                });
                look::tuning(ui, p, "tuning", "How fast a level changes", |ui| {
                    number(
                        ui,
                        "Hysteresis",
                        &mut pr.hysteresis_percent,
                        1..=99,
                        " %",
                        "How far utilization must fall before the level drops",
                    );
                    number(
                        ui,
                        "Sustain",
                        &mut pr.sustain_ms,
                        100..=60000,
                        " ms",
                        "How long a level must persist before it is reported",
                    );
                    number(
                        ui,
                        "Recovery confirmation",
                        &mut pr.recovery_seconds,
                        1..=300,
                        " s",
                        "How long memory must be better before the level drops",
                    );
                });
            },
        );
    }

    /// What is kept on this computer.
    fn storage(&mut self, ui: &mut Ui) {
        let p = self.p;
        section(ui, p, "Incident records", "", |ui| {
            explained(
                ui,
                p,
                &mut self.draft.incidents.enabled,
                "Record what happens during memory shortages",
                "Stores the names of your largest and fastest growing apps on this computer, so that a freeze can be explained after a restart. Nothing is sent anywhere. NeroCore keeps at most 20 records for 30 days. Turning this off stops recording at once and keeps existing records until they expire. To delete them, run: nerocore incidents delete",
            );
        });
        let h = &mut self.draft.history;
        section(ui, p, "History", "", |ui| {
            explained(
                ui,
                p,
                &mut h.enabled,
                "Keep persistent history",
                "The charts then go back further than the start of monitoring. Stored on this computer with times, levels and process IDs only, never with names.",
            );
            grid(ui, "history", |ui| {
                number(
                    ui,
                    "Keep for",
                    &mut h.retention_days,
                    1..=3650,
                    " days",
                    "Older entries are deleted",
                );
                number(
                    ui,
                    "Storage limit",
                    &mut h.max_storage_mb,
                    1..=10240,
                    " MB",
                    "The most space on the disk",
                );
            });
        });
        self.restart_hint(ui, "the history");
    }

    /// How much NeroCore itself needs.
    fn performance(&mut self, ui: &mut Ui) {
        let p = self.p;
        let u = &mut self.draft.ui;
        section(ui, p, "This window and the tray", "", |ui| {
            explained(
                ui,
                p,
                &mut u.low_resource,
                "Low-resource mode",
                "Looks for new figures every 5 seconds instead of 2 while the window or tray is open.",
            );
            #[cfg(target_os = "linux")]
            {
                let mut display = u.gpu_drivers == nerocore_engine::config::GpuDrivers::Display;
                explained(
                    ui,
                    p,
                    &mut display,
                    "Load only the display GPU's driver",
                    "On computers with an Intel or AMD GPU and an NVIDIA GPU, this window loads only Mesa's graphics driver when Mesa drives every display. This saves about 40 MiB. Applies the next time the window opens.",
                );
                u.gpu_drivers = if display {
                    nerocore_engine::config::GpuDrivers::Display
                } else {
                    nerocore_engine::config::GpuDrivers::All
                };
            }
        });
        self.restart_hint(ui, "these times");
        let m = &mut self.draft.monitor;
        section(
            ui,
            p,
            "How often to measure",
            "More often when memory gets short. A higher level must not measure less often than a lower one.",
            |ui| {
                grid(ui, "intervals", |ui| {
                    let every = |ui: &mut Ui, name: &str, value: &mut u64| {
                        number(ui, name, value, 100..=60000, " ms", "");
                    };
                    every(ui, "Normal", &mut m.normal_interval_ms);
                    every(ui, "Elevated", &mut m.elevated_interval_ms);
                    every(ui, "High", &mut m.high_interval_ms);
                    every(ui, "Critical", &mut m.critical_interval_ms);
                    every(ui, "Emergency", &mut m.emergency_interval_ms);
                    number(
                        ui,
                        "Process scan",
                        &mut m.process_interval_ms,
                        1000..=300000,
                        " ms",
                        "Full process scans cost more than system samples",
                    );
                });
            },
        );
    }

    /// Settings that the daemon reads only when it starts.
    fn restart_hint(&mut self, ui: &mut Ui, what: &str) {
        let online = self.online();
        ui.horizontal_wrapped(|ui| {
            let text = format!("Changes to {what} apply after monitoring restarts.");
            ui.colored_label(self.p.dim, text);
            let button = egui::Button::new("Restart monitoring…");
            if ui
                .add_enabled(online && self.draft == self.saved, button)
                .on_disabled_hover_text("Save your changes first. Requires a connected daemon")
                .clicked()
            {
                self.dialog = Some(Dialog::Restart);
            }
        });
    }

    fn help(&mut self, ui: &mut Ui) {
        let p = self.p;
        let reading = self.prefs.report.is_some();
        section(
            ui,
            p,
            "Help and bug reports",
            "Diagnostics are a short text about NeroCore and this computer for a bug report. They leave out names of people, apps, files and folders. You see the text before you copy it, and nothing is sent anywhere.",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    let label = if reading {
                        "Reading…"
                    } else {
                        "Copy diagnostics…"
                    };
                    if ui.add_enabled(!reading, egui::Button::new(label)).clicked() {
                        let (tx, rx) = mpsc::sync_channel(1);
                        let (collect, runtime) = (self.prefs.collect, self.runtime.clone());
                        let ctx = ui.ctx().clone();
                        // It waits for the daemon and systemd.
                        std::thread::spawn(move || {
                            if tx.send(collect(&runtime)).is_ok() {
                                ctx.request_repaint();
                            }
                        });
                        self.prefs.report = Some(rx);
                    }
                    let clean = self.draft == self.saved;
                    if ui
                        .add_enabled(clean, egui::Button::new("Show the welcome screen"))
                        .on_disabled_hover_text("Save or discard your changes first")
                        .clicked()
                        && let Ok(paths) = Paths::discover()
                    {
                        self.welcome = Some(welcome::View::new(welcome::seen_file(&paths)));
                    }
                });
                ui.label(format!("Report a problem or an idea: {ISSUES}"));
            },
        );
    }

    /// Show the diagnostics text once it is ready.
    pub(super) fn show_report(&mut self) {
        if self.dialog.is_some() {
            return;
        }
        match self.prefs.report.as_ref().map(Receiver::try_recv) {
            Some(Ok(text)) => {
                self.prefs.report = None;
                self.dialog = Some(Dialog::Report(text));
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.prefs.report = None;
                self.notify("The diagnostics could not be read.", true);
            }
            _ => {}
        }
    }

    fn transfer(&mut self, ui: &mut Ui) {
        let p = self.p;
        section(
            ui,
            p,
            "Copy or reset your settings",
            "An imported file is only loaded for review. Nothing changes until you save, and changes that affect your safety or privacy, such as allowing NeroCore to close apps, ask for confirmation.",
            |ui| {
                ui.label("Load settings from a file");
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        look::field(
                            p,
                            &mut self.prefs.import,
                            "for example /path/to/config.toml",
                        )
                        .desired_width(320.),
                    );
                    if ui.button("Import").clicked() {
                        let path = PathBuf::from(self.prefs.import.trim());
                        match nerocore_platform::storage::import(&path) {
                            Ok(c) => {
                                self.draft = c;
                                self.notify(
                                    "Imported into the editor. Review and save to apply.",
                                    false,
                                );
                            }
                            Err(e) => self.notify(format!("Import rejected: {e}"), true),
                        }
                    }
                });
                ui.add_space(6.);
                ui.label("Write your saved settings to a new file");
                ui.horizontal_wrapped(|ui| {
                    ui.add(look::field(p, &mut self.prefs.export, "").desired_width(320.));
                    if ui.button("Export saved settings").clicked() {
                        let path = PathBuf::from(self.prefs.export.trim());
                        let result = self
                            .saved
                            .encode()
                            .map_err(|e| e.to_string())
                            .and_then(|t| history::write_new(&path, &t).map_err(|e| e.to_string()));
                        match result {
                            Ok(()) => self.notify(format!("Exported to {}", path.display()), false),
                            Err(e) => self.notify(
                                format!(
                                    "Export failed: {e}. Existing files are never overwritten."
                                ),
                                true,
                            ),
                        }
                    }
                });
                ui.add_space(6.);
                ui.label("Start again with safe settings");
                if ui.button("Reset to defaults…").clicked() {
                    self.dialog = Some(Dialog::Reset);
                }
            },
        );
    }

    fn about(&mut self, ui: &mut Ui) {
        let p = self.p;
        let online = self.online();
        let s = self.status.as_deref();
        let m = s.and_then(|s| s.latest).map(|x| x.data).unwrap_or_default();
        let session =
            std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| std::env::consts::OS.into());
        section(ui, p, "About", "", |ui| {
            egui::Grid::new("about")
                .num_columns(2)
                .spacing([16., 2.])
                .min_row_height(22.)
                .show(ui, |ui| {
                    let mut kv = |k: &str, v: String| {
                        ui.colored_label(p.dim, k);
                        ui.add(egui::Label::new(v).wrap());
                        ui.end_row();
                    };
                    kv("Version", env!("CARGO_PKG_VERSION").into());
                    kv("IPC protocol", nerocore_ipc::VERSION.to_string());
                    kv(
                        "Daemon",
                        match s {
                            Some(s) if online => {
                                format!("PID {} · up {} min", s.pid, s.uptime.as_secs() / 60)
                            }
                            _ => "Not connected".into(),
                        },
                    );
                    kv("Runtime directory", self.runtime.display().to_string());
                    kv("Session", session.clone());
                });
            ui.add_space(6.);
            ui.label(Text::new("What works on this computer").size(look::TITLE));
            let mut lim = Vec::new();
            if let Some(s) = s {
                lim.push(if s.native_pressure_events {
                    "Native memory pressure events are active.".to_string()
                } else {
                    "Native memory pressure events are unavailable. Pressure is derived from polling only.".into()
                });
                if s.truncated {
                    lim.push("The process list is truncated, so some applications are not shown or eligible.".into());
                }
            }
            if !matches!(m.commit_limit_enforced, Metric::Value(true)) {
                lim.push("Commit limits are not enforced on this system, so forecasts use available RAM only.".into());
            }
            #[cfg(target_os = "linux")]
            if let Err(e) = hotkey::available() {
                lim.push(e);
            }
            #[cfg(windows)]
            lim.push("Only an existing named Job Object with a verified hard limit can report enforcement. Other budgets are advisory.".into());
            #[cfg(target_os="macos")]
            lim.push("Budgets are advisory. Available RAM estimates free plus inactive memory. Compression reports physical storage.".into());
            #[cfg(not(target_os="linux"))]
            lim.push("Only cooperative memory release is supported. Process signals and budget changes are unavailable.".into());
            #[cfg(target_os="linux")]
            lim.push("Budgets are advisory unless a rule opts into enforcement in a dedicated systemd scope with the memory controller delegated.".into());
            lim.push(
                "Recovery acts only on your own applications. NeroCore never elevates privileges."
                    .into(),
            );
            for l in lim {
                ui.colored_label(p.dim, format!("•  {l}"));
            }
            ui.add_space(4.);
            ui.horizontal(|ui| {
                let restart = egui::Button::new("Restart monitoring…");
                if ui.add_enabled(online, restart).clicked() {
                    self.dialog = Some(Dialog::Restart);
                }
                let stop = egui::Button::new("Stop monitoring…");
                if ui.add_enabled(online, stop).clicked() {
                    self.dialog = Some(Dialog::Stop);
                }
            });
        });
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn autostart_entries_quote_and_round_trip() {
        let text = autostart_entry(Path::new("/opt/Nero Core/$bin/nerocore-gui"));
        #[cfg(target_os = "macos")]
        {
            assert!(text.contains(
                "<string>/opt/Nero Core/$bin/nerocore-gui</string><string>--login</string>"
            ));
            assert!(autostart_entry(Path::new("/a&b/x")).contains("/a&amp;b/x"));
        }
        #[cfg(target_os = "linux")]
        assert!(text.contains("Exec=\"/opt/Nero Core/\\$bin/nerocore-gui\" --login\n"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autostart").join("test-entry");
        let exe = Path::new("/usr/bin/nerocore-gui");
        sync_autostart(&path, true, exe).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            autostart_entry(exe)
        );
        sync_autostart(&path, true, exe).unwrap();
        sync_autostart(&path, false, exe).unwrap();
        assert!(!path.exists());
        sync_autostart(&path, false, exe).unwrap();
    }
}
