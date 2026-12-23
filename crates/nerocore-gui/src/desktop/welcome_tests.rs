use super::*;
use crate::desktop::tests::{
    check_glyphs, click, frame, harness, idle, key, loaded, painted, status,
};

const SIZE: [f32; 2] = [1120., 764.];

fn paths(root: &Path) -> Paths {
    Paths {
        config: root.join("config/config.toml"),
        logs: root.join("state/logs"),
        history: root.join("state/history"),
        incidents: root.join("state/incidents"),
        runtime: root.join("run"),
    }
}

struct Window {
    ctx: egui::Context,
    app: App,
    tx: std::sync::mpsc::SyncSender<Message>,
    jobs: Receiver<Job>,
    paths: Paths,
    _dir: tempfile::TempDir,
}

impl Window {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        let (mut app, tx, jobs) = harness();
        app.welcome = Some(View::new(seen_file(&paths)));
        let ctx = egui::Context::default();
        style(&ctx);
        Self {
            ctx,
            app,
            tx,
            jobs,
            paths,
            _dir: dir,
        }
    }
    fn offline() -> Self {
        let mut w = Self::new();
        let text = w.text();
        assert!(text.contains("Looking for monitoring"), "{text}");
        assert!(!text.contains("Start monitoring\n"), "not known yet");
        w.tx.send(Message::Offline("Daemon unavailable.".into()))
            .unwrap();
        w
    }
    fn text(&mut self) -> String {
        frame(&self.ctx, &mut self.app, SIZE, vec![]);
        painted(&frame(&self.ctx, &mut self.app, SIZE, vec![]))
    }
    fn press(&mut self, label: &str) {
        frame(&self.ctx, &mut self.app, SIZE, vec![]);
        let out = frame(&self.ctx, &mut self.app, SIZE, vec![]);
        click(&self.ctx, &mut self.app, &out, SIZE, label);
    }
    /// Settings that the window sent, with whether they were confirmed.
    fn sent(&self) -> Vec<(Config, bool)> {
        let jobs = self.jobs.try_iter().filter_map(|j| match j {
            Job::Action(Operation::Update {
                config, confirmed, ..
            }) => Some((*config, confirmed)),
            Job::Action(_) | Job::Start | Job::Stop | Job::Restart => panic!("another request"),
            _ => None,
        });
        jobs.collect()
    }
    fn seen(&self) -> bool {
        !wanted(&self.paths)
    }
}

const LOGIN: &str = "Start NeroCore when I log in";
const RECORD: &str = "Record what happens when memory runs out";

#[test]
fn only_a_new_user_sees_the_screen_and_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    assert!(wanted(&paths));
    // Monitoring that was started in the terminal first.
    std::fs::create_dir_all(&paths.history).unwrap();
    assert!(wanted(&paths));
    remember(&seen_file(&paths)).unwrap();
    assert!(!wanted(&paths));
    // Somebody who chose settings with an older version.
    std::fs::remove_file(seen_file(&paths)).unwrap();
    std::fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
    std::fs::write(&paths.config, "damaged").unwrap();
    assert!(!wanted(&paths));
}

#[test]
fn it_explains_nerocore_and_can_be_skipped_without_a_daemon() {
    for escape in [false, true] {
        let mut w = Window::offline();
        let text = w.text();
        for want in [
            "Welcome to NeroCore",
            "NeroCore does not close your apps by itself.",
            "Nothing is sent anywhere",
            "names of your largest apps",
            "Monitoring is not running yet.",
            LOGIN,
            RECORD,
        ] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        for never in ["freeze guard", "recovery", "Dashboard"] {
            assert!(!text.contains(never), "{never:?} in:\n{text}");
        }
        // Without the daemon, nothing can be saved.
        w.press(RECORD);
        assert_eq!(w.app.welcome.as_ref().unwrap().record, None);
        assert!(!w.seen());
        if escape {
            let events = vec![key(egui::Key::Escape, egui::Modifiers::NONE)];
            frame(&w.ctx, &mut w.app, SIZE, events);
        } else {
            w.press("Skip");
        }
        assert!(w.app.welcome.is_none() && w.seen());
        assert!(w.sent().is_empty());
        assert!(w.text().contains("Dashboard"));
        // The settings file would be refused by 0.2.0 if this were in it.
        assert!(!w.paths.config.exists());
    }
}

#[test]
fn monitoring_can_be_started_here() {
    let mut w = Window::offline();
    w.press("Start monitoring");
    assert!(matches!(w.jobs.try_recv(), Ok(Job::Start)));
    let text = w.text();
    assert!(text.contains("Starting monitoring…") && !text.contains("not running yet"));
    loaded(&w.tx, 5);
    assert!(w.text().contains("Monitoring is running."));
    w.press("Start using NeroCore");
    assert!(w.app.welcome.is_none() && w.seen() && w.sent().is_empty());
}

