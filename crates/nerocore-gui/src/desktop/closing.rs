//! "Can NeroCore close anything right now?": the answer at the top of the
//! Automation page, in the title row of every page and during a shortage. It
//! follows the saved settings and what the daemon reports, never edits that
//! are not saved yet.
use super::*;
use dialogs::{Dialog, action_name};
use nerocore_engine::{metrics::Metric, rules::Action};
use nerocore_ipc::GuardStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Monitoring does not answer.
    Unknown,
    Off,
    Paused,
    /// Only dry runs.
    Trial,
    /// It is on, but nothing can come of it here.
    Idle,
    /// It can act on apps, but closes none.
    Acts,
    Closes,
}

#[derive(Debug)]
pub struct Closing {
    state: State,
    /// What it can do and when, or why it cannot.
    details: Vec<String>,
}

fn closing(c: &Config, guard: Option<&GuardStatus>, total: Option<u64>, now: u64) -> Closing {
    let (a, g) = (&c.automation, &c.guard);
    let Some(guard) = guard else {
        return Closing {
            state: State::Unknown,
            details: vec!["Monitoring does not answer. While it does not run, NeroCore does nothing to your apps.".into()],
        };
    };
    if !a.enabled && !g.enabled {
        return Closing {
            state: State::Off,
            details: vec!["It only watches and warns. This is the case until you turn on the freeze guard or automatic recovery on this page.".into()],
        };
    }
    if a.paused {
        return Closing {
            state: State::Paused,
            details: vec!["Automation is paused. This also stops the freeze guard.".into()],
        };
    }
    let (mut can, mut cannot) = (Vec::new(), Vec::new());
    let mut closes = false;
    if g.enabled && g.dry_run {
        cannot.push(
            "The freeze guard is in dry run. It only writes down what it would do.".to_owned(),
        );
    } else if let Some(why) = guard.unavailable.as_ref().filter(|_| g.enabled) {
        let why = why.trim_end_matches('.');
        cannot.push(if guard.idle {
            format!("The freeze guard is on, but it has nothing to close now. {why}. This can change when you open an app.")
        } else {
            format!("The freeze guard is on, but it does not work here: {why}.")
        });
    } else if g.enabled {
        let limits = total.filter(|_| g.validate_percentages());
        let below = limits.map(|t| g.thresholds(t)).map_or_else(
            || "memory is nearly exhausted".into(),
            |(close, kill)| {
                format!(
                    "less than {} is available, and kill it below {}",
                    size(Some(close)),
                    size(Some(kill))
                )
            },
        );
        let swap = if g.swap_percent < 100 {
            " It waits until swap is nearly full too."
        } else {
            ""
        };
        closes = true;
        can.push(format!(
            "The freeze guard can close your largest app without asking when {below}.{swap} Unsaved work in that app is lost."
        ));
    }
    if a.enabled && a.dry_run {
        cannot.push(
            "Automatic recovery is in dry run. It only writes down what it would do.".to_owned(),
        );
    } else if a.enabled {
        let mut any = false;
        for r in &c.policy.rules {
            // What the daemon does by itself. It sets a limit only on request.
            let usable = |x: &&Action| match x {
                Action::Release | Action::Close => true,
                Action::Pause => r.disposable,
                Action::Terminate => r.disposable && a.allow_termination,
                Action::Enforce => false,
            };
            let steps: Vec<_> = r.actions.iter().filter(usable).collect();
            if r.protected || r.disabled_until > now || steps.is_empty() {
                continue;
            }
            any = true;
            closes |= steps
                .iter()
                .any(|x| matches!(x, Action::Close | Action::Terminate));
            let steps: Vec<_> = steps.iter().map(|x| action_name(**x)).collect();
            let budget = if r.soft_mib.or(r.hard_mib).is_some() {
                " and its budget is reached"
            } else {
                ""
            };
            can.push(format!(
                "The rule {} allows these steps when memory runs low{budget}: {}.",
                r.name,
                steps.join(", ")
            ));
        }
        if !any {
            cannot
                .push("Automatic recovery is on, but no rule allows it to do anything.".to_owned());
        }
    }
    let state = match () {
        () if closes => State::Closes,
        () if !can.is_empty() => State::Acts,
        () if (a.enabled && !a.dry_run) || (g.enabled && !g.dry_run) => State::Idle,
        () => State::Trial,
    };
    can.extend(cannot);
    Closing {
        state,
        details: can,
    }
}

