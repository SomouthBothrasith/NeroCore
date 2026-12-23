//! Edits a draft of the daemon's settings. Nothing changes until the daemon
//! accepts a save; safety-loosening edits are confirmed first.
use super::*;
use dialogs::{Dialog, RuleEditor, RuleMode, action_name};

/// What the freeze guard could end, looked up in a thread, because it reads
/// from disk. Shared with that thread and kept by the user interface.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct Look {
    busy: bool,
    at: Option<Instant>,
    found: Option<nerocore_platform::reach::Reach>,
}

#[cfg(target_os = "linux")]
type Shared = std::sync::Arc<std::sync::Mutex<Look>>;

#[cfg(target_os = "linux")]
fn shared(ctx: &egui::Context) -> Shared {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Shared>(egui::Id::new("guard reach"))
            .clone()
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn set_reach(ctx: &egui::Context, found: nerocore_platform::reach::Reach) {
    shared(ctx).lock().unwrap().found = Some(found);
}

/// How often it is looked up again while the page is shown.
#[cfg(target_os = "linux")]
const LOOK_AGAIN: Duration = Duration::from_secs(15);

/// The open apps that the guard could end, in short sentences.
#[cfg(target_os = "linux")]
fn reach(ctx: &egui::Context, policy: &nerocore_engine::rules::Policy) -> Vec<String> {
    let shared = shared(ctx);
    let Ok(mut look) = shared.lock() else {
        return Vec::new();
    };
    // Tests must not depend on what runs on the computer.
    if !cfg!(test) && !look.busy && look.at.is_none_or(|t| t.elapsed() >= LOOK_AGAIN) {
        look.busy = true;
        let (shared, policy, ctx) = (shared.clone(), policy.clone(), ctx.clone());
        std::thread::spawn(move || {
            let found = nerocore_platform::linux::reach::reach(&policy).ok();
            if let Ok(mut look) = shared.lock() {
                *look = Look {
                    busy: false,
                    at: Some(Instant::now()),
                    found,
                };
            }
            ctx.request_repaint();
        });
    }
    look.found.iter().flat_map(|r| r.lines()).collect()
}
#[cfg(not(target_os = "linux"))]
fn reach(_: &egui::Context, _: &nerocore_engine::rules::Policy) -> Vec<String> {
    Vec::new()
}

pub(super) fn section(
    ui: &mut Ui,
    p: Palette,
    title: &str,
    note: &str,
    body: impl FnOnce(&mut Ui),
) {
    p.card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(Text::new(title).size(16.).strong());
        if !note.is_empty() {
            ui.colored_label(p.dim, note);
        }
        ui.add_space(4.);
        body(ui);
    });
}

pub(super) fn number<T: egui::emath::Numeric>(
    ui: &mut Ui,
    label: &str,
    value: &mut T,
    range: std::ops::RangeInclusive<T>,
    suffix: &str,
    help: &str,
) {
    let l = ui.label(label);
    if !help.is_empty() {
        l.on_hover_text(help);
    }
    ui.add(egui::DragValue::new(value).range(range).suffix(suffix));
    ui.end_row();
}

pub(super) fn explained(ui: &mut Ui, p: Palette, value: &mut bool, label: &str, why: &str) {
    ui.checkbox(value, label);
    ui.indent(label, |ui| ui.colored_label(p.dim, why));
}

