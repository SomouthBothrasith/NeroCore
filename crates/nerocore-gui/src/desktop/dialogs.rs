//! Confirmations pin what the user saw. A process target keeps the PID,
//! creation time and executable from the scan, so the daemon can reject the
//! request if the process changed while the dialog was open.
use super::*;
use nerocore_engine::rules::{Action, Rule};
use nerocore_ipc::Target;

pub enum Dialog {
    Save {
        base: u64,
        config: Config,
        changes: Vec<String>,
    },
    Act {
        target: Target,
        name: String,
        action: Action,
        understood: bool,
    },
    Rule(RuleEditor),
    Unprotect(PathBuf),
    Resume,
    Stop,
    /// The daemon reads some settings only when it starts.
    Restart,
    Reset,
    /// Closing the window would lose unsaved changes. Holds the dialog that was
    /// open before.
    Leave(Option<Box<Dialog>>),
    /// The diagnostics text, shown before it can be copied.
    Report(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RuleMode {
    /// Send to the daemon immediately.
    Add,
    /// Edit the unsaved Automation draft. `None` appends.
    Draft(Option<usize>),
}

pub struct RuleEditor {
    pub mode: RuleMode,
    pub rule: Rule,
    pub paths: String,
    pub soft: Option<u64>,
    pub hard: Option<u64>,
    pub scope: String,
    pub approve: bool,
}

pub const ACTIONS: [Action; 5] = [
    Action::Release,
    Action::Pause,
    Action::Close,
    Action::Terminate,
    Action::Enforce,
];

pub fn action_name(a: Action) -> &'static str {
    match a {
        Action::Release => "Ask to release memory",
        Action::Pause => "Pause briefly",
        Action::Close => "Graceful close",
        Action::Terminate => "Force termination",
        Action::Enforce => "Enforce memory limit",
    }
}

/// Plain-language consequences shown next to every disruptive choice.
pub fn explain(a: Action) -> String {
    let extra = match a {
        Action::Release => " Only applications that implement NeroCore's release protocol respond.",
        Action::Pause => {
            " Pausing does not free memory by itself. The process stays resident in RAM while stopped and resumes after 250 ms."
        }
        Action::Close => " The application may prompt to save, or may lose unsaved work.",
        Action::Terminate => {
            " Requires disposable status, global permission and confident Emergency pressure."
        }
        Action::Enforce => {
            " A hard limit (memory.max) lets the kernel kill the workload when it is reached. It needs a dedicated nerocore-*.scope."
        }
    };
    format!("{}{extra}", a.risk())
}

pub fn rule_name(path: &Path) -> String {
    let base: String = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_.-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    if base.is_empty() { "app".into() } else { base }
}

impl RuleEditor {
    pub fn new(mode: RuleMode, rule: Rule) -> Self {
        Self {
            mode,
            paths: rule
                .executables
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n"),
            soft: rule.soft_mib,
            hard: rule.hard_mib,
            scope: rule.scope.clone().unwrap_or_default(),
            approve: false,
            rule,
        }
    }
    pub fn for_path(mode: RuleMode, path: &Path, policy: &nerocore_engine::rules::Policy) -> Self {
        let base = rule_name(path);
        let mut name = base.clone();
        let mut n = 2;
        while policy.rules.iter().any(|r| r.name == name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        Self::new(
            mode,
            Rule {
                name,
                executables: vec![path.to_owned()],
                soft_mib: None,
                hard_mib: None,
                warn: true,
                protected: false,
                disposable: false,
                track_children: false,
                disabled_until: 0,
                actions: Vec::new(),
                scope: None,
                accept_limit_risk: false,
            },
        )
    }
    /// The rule as entered, checked against the policy it would join.
    pub fn build(&self, policy: &nerocore_engine::rules::Policy) -> Result<Rule, String> {
        let mut r = self.rule.clone();
        r.executables = self
            .paths
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(PathBuf::from)
            .collect();
        r.soft_mib = self.soft;
        r.hard_mib = self.hard;
        r.scope = r
            .actions
            .contains(&Action::Enforce)
            .then(|| self.scope.trim().to_owned());
        if !r.actions.contains(&Action::Enforce) {
            r.accept_limit_risk = false;
        }
        r.validate()?;
        let skip = match self.mode {
            RuleMode::Draft(Some(i)) => Some(i),
            _ => None,
        };
        if policy
            .rules
            .iter()
            .enumerate()
            .any(|(i, x)| Some(i) != skip && x.name == r.name)
        {
            return Err("a rule with this name already exists".into());
        }
        Ok(r)
    }
}

/// The title of a dialog.
pub(super) fn title(text: &str) -> Text {
    Text::new(text).size(look::DISPLAY)
}

fn limit(ui: &mut Ui, label: &str, value: &mut Option<u64>) {
    let mut on = value.is_some();
    ui.checkbox(&mut on, label);
    if on {
        let mut n = value.unwrap_or(1024);
        ui.add(
            egui::DragValue::new(&mut n)
                .range(1..=1 << 30)
                .suffix(" MiB")
                .speed(16),
        );
        *value = Some(n);
    } else {
        *value = None;
        ui.label("");
    }
    ui.end_row();
}

impl App {
    fn rule_body(&self, ui: &mut Ui, e: &mut RuleEditor) {
        let p = self.p;
        ui.set_width(ui.available_width() - 10.);
        ui.colored_label(
            p.dim,
            "Rules match executable paths, never process names. A matching rule alone authorizes nothing: \
             the daemon still checks pressure, identity, ownership and protection before any action.",
        );
        egui::Grid::new("rule")
            .num_columns(2)
            .spacing([12., 8.])
            .show(ui, |ui| {
                ui.label("Name");
                ui.add(look::field(p, &mut e.rule.name, "").desired_width(300.));
                ui.end_row();
                ui.label("Executables")
                    .on_hover_text("One absolute path per line. Several paths form a group.");
                ui.add(
                    egui::TextEdit::multiline(&mut e.paths)
                        .margin(egui::Margin::symmetric(10, 7))
                        .desired_width(300.)
                        .desired_rows(2),
                );
                ui.end_row();
                limit(ui, "Soft budget", &mut e.soft);
                limit(ui, "Hard budget", &mut e.hard);
            });
        ui.colored_label(
            p.dim,
            "Budgets are advisory unless you also approve enforcement. Group usage sums resident memory and can over- or under-count shared pages.",
        );
        ui.checkbox(&mut e.rule.warn, "Warn when the budget is reached");
        ui.checkbox(
            &mut e.rule.track_children,
            "Include child processes in the group",
        );
        ui.checkbox(
            &mut e.rule.protected,
            "Protected: never act on this application",
        );
        ui.checkbox(
            &mut e.rule.disposable,
            "Disposable: may be paused or terminated if approved",
        );
        ui.add_enabled_ui(!e.rule.protected, |ui| {
            ui.label(Text::new("Approved recovery steps").strong());
            if !cfg!(target_os="linux"){ui.colored_label(p.dim,"Only cooperative release is available on this platform. Other steps can be removed.");}
            for a in ACTIONS {
                let mut on = e.rule.actions.contains(&a);
                if ui.add_enabled(cfg!(target_os="linux")||a==Action::Release||on,egui::Checkbox::new(&mut on,action_name(a))).changed() {
                    if on {
                        e.rule.actions.push(a);
                    } else {
                        e.rule.actions.retain(|x| *x != a);
                    }
                }
                if on {
                    ui.indent(a as usize, |ui| ui.colored_label(p.yellow, explain(a)));
                }
            }
            if e.rule.actions.contains(&Action::Enforce) {
                ui.horizontal(|ui| {
                    ui.label("Systemd scope");
                    ui.add(look::field(p, &mut e.scope, "nerocore-editor.scope"));
                });
                ui.checkbox(
                    &mut e.rule.accept_limit_risk,
                    "I accept that limits can stall the workload, fail allocations or terminate it",
                );
            }
        });
        if e.rule.protected {
            e.rule.actions.clear();
        }
    }

