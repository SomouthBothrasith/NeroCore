//! Edits of the settings that the daemon does not have yet. They stay in the
//! window while the user looks at other pages, so every page shows them.
use super::*;
use dialogs::Dialog;

impl App {
    fn unsaved(&self) -> bool {
        self.draft != self.saved
    }

    /// Why the edits cannot be saved now.
    fn unsavable(&self) -> Option<String> {
        if let Err(e) = self.draft.validate() {
            Some(format!("Not valid: {e}"))
        } else if self.draft_base != self.saved.fingerprint() {
            Some("The settings were changed elsewhere. Discard your changes to load them.".into())
        } else if !self.online() {
            Some("Start monitoring to save them.".into())
        } else {
            None
        }
    }

    /// Always in sight below the page, so that it moves no control under the
    /// pointer when it appears.
    pub(super) fn unsaved_bar(&mut self, ctx: &egui::Context) {
        if !self.unsaved() {
            return;
        }
        let p = self.p;
        let problem = self.unsavable();
        let frame = egui::Frame::new().fill(p.card).inner_margin(12);
        let panel = egui::TopBottomPanel::bottom("unsaved").show_separator_line(false);
        let shown = panel.frame(frame).show(ctx, |ui| {
            // The height of a button, so that the text is level with them.
            ui.spacing_mut().interact_size.y = 28.;
            ui.horizontal_wrapped(|ui| {
                let text = format!("{}  Your changes are not saved yet.", icon::WARNING);
                ui.label(Text::new(text).size(15.).strong().color(p.yellow));
                let save = egui::Button::new(Text::new("Save changes").strong().color(p.on_accent));
                if ui
                    .add_enabled(problem.is_none(), save.fill(p.accent))
                    .clicked()
                {
                    self.submit(self.draft.clone());
                }
                if ui.button("Discard").clicked() {
                    self.discard();
                }
            });
            if let Some(problem) = problem {
                ui.colored_label(p.red, problem);
            }
        });
        let edge = shown.response.rect;
        ctx.layer_painter(egui::LayerId::background()).hline(
            edge.x_range(),
            edge.top() + 1.,
            (2., p.yellow),
        );
    }

    fn discard(&mut self) {
        self.draft = self.saved.clone();
        self.draft_base = self.saved.fingerprint();
        self.light = self.saved.ui.theme == Theme::Light;
        self.banner.clear();
        self.outdated = None;
    }