impl App {
    /// Save and discard controls shared by the Automation and Settings pages.
    pub(super) fn footer(&mut self, ui: &mut Ui) {
        let p = self.p;
        let dirty = self.draft != self.saved;
        let invalid = self.draft.validate().err();
        ui.add_space(6.);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    dirty && invalid.is_none() && self.online(),
                    egui::Button::new("Save changes"),
                )
                .on_disabled_hover_text("Requires a valid edit and a connected daemon")
                .clicked()
            {
                self.submit(self.draft.clone());
            }
            if ui
                .add_enabled(dirty, egui::Button::new("Discard"))
                .clicked()
            {
                self.draft = self.saved.clone();
                self.draft_base = self.saved.fingerprint();
                self.light = self.saved.ui.theme == Theme::Light;
                self.banner.clear();
            }
            match (&invalid, dirty) {
                (Some(e), _) => ui.colored_label(p.red, e),
                (None, true) => ui.colored_label(p.yellow, "Unsaved changes"),
                (None, false) => ui.colored_label(p.dim, "Saved settings"),
            };
        });
    }

    pub(super) fn automation(&mut self, ui: &mut Ui) {
        let p = self.p;
        let online = self.online();
        let paused = self.saved.automation.paused;
        section(ui, p, "Protection", "", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(Text::new(self.protection(online)).size(17.).strong());
                if paused {
                    if ui
                        .add_enabled(online, egui::Button::new("Resume automation…"))
                        .clicked()
                    {
                        self.dialog = Some(Dialog::Resume);
                    }
                } else if ui
                    .add_enabled(online, egui::Button::new("Pause automation"))
                    .clicked()
                {
                    self.operate(Operation::Pause {
                        paused: true,
                        confirmed: false,
                    });
                }
            });
            ui.colored_label(
                p.dim,
                "Pausing stops automatic and manual recovery immediately. Sampling, warnings and history continue. Existing resource limits stay in place.",
            );
        });
        let a = &mut self.draft.automation;
        section(
            ui,
            p,
            "Recovery",
            "Changes that make recovery more likely ask for confirmation when you save.",
            |ui| {
                explained(
                    ui,
                    p,
                    &mut a.enabled,
                    "Allow automatic recovery",
                    "Off by default. When off, NeroCore only monitors and warns, and no rule action runs automatically or from the tray.",
                );
                explained(
                    ui,
                    p,
                    &mut a.dry_run,
                    "Dry run",
                    "Every decision is evaluated and recorded as a preview, but nothing is sent to any application.",
                );
                #[cfg(not(target_os="linux"))]
                ui.colored_label(p.dim,"Recovery requires an application that supports cooperative memory release. Automatic termination is unavailable.");
                #[cfg(target_os = "linux")]
                explained(
                    ui,
                    p,
                    &mut a.allow_termination,
                    "Allow forced termination in an emergency",
                    "Only for rules marked disposable that approve termination, at Emergency pressure with high confidence. Termination loses unsaved work.",
                );
                egui::Grid::new("limits").num_columns(2).spacing([16., 6.]).show(ui, |ui| {
                number(ui, "Per-application cooldown", &mut a.cooldown_seconds, 1..=86400, " s", "Minimum time between actions for the same rule");
                number(ui, "Grace after warning", &mut a.grace_seconds, 1..=3600, " s", "Time after a delivered warning before any action, so you can react first");
                number(ui, "Action allowance", &mut a.max_actions, 1..=32, "", "Maximum actions within the window below");
                number(ui, "Allowance window", &mut a.window_seconds, 1..=86400, " s", "");
            });
            },
        );
        self.guard(ui);
        self.killers(ui);
        let pr = &mut self.draft.pressure;
        section(
            ui,
            p,
            "Pressure thresholds",
            "Utilization alone never triggers recovery: the daemon also needs a confident shortage below the critical reserve. Applies after the daemon restarts.",
            |ui| {
                egui::Grid::new("pressure")
                    .num_columns(2)
                    .spacing([16., 6.])
                    .show(ui, |ui| {
                        number(ui, "Elevated", &mut pr.elevated_percent, 1..=100, " %", "");
                        number(
                            ui,
                            "High",
                            &mut pr.high_percent,
                            1..=100,
                            " %",
                            "Recovery can begin at High only for approved cooperative steps",
                        );
                        number(
                            ui,
                            "Critical",
                            &mut pr.critical_percent,
                            1..=100,
                            " %",
                            "Graceful close requires Critical pressure",
                        );
                        number(
                            ui,
                            "Emergency",
                            &mut pr.emergency_percent,
                            1..=100,
                            " %",
                            "Termination requires Emergency pressure",
                        );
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
                            "",
                        );
                    });
            },
        );
        let n = &mut self.draft.notifications;
        let g = &mut self.draft.growth;
        section(
            ui,
            p,
            "Warnings",
            "Desktop warnings are delivered by the daemon, even when this window is closed. Applies after the daemon restarts.",
            |ui| {
                ui.checkbox(
                    &mut n.enabled,
                    "Show desktop warnings for pressure and budgets",
                );
                egui::Grid::new("warn")
                    .num_columns(2)
                    .spacing([16., 6.])
                    .show(ui, |ui| {
                        number(
                            ui,
                            "Warning cooldown",
                            &mut n.cooldown_seconds,
                            10..=86400,
                            " s",
                            "",
                        );
                        number(
                            ui,
                            "Suspicious growth minimum",
                            &mut g.minimum_growth_mib,
                            1..=1048576,
                            " MiB",
                            "Smallest sustained growth reported as suspicious",
                        );
                    });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Growth windows");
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
            },
        );
        self.rules(ui);
        self.protected(ui);
        self.preview(ui);
        self.footer(ui);
    }

    /// The freeze guard's switches and thresholds, with what the daemon
    /// reports about its support and last action.
    fn guard(&mut self, ui: &mut Ui) {
        let p = self.p;
        let live = self
            .status
            .as_ref()
            .filter(|_| self.online())
            .map(|s| (s.guard.clone(), s.latest));
        let reach = match live {
            Some(_) => reach(ui.ctx(), &self.saved.policy),
            None => Vec::new(),
        };
        let g = &mut self.draft.guard;
        section(
            ui,
            p,
            "Freeze guard",
            "When memory is nearly exhausted, the freeze guard can end an eligible application without warning or a grace period. Unsaved work will be lost.",
            |ui| {
                explained(
                    ui,
                    p,
                    &mut g.enabled,
                    "Turn on the freeze guard",
                    "Off by default. It may close or kill an application you are using, and unsaved work in that application is lost. It never touches protected applications, NeroCore, session services or other users' processes. Pausing automation also pauses the guard.",
                );
                explained(
                    ui,
                    p,
                    &mut g.dry_run,
                    "Dry run",
                    "Records what the guard would do and ends nothing.",
                );
                egui::Grid::new("guard").num_columns(2).spacing([16., 6.]).show(ui, |ui| {
                    number(ui, "Close below", &mut g.term_percent, 2..=20, " % available", "Ask the largest application to close when available memory falls below this share of RAM. The result is kept between 128 MiB and 1 GiB.");
                    number(ui, "Kill below", &mut g.kill_percent, 1..=19, " % available", "Kill it when available memory falls below this share of RAM, kept between 64 and 512 MiB. Must be lower than the close threshold.");
                    number(ui, "Free swap at or below", &mut g.swap_percent, 1..=100, " %", "Act only when swap is also nearly full. 100 ignores swap.");
                    number(ui, "Wait before killing", &mut g.term_wait_seconds, 1..=60, " s", "Time an application gets to close before it is killed");
                    number(ui, "Action allowance", &mut g.max_actions, 1..=32, "", "Most applications the guard ends within the window below");
                    number(ui, "Allowance window", &mut g.window_seconds, 60..=86400, " s", "");
                });
                let total =
                    live.as_ref()
                        .and_then(|(_, s)| match s.as_ref()?.data.physical_total_bytes {
                            nerocore_engine::metrics::Metric::Value(n) => Some(n),
                            _ => None,
                        });
                if let Some(total) = total
                    && g.validate_percentages()
                {
                    let (term, kill) = g.thresholds(total);
                    ui.colored_label(
                        p.dim,
                        format!(
                            "On this computer: close below {} and kill below {} available.",
                            size(Some(term)),
                            size(Some(kill))
                        ),
                    );
                }
                match live {
                    Some((s, _)) => {
                        if let Some(why) = &s.unavailable {
                            ui.colored_label(p.yellow, format!("Unavailable: {why}"));
                        }
                        for line in &reach {
                            ui.label(line);
                        }
                        if let Some(why) = &s.stopped {
                            ui.colored_label(p.yellow, format!("Holding back: {why}"));
                        }
                        if let Some(why) = &s.lock_warning {
                            ui.colored_label(p.yellow, why);
                        }
                        ui.colored_label(
                            p.dim,
                            match &s.last {
                                Some(r) => format!(
                                    "Last action: {}, {}",
                                    dashboard::event_text(r),
                                    history::when(wall(), r.unix_seconds)
                                ),
                                None => "Last action: none".into(),
                            },
                        );
                    }
                    None => {
                        ui.colored_label(
                            p.dim,
                            "Availability unknown while the daemon is offline.",
                        );
                    }
                }
            },
        );
    }

    /// Other tools and the kernel, which can end applications without NeroCore.
    fn killers(&self, ui: &mut Ui) {
        use nerocore_engine::{killers, metrics::Unavailable};
        let p = self.p;
        let status = self.status.as_ref().filter(|_| self.online());
        let total = status
            .and_then(|s| s.latest)
            .map_or(Metric::default(), |m| m.data.oom_kills_total);
        let kernel = status.and_then(|s| killers::kernel_text(total, s.killers.kernel_kills));
        if kernel.is_none()
            && status.is_some_and(|s| s.killers.tools == Metric::Missing(Unavailable::Unsupported))
        {
            return;
        }
        section(
            ui,
            p,
            "Other out-of-memory killers",
            "Linux and other tools can also end applications when memory is low. NeroCore does not control them.",
            |ui| {
                let Some(s) = status else {
                    ui.colored_label(p.dim, "Unknown while the daemon is offline.");
                    return;
                };
                let running = matches!(&s.killers.tools, Metric::Value(t) if !t.is_empty());
                ui.colored_label(
                    if running { p.yellow } else { p.dim },
                    killers::tools_text(&s.killers.tools),
                );
                ui.colored_label(
                    p.dim,
                    kernel.unwrap_or_else(|| {
                        "It is not known whether Linux ended any process.".into()
                    }),
                );
                if let Some(at) = s.killers.last_kernel_kill {
                    ui.colored_label(p.dim, format!("Last seen: {}", history::when(wall(), at)));
                }
            },
        );
    }

    fn rules(&mut self, ui: &mut Ui) {
        let p = self.p;
        let mut edit = None;
        let mut remove = None;
        section(
            ui,
            p,
            "Budgets and recovery strategies",
            "Each rule names executables, an optional budget and the recovery steps you approve, tried in order: release, pause, close, terminate. Disposable marks applications that may be paused or terminated.",
            |ui| {
                if self.draft.policy.rules.is_empty() {
                    ui.colored_label(
                        p.dim,
                        "No rules. Create one here or from a process on the Processes page.",
                    );
                }
                egui::Grid::new("rules")
                    .num_columns(5)
                    .striped(true)
                    .spacing([14., 6.])
                    .show(ui, |ui| {
                        for h in ["Rule", "Budget", "Steps", "Flags", ""] {
                            ui.colored_label(p.dim, h);
                        }
                        ui.end_row();
                        for (i, r) in self.draft.policy.rules.iter().enumerate() {
                            ui.label(&r.name).on_hover_text(
                                r.executables
                                    .iter()
                                    .map(|x| x.display().to_string())
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            );
                            ui.label(match (r.soft_mib, r.hard_mib) {
                                (Some(s), Some(h)) => format!("{s} / {h} MiB"),
                                (Some(n), None) | (None, Some(n)) => format!("{n} MiB"),
                                _ => "—".into(),
                            });
                            ui.label(if r.actions.is_empty() {
                                "Warn only".to_string()
                            } else {
                                r.actions
                                    .iter()
                                    .map(|a| action_name(*a))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            });
                            let flags: Vec<&str> = [
                                (r.protected, "protected"),
                                (r.disposable, "disposable"),
                                (r.track_children, "children"),
                                (!r.warn, "silent"),
                            ]
                            .into_iter()
                            .filter_map(|(on, s)| on.then_some(s))
                            .collect();
                            ui.label(flags.join(", "));
                            ui.horizontal(|ui| {
                                if ui
                                    .small_button(icon::PENCIL_SIMPLE)
                                    .on_hover_text("Edit")
                                    .clicked()
                                {
                                    edit = Some(i);
                                }
                                if ui
                                    .small_button(icon::TRASH)
                                    .on_hover_text("Remove")
                                    .clicked()
                                {
                                    remove = Some(i);
                                }
                            });
                            ui.end_row();
                        }
                    });
                if ui.button(format!("{}  Add rule", icon::PLUS)).clicked() {
                    self.dialog = Some(Dialog::Rule(RuleEditor::for_path(
                        RuleMode::Draft(None),
                        Path::new(if cfg!(windows) {
                            r"C:\Program Files\App\app.exe"
                        } else {
                            "/usr/bin/app"
                        }),
                        &self.draft.policy,
                    )));
                }
            },
        );
        if let Some(i) = edit {
            self.dialog = Some(Dialog::Rule(RuleEditor::new(
                RuleMode::Draft(Some(i)),
                self.draft.policy.rules[i].clone(),
            )));
        }
        if let Some(i) = remove {
            self.draft.policy.rules.remove(i);
        }
    }

    fn protected(&mut self, ui: &mut Ui) {
        let p = self.p;
        let mut remove = None;
        section(
            ui,
            p,
            "Protected applications",
            "Protected executables are never acted on, whatever a rule says. System processes and NeroCore are always protected.",
            |ui| {
                for (i, path) in self.draft.policy.protected.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui
                            .small_button(icon::X)
                            .on_hover_text("Remove protection")
                            .clicked()
                        {
                            remove = Some(i);
                        }
                        ui.label(path.display().to_string());
                    });
                }
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.prefs.protect)
                            .hint_text(if cfg!(windows) {
                                r"C:\Program Files\App\app.exe"
                            } else {
                                "/usr/bin/application"
                            })
                            .desired_width(300.),
                    );
                    let path = PathBuf::from(self.prefs.protect.trim());
                    let valid = nerocore_engine::rules::valid_path(&path);
                    if ui
                        .add_enabled(valid, egui::Button::new("Protect"))
                        .clicked()
                        && !self.draft.policy.protected.contains(&path)
                    {
                        self.draft.policy.protected.push(path);
                        self.prefs.protect.clear();
                    }
                });
            },
        );
        if let Some(i) = remove {
            self.draft.policy.protected.remove(i);
        }
    }

    fn preview(&mut self, ui: &mut Ui) {
        let p = self.p;
        section(
            ui,
            p,
            "Dry-run preview",
            "Ask the daemon what the saved policy would do right now for every running application with a rule. Nothing is executed. The CLI equivalent is `nerocore recover --dry-run`.",
            |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.online(), egui::Button::new("Preview now"))
                        .clicked()
                    {
                        self.operate(Operation::Preview);
                    }
                    if self.draft != self.saved {
                        ui.colored_label(
                            p.yellow,
                            "Previews use saved settings, not unsaved edits.",
                        );
                    }
                });
                if self.decisions.is_empty() {
                    return;
                }
                let names: HashMap<ProcessIdentity, String> = self
                    .scan
                    .iter()
                    .flat_map(|s| &s.rows)
                    .filter_map(|r| Some((r.data.identity().ok()?, processes::name(&r.data))))
                    .collect();
                egui::Grid::new("decisions")
                    .num_columns(5)
                    .striped(true)
                    .spacing([14., 6.])
                    .show(ui, |ui| {
                        for h in ["Process", "Rule", "Next step", "Verdict", "Reason"] {
                            ui.colored_label(p.dim, h);
                        }
                        ui.end_row();
                        for d in &self.decisions {
                            ui.label(format!(
                                "{} ({})",
                                names.get(&d.target).map_or("Exited", String::as_str),
                                d.target.pid
                            ));
                            ui.label(d.rule.as_deref().unwrap_or("—"));
                            ui.label(d.action.map_or("—", action_name));
                            ui.colored_label(
                                if d.eligible { p.green } else { p.dim },
                                if d.eligible { "Permitted" } else { "Not now" },
                            );
                            ui.add(egui::Label::new(&d.reason).wrap());
                            ui.end_row();
                        }
                    });
            },
        );
    }
}