#[test]
fn recording_is_confirmed_and_nothing_else_is_turned_on() {
    let mut w = Window::new();
    loaded(&w.tx, 5);
    w.press(LOGIN);
    w.press(RECORD);
    assert!(w.sent().is_empty(), "nothing before the last button");
    w.press("Start using NeroCore");
    let text = w.text();
    assert!(text.contains("This change affects your privacy"), "{text}");
    assert!(w.sent().is_empty(), "nothing before confirmation");
    w.press("Cancel");
    assert!(w.app.welcome.is_some() && !w.seen());

    w.press("Start using NeroCore");
    w.press("Save changes");
    let mut want = Config::default();
    want.ui.launch_at_login = true;
    want.incidents.enabled = true;
    assert_eq!(w.sent(), [(want.clone(), true)]);
    assert!(!want.automation.enabled && !want.guard.enabled);
    // It stays until the daemon has saved them, and shows a problem.
    w.tx.send(Message::Result(Err("the disk is full".into())))
        .unwrap();
    assert!(w.text().contains("the disk is full"));
    assert!(!w.seen());
    // As from another client: a result would write the login entry of the
    // user who runs this test.
    w.tx.send(Message::Config(Box::new(want))).unwrap();
    w.text();
    assert!(w.app.welcome.is_none() && w.seen());
}

#[test]
fn start_at_login_alone_needs_no_question() {
    let mut w = Window::new();
    loaded(&w.tx, 5);
    w.press(LOGIN);
    w.press("Start using NeroCore");
    let mut want = Config::default();
    want.ui.launch_at_login = true;
    assert_eq!(w.sent(), [(want, false)]);
}

#[test]
fn a_window_that_nobody_used_was_not_seen() {
    let mut w = Window::new();
    w.text();
    w.app.close_welcome();
    assert!(!w.seen());
    let mut w = Window::new();
    let at = egui::Event::PointerMoved(egui::pos2(9., 9.));
    frame(&w.ctx, &mut w.app, SIZE, vec![at]);
    w.app.close_welcome();
    assert!(w.seen());
}

#[test]
fn it_does_not_deny_closing_that_the_user_allowed() {
    let mut w = Window::new();
    w.tx.send(Message::Sample(Box::new(status(1, 1)))).unwrap();
    w.app.saved.guard.enabled = true;
    let text = w.text();
    assert!(text.contains("You allowed NeroCore to close apps"));
    assert!(!text.contains("does not close"));
}

#[test]
fn it_fits_small_and_large_windows_and_rests() {
    for (size, light) in [([640., 480.], true), (SIZE, false), ([2560., 1400.], false)] {
        let mut w = Window::new();
        w.app.light = light;
        loaded(&w.tx, 5);
        for _ in 0..30 {
            frame(&w.ctx, &mut w.app, size, vec![]);
        }
        let out = frame(&w.ctx, &mut w.app, size, vec![]);
        check_glyphs(&w.ctx, &painted(&out));
        assert!(idle(&out));
        let skip = out.shapes.iter().find_map(|s| match &s.shape {
            egui::epaint::Shape::Text(t) if t.galley.job.text == "Skip" => {
                Some(t.visual_bounding_rect().intersect(s.clip_rect))
            }
            _ => None,
        });
        assert!(skip.unwrap().height() > 5., "always in sight");
        for s in &out.shapes {
            if let egui::epaint::Shape::Text(t) = &s.shape {
                let at = t.visual_bounding_rect();
                assert!(at.left() >= 0. && at.right() <= size[0], "{at:?}");
            }
        }
    }
}

#[test]
fn diagnostics_are_shown_before_they_are_copied() {
    const REPORT: &str = "NeroCore: version 9\nSystem: test";
    let copied = |out: &egui::FullOutput| {
        let commands = out.platform_output.commands.iter();
        let text = commands.filter_map(|c| match c {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        });
        text.collect::<Vec<_>>()
    };
    let mut w = Window::new();
    w.app.welcome = None;
    w.app.page = 4;
    w.app.prefs.tab = 5;
    // The real one asks the daemon of the user who runs this test.
    w.app.prefs.collect = |_| REPORT.into();
    let size = [1120., 4000.];
    loaded(&w.tx, 5);
    frame(&w.ctx, &mut w.app, size, vec![]);
    let out = frame(&w.ctx, &mut w.app, size, vec![]);
    assert!(painted(&out).contains("nothing is sent anywhere"));
    click(&w.ctx, &mut w.app, &out, size, "Copy diagnostics…");
    let deadline = Instant::now() + Duration::from_secs(20);
    while w.app.dialog.is_none() {
        assert!(Instant::now() < deadline, "no text");
        assert!(copied(&frame(&w.ctx, &mut w.app, size, vec![])).is_empty());
        std::thread::sleep(Duration::from_millis(5));
    }
    frame(&w.ctx, &mut w.app, size, vec![]);
    let out = frame(&w.ctx, &mut w.app, size, vec![]);
    assert!(painted(&out).contains(REPORT) && copied(&out).is_empty());
    let button = out.shapes.iter().find_map(|s| match &s.shape {
        egui::epaint::Shape::Text(t) if t.galley.job.text == "Copy" => {
            Some(t.visual_bounding_rect().center())
        }
        _ => None,
    });
    let mut all = Vec::new();
    for pressed in [true, false] {
        let event = egui::Event::PointerButton {
            pos: button.unwrap(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let events = vec![egui::Event::PointerMoved(button.unwrap()), event];
        all.extend(copied(&frame(&w.ctx, &mut w.app, size, events)));
    }
    assert_eq!(all, [REPORT]);
    assert!(w.app.dialog.is_none() && w.app.banner.contains("copied"));
}