    /// Closing the window would lose the edits, so ask first. The window then
    /// closes by itself if they are saved in the meantime.
    pub(super) fn ask_before_closing(&mut self, ctx: &egui::Context) {
        if matches!(self.dialog, Some(Dialog::Leave(_))) && !self.unsaved() {
            self.dialog = None;
            return ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.leaving || !self.unsaved() || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        self.dialog = match self.dialog.take() {
            Some(Dialog::Leave(under)) => Some(Dialog::Leave(under)),
            under => Some(Dialog::Leave(under.map(Box::new))),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::tests::{check_glyphs, click, frame, harness, loaded, painted, place};

    const SIZES: [[f32; 2]; 2] = [[640., 480.], [1120., 764.]];
    const BAR: &str = "Your changes are not saved yet.";

    fn window() -> (App, mpsc::SyncSender<Message>, Receiver<Job>, egui::Context) {
        let (mut app, tx, jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        loaded(&tx, 10);
        frame(&ctx, &mut app, SIZES[0], vec![]);
        (app, tx, jobs, ctx)
    }

    #[test]
    fn unsaved_changes_are_in_sight_on_every_page_without_scrolling() {
        for size in SIZES {
            let (mut app, _tx, jobs, ctx) = window();
            app.page = 4;
            frame(&ctx, &mut app, size, vec![]);
            let before = frame(&ctx, &mut app, size, vec![]);
            assert!(!painted(&before).contains(BAR));
            click(&ctx, &mut app, &before, size, "Launch at login");
            assert!(app.draft.ui.launch_at_login);
            for page in 0..5 {
                app.page = page;
                frame(&ctx, &mut app, size, vec![]);
                let out = frame(&ctx, &mut app, size, vec![]);
                check_glyphs(&ctx, &painted(&out));
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size.into());
                for label in [BAR, "Save changes", "Discard"] {
                    let at = place(&out, label);
                    assert!(screen.contains_rect(at), "{label} on page {page}: {at}");
                }
            }
            app.page = 4;
            frame(&ctx, &mut app, size, vec![]);
            let out = frame(&ctx, &mut app, size, vec![]);
            // A second click must not land on another switch.
            let switch = |out: &egui::FullOutput| place(out, "Launch at login");
            assert_eq!(switch(&out), switch(&before));
            while jobs.try_recv().is_ok() {}
            click(&ctx, &mut app, &out, size, "Save changes");
            let sent = jobs.try_iter().find_map(|j| match j {
                Job::Action(Operation::Update { config, .. }) => Some(config),
                _ => None,
            });
            assert_eq!(sent.map(|c| *c), Some(app.draft.clone()));
            click(&ctx, &mut app, &out, size, "Discard");
            assert_eq!(app.draft, app.saved);
            let out = frame(&ctx, &mut app, size, vec![]);
            assert!(!painted(&out).contains(BAR));
        }
    }

    #[test]
    fn the_bar_says_why_saving_is_not_possible() {
        let (mut app, tx, jobs, ctx) = window();
        while jobs.try_recv().is_ok() {}
        let text = |app: &mut App| {
            frame(&ctx, app, SIZES[0], vec![]);
            let out = frame(&ctx, app, SIZES[0], vec![]);
            click(&ctx, app, &out, SIZES[0], "Save changes");
            let sent = jobs.try_iter().any(|j| matches!(j, Job::Action(_)));
            assert!(!sent);
            painted(&out)
        };
        app.draft.pressure.high_percent = 10;
        assert!(text(&mut app).contains("Not valid: "));
        app.draft = app.saved.clone();
        app.draft.history.retention_days = 9;
        tx.send(Message::Offline("Daemon unavailable.".into()))
            .unwrap();
        assert!(text(&mut app).contains("Start monitoring to save"));
        app.draft_base ^= 1;
        assert!(text(&mut app).contains("changed elsewhere"));
    }

    /// Draw a frame in which the user closes the window. Returns whether it
    /// closes.
    fn close(ctx: &egui::Context, app: &mut App) -> bool {
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SIZES[0].into())),
            max_texture_side: Some(ATLAS_SIDE),
            ..Default::default()
        };
        let root = input.viewports.entry(egui::ViewportId::ROOT).or_default();
        root.events.push(egui::ViewportEvent::Close);
        !commands(&ctx.run(input, |ctx| app.draw(ctx)))
            .contains(&egui::ViewportCommand::CancelClose)
    }

    fn commands(out: &egui::FullOutput) -> &[egui::ViewportCommand] {
        &out.viewport_output[&egui::ViewportId::ROOT].commands
    }

    #[test]
    fn closing_the_window_asks_before_it_loses_changes() {
        let (mut app, _tx, _jobs, ctx) = window();
        let size = SIZES[0];
        assert!(close(&ctx, &mut app), "nothing to lose");
        app.draft.history.retention_days = 9;
        app.dialog = Some(Dialog::Stop);
        assert!(!close(&ctx, &mut app));
        assert!(!close(&ctx, &mut app), "asked again");
        let out = frame(&ctx, &mut app, size, vec![]);
        assert!(painted(&out).contains("Close without saving?"));
        click(&ctx, &mut app, &out, size, "Go back");
        // What was open before is still there, and so are the edits.
        assert!(matches!(app.dialog, Some(Dialog::Stop)));
        assert_eq!(app.draft.history.retention_days, 9);

        assert!(!close(&ctx, &mut app));
        let out = frame(&ctx, &mut app, size, vec![]);
        click(&ctx, &mut app, &out, size, "Close without saving");
        assert!(app.leaving && close(&ctx, &mut app));

        // Saved while the question is open.
        app.leaving = false;
        assert!(!close(&ctx, &mut app));
        app.saved = app.draft.clone();
        let out = frame(&ctx, &mut app, size, vec![]);
        assert!(commands(&out).contains(&egui::ViewportCommand::Close));
        assert!(app.dialog.is_none());
    }
}