    fn rule_editor(&mut self, ui: &mut Ui, e: &mut RuleEditor) -> Option<bool> {
        let p = self.p;
        ui.set_width(560f32.min(ui.ctx().content_rect().width() - 80.));
        ui.label(title(match e.mode {
            RuleMode::Draft(Some(_)) => "Edit memory rule",
            _ => "Create memory rule",
        }));
        // The buttons and what is wrong stay in sight in a small window.
        let height = ui.ctx().content_rect().height() - 200.;
        egui::ScrollArea::vertical()
            .id_salt("rule-body")
            .max_height(height)
            .min_scrolled_height(height)
            .show(ui, |ui| self.rule_body(ui, e));
        ui.separator();
        let built = e.build(&self.draft.policy);
        if let Err(msg) = &built {
            ui.colored_label(p.red, msg);
        }
        let needs = !e.rule.actions.is_empty() && e.mode == RuleMode::Add;
        if needs {
            ui.checkbox(
                &mut e.approve,
                "I approve these recovery steps for this application",
            );
        }
        let mut result = None;
        ui.horizontal(|ui| {
            let label = if e.mode == RuleMode::Add {
                "Add rule"
            } else {
                "Apply to draft"
            };
            if ui
                .add_enabled(
                    built.is_ok() && (!needs || e.approve),
                    egui::Button::new(label),
                )
                .clicked()
            {
                result = Some(true);
            }
            if ui.button("Cancel").clicked() {
                result = Some(false);
            }
        });
        if result == Some(true)
            && let Ok(rule) = built
        {
            match e.mode {
                RuleMode::Add => self.operate(Operation::Add {
                    confirmed: !rule.actions.is_empty() && e.approve,
                    rule,
                }),
                RuleMode::Draft(Some(i)) if i < self.draft.policy.rules.len() => {
                    self.draft.policy.rules[i] = rule;
                    self.page = 2;
                }
                RuleMode::Draft(_) => {
                    self.draft.policy.rules.push(rule);
                    self.page = 2;
                }
            }
        }
        result
    }