impl Closing {
    /// The answer in one sentence.
    pub fn sentence(&self) -> &'static str {
        match self.state {
            State::Unknown => "It is not known whether NeroCore can close apps.",
            State::Off => "NeroCore closes no app by itself.",
            State::Paused => "NeroCore closes no app now. It is paused.",
            State::Trial => "NeroCore closes no app. It only tries out what it would do.",
            State::Idle => "NeroCore closes no app right now.",
            State::Acts => "NeroCore can act on apps by itself, but closes none.",
            State::Closes => "NeroCore can close apps by itself.",
        }
    }

    /// The same in a few words, for the title row.
    fn short(&self) -> &'static str {
        match self.state {
            State::Unknown => "Status unknown",
            State::Off => "Closes no apps",
            State::Idle => "Closes no apps now",
            State::Paused => "Paused, closes no apps",
            State::Trial => "Dry run, closes no apps",
            State::Acts => "Can act on apps",
            State::Closes => "Can close apps",
        }
    }

    fn acts(&self) -> bool {
        matches!(self.state, State::Acts | State::Closes)
    }

    /// A lock that is closed while NeroCore is held back.
    fn sign(&self) -> &'static str {
        match self.state {
            State::Unknown => icon::QUESTION,
            State::Acts | State::Closes => icon::LOCK_SIMPLE_OPEN,
            _ => icon::LOCK_SIMPLE,
        }
    }
}

impl App {
    pub(super) fn closing_now(&self) -> Closing {
        let status = self.status.as_ref().filter(|_| self.online());
        let total = status
            .and_then(|s| s.latest)
            .and_then(|s| match s.data.physical_total_bytes {
                Metric::Value(n) => Some(n),
                Metric::Missing(_) => None,
            });
        closing(&self.saved, status.map(|s| &s.guard), total, wall())
    }

    /// The short answer in the title row. It leads to the Automation page.
    pub(super) fn closing_sign(&mut self, ui: &mut Ui, compact: bool) {
        let p = self.p;
        let c = self.closing_now();
        let color = if c.acts() { p.yellow } else { p.dim };
        let text = if compact {
            Text::new(c.sign()).size(look::TITLE)
        } else {
            Text::new(format!("{}  {}", c.sign(), c.short()))
        };
        let button = egui::Button::new(text.color(color))
            .frame(false)
            .min_size(Vec2::splat(look::TARGET));
        let tip = format!("{} See the Automation page.", c.sentence());
        if ui.add(button).on_hover_text(tip).clicked() {
            self.page = 2;
        }
    }

    /// Programs that run now, to protect one without typing its path. This
    /// only edits the draft, like the field for the path.
    pub(super) fn choose_protected(&mut self, ui: &mut Ui) {
        const MOST: usize = 40;
        let policy = &mut self.draft.policy;
        let mut all: Vec<(u64, String, PathBuf)> = Vec::new();
        for row in self.scan.iter().flat_map(|s| &s.rows) {
            let row = &row.data;
            let Metric::Value(exe) = &row.executable else {
                continue;
            };
            let path = nerocore_engine::rules::installed_path(exe);
            if policy.protected_path(path) || !nerocore_engine::rules::valid_path(path) {
                continue;
            }
            let bytes = val(row.resident_bytes).unwrap_or(0);
            match all.iter_mut().find(|(_, _, p)| p == path) {
                Some(found) => found.0 += bytes,
                None => all.push((bytes, processes::name(row), path.to_owned())),
            }
        }
        all.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut chosen = None;
        ui.add_enabled_ui(!all.is_empty(), |ui| {
            egui::ComboBox::from_id_salt("protect")
                .width(330.)
                .selected_text("Protect an app that runs now…")
                .show_ui(ui, |ui| {
                    for (_, name, path) in all.iter().take(MOST) {
                        let label =
                            format!("{}  ·  {}", processes::shorten(name, 28), path.display());
                        if ui.selectable_label(false, label).clicked() {
                            chosen = Some(path.clone());
                        }
                    }
                });
        });
        policy.protected.extend(chosen);
    }

    /// The answer beside the Automation page.
    pub(super) fn closing_panel(&mut self, ctx: &egui::Context) {
        let p = self.p;
        let width = (ctx.content_rect().width() * 0.36).clamp(350., 520.);
        look::panel(ctx, p, true, "closing", width, |ui| {
            ui.add_space(12.);
            self.closing_words(ui, true);
        });
    }

    /// The same above the page, where there is no room beside it.
    pub(super) fn closing_card(&mut self, ui: &mut Ui) {
        if look::compact(ui.ctx()) {
            self.closing_words(ui, false);
            ui.add_space(26.);
        }
    }

