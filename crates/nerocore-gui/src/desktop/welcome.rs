//! The first screen of a new user: what NeroCore does, that it closes nothing
//! by itself, and two switches. It never offers automation or the freeze guard.
//!
//! That it was seen is an empty file in the state folder, not a setting. A
//! setting needs the daemon, which often does not run yet, and 0.2.0 would
//! refuse a settings file with one that it does not know.
use super::*;
use look::explained;

const SEEN: &str = "welcome-seen";
const WIDTH: f32 = 680.;

/// The file that says that the screen was seen.
pub fn seen_file(paths: &Paths) -> PathBuf {
    paths.logs.with_file_name(SEEN)
}

/// Whether this is a new user. People with a settings file have already used
/// NeroCore, for example an older version, and chose their settings. A file
/// that cannot be looked up counts as seen, so that the screen cannot come back
/// every time.
pub fn wanted(paths: &Paths) -> bool {
    let missing = |path: &Path| matches!(path.try_exists(), Ok(false));
    missing(&seen_file(paths)) && missing(&paths.config)
}

fn remember(file: &Path) -> std::io::Result<()> {
    nerocore_platform::storage::atomic_write(file, |_| Ok(()))
}

pub struct View {
    seen: PathBuf,
    /// What the user chose here. `None` follows the settings.
    login: Option<bool>,
    record: Option<bool>,
    /// The choice was sent or is being confirmed. The screen closes once the
    /// daemon has saved it.
    sent: bool,
    /// The user did something here. A window that starts minimized at login
    /// and is closed again was not seen.
    used: bool,
}

impl View {
    pub fn new(seen: PathBuf) -> Self {
        Self {
            seen,
            login: None,
            record: None,
            sent: false,
            used: false,
        }
    }
}

/// The two switches. Only the daemon can save them.
fn choices(ui: &mut Ui, p: Palette, online: bool, login: &mut bool, record: &mut bool) {
    let note = if online {
        "Both are optional. You can change them later in Settings."
    } else {
        "Both are optional. Start monitoring first, or turn them on later in Settings."
    };
    look::section(ui, p, "Two things you can turn on", note, |ui| {
        ui.add_enabled_ui(online, |ui| {
            explained(
                ui,
                p,
                login,
                "Start NeroCore when I log in",
                "Monitoring and the tray icon then start by themselves.",
            );
            explained(
                ui,
                p,
                record,
                "Record what happens when memory runs out",
                "NeroCore can then explain a freeze after a restart. The records have the names of your largest apps and stay on this computer.",
            );
        });
    });
}