    pub(super) fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let p = self.p;
        let window = egui::Modal::new(egui::Id::new("dialog")).frame(p.dialog());
        let modal = window.show(ctx, |ui| {
            ui.set_max_width(560.);
            let mut done = None;
            let mut buttons = |ui: &mut Ui, ok: &str, enabled: bool| {
                ui.horizontal(|ui| {
                    if ui.add_enabled(enabled, egui::Button::new(ok)).clicked() {
                        done = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        done = Some(false);
                    }
                });
                done
            };
            match &mut dialog {
                Dialog::Save {
                    changes, config, ..
                } => {
                    let records = config.incidents.enabled && !self.saved.incidents.enabled;
                    let only_records = records && changes.len() == 1;
                    ui.label(title(if only_records {
                            "Turn on incident records"
                        } else {
                            "Confirm safety changes"
                        }));
                    ui.label(if only_records {
                        "This change affects your privacy:"
                    } else if records {
                        "These changes affect your privacy, or make recovery more likely or more disruptive:"
                    } else {
                        "These changes make recovery more likely or more disruptive:"
                    });
                    for c in changes.iter() {
                        ui.colored_label(p.yellow, format!("•  {c}"));
                    }
                    ui.colored_label(
                        p.dim,
                        if only_records {
                            "The records are used only to explain a shortage afterwards, and nothing is sent anywhere. You can turn this off at any time and delete the records."
                        } else if config.guard.enabled {
                            "The daemon validates and applies them. Rule-based recovery still requires a confident shortage, a delivered warning and the grace period. The freeze guard does not: it acts as soon as available memory falls below its threshold."
                        } else {
                            "The daemon validates and applies them. Automatic recovery still requires a confident shortage, a delivered warning and the grace period."
                        },
                    );
                    buttons(ui, "Save changes", true)
                }
                Dialog::Act {
                    target,
                    name,
                    action,
                    understood,
                } => {
                    let terminate = *action == Action::Terminate;
                    ui.label(title(if terminate {
                            "Terminate application"
                        } else {
                            "Request graceful shutdown"
                        }));
                    ui.label(format!(
                        "{name}  ·  PID {}  ·  {}",
                        target.identity.pid,
                        target.executable.display()
                    ));
                    ui.colored_label(if terminate { p.red } else { p.yellow }, explain(*action));
                    ui.colored_label(
                        p.dim,
                        "The daemon rechecks the PID, creation time, executable, owner, protection, an approving rule and current pressure. If anything changed since this dialog opened, nothing is sent.",
                    );
                    let mine: Vec<_> = self
                        .decisions
                        .iter()
                        .filter(|d| d.target == target.identity)
                        .collect();
                    if let Some(d) = mine.last() {
                        ui.separator();
                        ui.label(Text::new("Daemon preview").strong());
                        ui.colored_label(
                            if d.eligible { p.green } else { p.yellow },
                            format!(
                                "{}: {}",
                                if d.eligible { "Permitted" } else { "Not permitted" },
                                d.reason
                            ),
                        );
                    }
                    ui.checkbox(
                        understood,
                        if terminate {
                            "I understand unsaved work will be lost"
                        } else {
                            "I understand the application may lose unsaved work"
                        },
                    );
                    let mut out = None;
                    ui.horizontal(|ui| {
                        if ui.button("Preview").clicked() {
                            let op = Operation::Recover {
                                target: target.clone(),
                                action: Some(*action),
                                preview: true,
                                confirmed: false,
                            };
                            self.operate(op);
                        }
                        let label = if terminate { "Terminate" } else { "Request shutdown" };
                        if ui.add_enabled(*understood, egui::Button::new(label)).clicked() {
                            out = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            out = Some(false);
                        }
                    });
                    out
                }
                Dialog::Rule(e) => {
                    let mut editor = std::mem::replace(
                        e,
                        RuleEditor::for_path(RuleMode::Add, Path::new("/x"), &Default::default()),
                    );
                    let r = self.rule_editor(ui, &mut editor);
                    *e = editor;
                    // The editor already applied a confirmed result.
                    r.map(|_| false)
                }
                Dialog::Unprotect(path) => {
                    ui.label(title("Remove protection"));
                    ui.label(path.display().to_string());
                    ui.colored_label(
                        p.yellow,
                        "Without protection, approved rules for this executable may act on it under pressure.",
                    );
                    buttons(ui, "Remove protection", true)
                }
                Dialog::Resume => {
                    ui.label(title("Resume automation"));
                    ui.colored_label(
                        p.yellow,
                        "Approved recovery steps may run again when pressure warrants it. Global disable and dry run still apply.",
                    );
                    buttons(ui, "Resume", true)
                }
                Dialog::Stop => {
                    ui.label(title("Stop monitoring"));
                    ui.colored_label(
                        p.yellow,
                        "The daemon stops sampling, warnings and recovery, and disconnects every client until it is started again.",
                    );
                    buttons(ui, "Stop monitoring", true)
                }
                Dialog::Restart => {
                    ui.label(title("Restart monitoring"));
                    ui.label("Monitoring stops for a few seconds. Settings and history are kept.");
                    buttons(ui, "Restart now", true)
                }
                Dialog::Leave(_) => {
                    ui.label(title("Close without saving?"));
                    ui.label("You changed settings and did not save them. If you close the window now, these changes are lost.");
                    let mut out = None;
                    ui.horizontal(|ui| {
                        if ui.button("Go back").clicked() {
                            out = Some(false);
                        }
                        if ui.button("Close without saving").clicked() {
                            out = Some(true);
                        }
                    });
                    if out == Some(true) {
                        self.leaving = true;
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    out
                }
                Dialog::Report(text) => {
                    ui.label(title("Diagnostics for a bug report"));
                    ui.label("This is the whole text. Read it before you copy it. Nothing is sent anywhere.");
                    let height = (ui.ctx().content_rect().height() - 230.).max(120.);
                    egui::Frame::new().fill(p.bg).inner_margin(10).show(ui, |ui| {
                        // Nothing of the text may be out of sight without a sign.
                        ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                        let area = egui::ScrollArea::vertical()
                            .max_height(height)
                            .min_scrolled_height(height);
                        area.show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(egui::Label::new(text.as_str()).selectable(true));
                        });
                    });
                    let mut out = None;
                    ui.horizontal(|ui| {
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(text.clone());
                            self.notify("Diagnostics copied. Paste them into your bug report.", false);
                            out = Some(false);
                        }
                        if ui.button("Close").clicked() {
                            out = Some(false);
                        }
                    });
                    out
                }
                Dialog::Reset => {
                    ui.label(title("Reset to defaults"));
                    ui.label(
                        "Load safe defaults into the editor: monitoring only, dry run, no rules and no protected paths. Review, then save to apply.",
                    );
                    buttons(ui, "Load defaults", true)
                }
            }
        });
        let close = modal.should_close();
        match modal.inner {
            Some(true) => self.confirm(dialog),
            None if !close => self.dialog = Some(dialog),
            // Go back to what was open before.
            _ => {
                if let Dialog::Leave(Some(under)) = dialog {
                    self.dialog = Some(*under);
                }
            }
        }
    }

    /// Carry out a confirmed dialog exactly as it was shown.
    pub(super) fn confirm(&mut self, dialog: Dialog) {
        match dialog {
            Dialog::Save { config, base, .. } => self.save(config, base, true),
            Dialog::Act { target, action, .. } => self.operate(Operation::Recover {
                target,
                action: Some(action),
                preview: false,
                confirmed: true,
            }),
            Dialog::Unprotect(path) => self.operate(Operation::Protect {
                path,
                protected: false,
                confirmed: true,
            }),
            Dialog::Resume => self.operate(Operation::Pause {
                paused: false,
                confirmed: true,
            }),
            Dialog::Stop => self.act(Job::Stop),
            Dialog::Restart => self.begin(Job::Restart),
            Dialog::Reset => {
                self.draft = Config::default();
                self.notify("Defaults loaded into the editor. Save to apply.", false);
            }
            Dialog::Rule(_) | Dialog::Report(_) | Dialog::Leave(_) => {}
        }
    }
}