    fn closing_words(&mut self, ui: &mut Ui, large: bool) {
        let p = self.p;
        let online = self.online();
        let paused = self.saved.automation.paused;
        let c = self.closing_now();
        let color = if c.acts() { p.yellow } else { p.text };
        let sentence = |size| egui::Label::new(Text::new(c.sentence()).size(size)).wrap();
        ui.spacing_mut().item_spacing.y = 10.;
        if large {
            ui.label(Text::new(c.sign()).size(look::LOUD).color(color));
            ui.add(sentence(look::ANSWER));
        } else {
            ui.horizontal_top(|ui| {
                ui.label(Text::new(c.sign()).size(look::DISPLAY).color(color));
                ui.add(sentence(look::DISPLAY));
            });
        }
        ui.add_space(4.);
        for text in &c.details {
            ui.add(egui::Label::new(Text::new(text)).wrap());
        }
        if c.acts() {
            let text = "Protected apps, system processes and NeroCore itself are never acted on.";
            ui.colored_label(p.dim, text);
        }
        if self.draft != self.saved {
            ui.colored_label(
                p.yellow,
                "This is about your saved settings, not about changes that you have not saved.",
            );
        }
        ui.add_space(6.);
        let tall = Vec2::new(0., 42.);
        if paused {
            let resume = egui::Button::new("Resume automation…").min_size(tall);
            if ui.add_enabled(online, resume).clicked() {
                self.dialog = Some(Dialog::Resume);
            }
        } else {
            let pause = if c.acts() {
                look::primary(p, "Pause automation")
            } else {
                egui::Button::new("Pause automation")
            };
            if ui.add_enabled(online, pause.min_size(tall)).clicked() {
                self.operate(Operation::Pause {
                    paused: true,
                    confirmed: false,
                });
            }
        }
        ui.label(
            Text::new("Pausing stops automatic and manual recovery and the freeze guard immediately. Measuring, warnings and history continue. Existing memory limits stay in place.")
                .small()
                .color(p.dim),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::tests::{click, frame, harness, loaded, painted};

    fn rule(text: &str) -> nerocore_engine::rules::Rule {
        processes::tests::toml_rule(&format!("name='web'\nexecutables=['/usr/bin/web']\n{text}"))
    }

    #[test]
    fn it_says_what_can_be_closed_and_only_when_it_is_true() {
        let state = |change: &dyn Fn(&mut Config, &mut GuardStatus)| {
            let (mut c, mut g) = (Config::default(), GuardStatus::default());
            change(&mut c, &mut g);
            closing(&c, Some(&g), Some(16 << 30), 0)
        };
        assert_eq!(state(&|_, _| ()).state, State::Off);
        let guard = state(&|c, _| {
            c.guard.enabled = true;
            c.guard.dry_run = false;
        });
        assert_eq!(guard.state, State::Closes);
        assert!(guard.details[0].contains("655.4 MiB") && guard.details[0].contains("is lost"));

        let case = |dry: bool, paused: bool, broken: bool| {
            state(&|c, g| {
                c.guard.enabled = true;
                c.guard.dry_run = dry;
                c.automation.paused = paused;
                g.unavailable = broken.then(|| "no scopes".into());
            })
        };
        assert_eq!(case(true, false, false).state, State::Trial);
        assert_eq!(case(false, true, false).state, State::Paused);
        let broken = case(false, false, true);
        assert_eq!(broken.state, State::Idle);
        assert!(broken.details[0].contains("no scopes"));
        // It works here, but no app runs that it could end.
        let idle = state(&|c, g| {
            c.guard.enabled = true;
            c.guard.dry_run = false;
            g.unavailable = Some("No app is open.".into());
            g.idle = true;
        });
        assert_eq!(idle.state, State::Idle);
        assert!(idle.details[0].contains("nothing to close now. No app is open. This can change"));

        let recovery = |text: &str, terminate: bool| {
            state(&|c, _| {
                c.automation.enabled = true;
                c.automation.dry_run = false;
                c.automation.allow_termination = terminate;
                c.policy.rules.push(rule(text));
            })
        };
        assert_eq!(recovery("soft_mib=9", false).state, State::Idle);
        assert_eq!(recovery("actions=['release']", false).state, State::Acts);
        let close = recovery("actions=['close']", false);
        assert_eq!(close.state, State::Closes);
        assert!(close.details[0].contains("web") && close.details[0].contains("Graceful close"));
        let kill = "disposable=true\nactions=['terminate']";
        assert_eq!(recovery(kill, false).state, State::Idle);
        assert_eq!(recovery(kill, true).state, State::Closes);
        assert_eq!(recovery("protected=true", true).state, State::Idle);
        let limit =
            "hard_mib=64\nactions=['enforce']\nscope='nerocore-web.scope'\naccept_limit_risk=true";
        assert_eq!(recovery(limit, true).state, State::Idle);

        let c = Config::default();
        assert_eq!(closing(&c, None, None, 0).state, State::Unknown);
    }

    #[test]
    fn a_state_that_can_close_apps_never_sounds_harmless() {
        for state in [State::Unknown, State::Acts, State::Closes] {
            let c = Closing {
                state,
                details: Vec::new(),
            };
            assert!(!c.sentence().contains("closes no app"));
            assert!(!c.short().contains("no apps"));
        }
    }

    const SIZE: [f32; 2] = [1120., 2400.];

    fn window() -> (App, mpsc::SyncSender<Message>, Receiver<Job>, egui::Context) {
        let (mut app, tx, jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        loaded(&tx, 60);
        frame(&ctx, &mut app, SIZE, vec![]);
        while jobs.try_recv().is_ok() {}
        (app, tx, jobs, ctx)
    }

    fn press(ctx: &egui::Context, app: &mut App, label: &str) {
        frame(ctx, app, SIZE, vec![]);
        let out = frame(ctx, app, SIZE, vec![]);
        click(ctx, app, &out, SIZE, label);
    }

    #[test]
    fn the_lock_on_every_page_leads_to_the_answer_and_one_click_stops_it() {
        let (mut app, _tx, jobs, ctx) = window();
        app.saved.guard.enabled = true;
        app.saved.guard.dry_run = false;
        app.draft = app.saved.clone();
        app.draft_base = app.saved.fingerprint();
        let label = format!("{}  Can close apps", icon::LOCK_SIMPLE_OPEN);
        press(&ctx, &mut app, &label);
        assert_eq!(app.page, 2);
        let text = painted(&frame(&ctx, &mut app, SIZE, vec![]));
        assert!(
            text.contains("NeroCore can close apps by itself."),
            "{text}"
        );
        while jobs.try_recv().is_ok() {}
        press(&ctx, &mut app, "Pause automation");
        let paused = |j: Job| matches!(j, Job::Action(Operation::Pause { paused: true, .. }));
        assert!(jobs.try_iter().any(paused));
        // Starting again is a question first.
        app.saved.automation.paused = true;
        press(&ctx, &mut app, "Resume automation…");
        assert!(matches!(app.dialog, Some(Dialog::Resume)));
        assert!(!jobs.try_iter().any(|j| matches!(j, Job::Action(_))));
    }

    #[test]
    fn a_running_app_can_be_protected_without_its_path() {
        let (mut app, _tx, jobs, ctx) = window();
        app.page = 2;
        // The fixture's Unix paths are not absolute on Windows, and such a path
        // cannot be protected.
        let drive = if cfg!(windows) { "C:" } else { "" };
        for row in &mut app.scan.as_mut().unwrap().rows {
            if let Metric::Value(exe) = &mut row.data.executable {
                *exe = format!("{drive}{}", exe.display()).into();
            }
        }
        press(&ctx, &mut app, "Protect an app that runs now…");
        let path = PathBuf::from(format!("{drive}/usr/bin/app3"));
        press(&ctx, &mut app, &format!("app3  ·  {}", path.display()));
        // Like every edit on this page, it waits for "Save changes".
        assert_eq!(app.draft.policy.protected, [path]);
        assert!(app.saved.policy.protected.is_empty());
        assert!(!jobs.try_iter().any(|j| matches!(j, Job::Action(_))));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_says_before_the_question_why_closing_is_refused() {
        let (mut app, _tx, _jobs, ctx) = window();
        app.page = 1;
        let rows = &app.scan.as_ref().unwrap().rows;
        app.procs.selected = rows[1].data.identity().ok();
        let text = |app: &mut App| {
            frame(&ctx, app, SIZE, vec![]);
            painted(&frame(&ctx, app, SIZE, vec![]))
        };
        const REFUSES: &str = "NeroCore refuses to close it";
        assert!(text(&mut app).contains("while automatic recovery is off"));
        app.saved.automation.enabled = true;
        app.saved.automation.dry_run = false;
        assert!(text(&mut app).contains("until a rule allows it"));
        app.saved.policy.rules.push(processes::tests::toml_rule(
            "name='app1'\nexecutables=['/usr/bin/app1']\nactions=['close']",
        ));
        assert!(!text(&mut app).contains(REFUSES));
        app.saved.automation.paused = true;
        assert!(text(&mut app).contains(REFUSES));
        // The question comes in every case.
        assert!(text(&mut app).contains("Terminate…"));
    }
}