impl App {
    pub(super) fn welcome_screen(&mut self, ctx: &egui::Context) {
        let p = self.p;
        let online = self.online();
        let Some(mut view) = self.welcome.take() else {
            return;
        };
        view.used |= ctx.input(|i| {
            use egui::Event::{Key, MouseWheel, PointerButton, PointerMoved, Touch};
            let mut events = i.events.iter();
            events.any(|e| {
                matches!(
                    e,
                    Key { .. }
                        | MouseWheel { .. }
                        | PointerButton { .. }
                        | PointerMoved(_)
                        | Touch { .. }
                )
            })
        });
        let mut login = view.login.unwrap_or(self.saved.ui.launch_at_login);
        let mut record = view.record.unwrap_or(self.saved.incidents.enabled);
        let (mut done, mut skip) = (false, false);
        let compact = look::compact(ctx);
        if !compact {
            let width = (ctx.content_rect().width() * 0.4).clamp(380., 640.);
            look::panel(ctx, p, true, "welcome", width, |ui| {
                let radius = (ui.available_width() / 2.).min(190.);
                let space = ui.ctx().content_rect().height() - 2. * radius - 200.;
                ui.add_space((space / 2.).clamp(0., 200.));
                let size = Vec2::new(ui.available_width(), 2. * radius + 20.);
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                let at = egui::pos2(rect.left() + radius, rect.top() + radius);
                seal::paint(ui.painter(), at, radius * 0.93, ui.visuals().dark_mode);
                ui.label(Text::new("Welcome to NeroCore").size(look::ANSWER));
            });
        }
        // Always in sight, also in a small window.
        let frame = egui::Frame::new().fill(p.bg).inner_margin(28);
        let bottom = frame.inner_margin(egui::Margin::symmetric(28, 16));
        let buttons = egui::TopBottomPanel::bottom("welcome buttons").show_separator_line(false);
        buttons.frame(bottom).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let tall = Vec2::new(0., 42.);
                let start = look::primary(p, "Start using NeroCore").min_size(tall);
                done = ui.add(start).clicked();
                skip = ui.add(egui::Button::new("Skip").min_size(tall)).clicked();
            });
        });
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.set_max_width(WIDTH.min(ui.available_width() - 10.));
                if compact {
                    ui.horizontal(|ui| {
                        let size = Vec2::splat(56.);
                        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                        seal::paint(ui.painter(), rect.center(), 28., ui.visuals().dark_mode);
                        ui.label(Text::new("Welcome to NeroCore").size(look::DISPLAY));
                    });
                } else {
                    ui.add_space(30.);
                }
                self.promises(ui);
                ui.add_space(10.);
                self.monitoring_state(ui, online);
                ui.add_space(18.);
                choices(ui, p, online, &mut login, &mut record);
                if self.failed && !self.banner.is_empty() {
                    ui.colored_label(p.red, &self.banner);
                }
            });
        });
        // The key belongs to a question that is open.
        skip |= self.dialog.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape));

        let same = |app: &Self| {
            login == app.saved.ui.launch_at_login && record == app.saved.incidents.enabled
        };
        if done && !same(self) {
            // Only these two settings. Recording is confirmed first.
            let mut config = self.saved.clone();
            config.ui.launch_at_login = login;
            config.incidents.enabled = record;
            view.sent = true;
            self.banner.clear();
            self.submit(config);
        }
        if skip || (done || view.sent) && same(self) {
            return self.leave_welcome(&view);
        }
        // Untouched switches go on following the settings.
        view.login =
            (view.login.is_some() || login != self.saved.ui.launch_at_login).then_some(login);
        view.record =
            (view.record.is_some() || record != self.saved.incidents.enabled).then_some(record);
        self.welcome = Some(view);
    }

    fn promises(&self, ui: &mut Ui) {
        let p = self.p;
        let (a, g) = (&self.saved.automation, &self.saved.guard);
        let closes = !a.paused && (a.enabled && !a.dry_run || g.enabled && !g.dry_run);
        let closing = if closes {
            "You allowed NeroCore to close apps when memory runs out. The Automation page has the details."
        } else {
            "NeroCore does not close your apps by itself. That is off until you turn it on."
        };
        for (sign, text) in [
            (
                icon::SQUARES_FOUR,
                "See what uses your RAM: apps, files and Linux itself.",
            ),
            (icon::WARNING, "Get a warning when memory runs low."),
            (icon::SHIELD_CHECK, closing),
            (
                icon::STACK,
                "Your data stays on this computer. Nothing is sent anywhere.",
            ),
        ] {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().interact_size.y = 22.;
                ui.label(Text::new(sign).size(look::HEAD).color(p.mark));
                ui.add(egui::Label::new(Text::new(text).size(look::TITLE)).wrap());
            });
            ui.add_space(4.);
        }
    }

    /// The daemon usually does not run yet when somebody opens the app first.
    fn monitoring_state(&mut self, ui: &mut Ui, online: bool) {
        let p = self.p;
        ui.horizontal_wrapped(|ui| {
            if online {
                ui.colored_label(p.green, "Monitoring is running.");
            } else if let Some(step) = self.update {
                ui.colored_label(p.yellow, &self.offline);
                self.offer_restart(ui, step);
            } else if self.offline.is_empty() || self.offline == CONNECTING {
                ui.colored_label(p.dim, "Looking for monitoring…");
            } else if self.starting() {
                ui.colored_label(p.dim, &self.banner);
            } else {
                ui.colored_label(p.yellow, "Monitoring is not running yet.");
                if ui.button("Start monitoring").clicked() {
                    self.begin(Job::Start);
                }
            }
        });
    }

    fn leave_welcome(&mut self, view: &View) {
        if let Err(e) = remember(&view.seen) {
            self.notify(
                format!("The welcome screen can come back, because this was not saved: {e}"),
                true,
            );
        }
    }

    /// Closing the window is an answer too, if the screen was used.
    pub(super) fn close_welcome(&mut self) {
        if let Some(view) = self.welcome.take()
            && view.used
        {
            let _ = remember(&view.seen);
        }
    }
}

#[cfg(test)]
#[path = "welcome_tests.rs"]
mod tests;
