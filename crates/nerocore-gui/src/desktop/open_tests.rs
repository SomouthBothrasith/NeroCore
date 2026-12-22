//! The dialog with made-up apps. Nothing is read from disk or started.
use super::*;
use crate::desktop::tests::{check_glyphs, click, frame, harness, key, painted};
use std::{cell::RefCell, rc::Rc};

const SIZE: [f32; 2] = [1120., 764.];
const SMALLEST: [f32; 2] = [640., 480.];

struct Test {
    app: App,
    ctx: egui::Context,
    asked: Rc<RefCell<Vec<Request>>>,
    size: [f32; 2],
}

fn app(name: &str, exec: &[&str]) -> entries::App {
    entries::App {
        id: format!("org.example.{name}.desktop"),
        name: name.into(),
        local_name: None,
        command: Ok(exec.iter().map(|w| (*w).to_owned()).collect()),
        folder: None,
        terminal: false,
    }
}

fn apps() -> Vec<entries::App> {
    let mut terminal = app("Top", &["top", "-d", "it's 1"]);
    terminal.terminal = true;
    let mut broken = app("Broken", &[]);
    broken.command = Err("a quote in its command is not closed".into());
    let mut local = app("Files", &["files"]);
    local.local_name = Some("Dateien".into());
    let mut unreadable = app("Maps", &["maps"]);
    unreadable.local_name = Some("地図".into());
    vec![
        broken,
        app("Editor", &["editor"]),
        local,
        unreadable,
        app("Packed", &["/usr/bin/flatpak", "run", "org.example.Packed"]),
        terminal,
    ]
}

const RAM: Ram = Ram {
    total: Some(16 << 30),
    available: Some(6 << 30),
};

impl Test {
    /// The dialog is open and still waits for the apps.
    fn new(size: [f32; 2]) -> Self {
        let (mut app, _, _) = harness();
        let asked = Rc::new(RefCell::new(Vec::new()));
        let requests = asked.clone();
        app.open.work = Box::new(move |r, _| requests.borrow_mut().push(r));
        let ctx = egui::Context::default();
        style(&ctx);
        let mut t = Self {
            app,
            ctx,
            asked,
            size,
        };
        let out = t.draw(vec![]);
        if size[0] > 1000. {
            click(
                &t.ctx,
                &mut t.app,
                &out,
                size,
                &format!("{}  Open app with limit…", icon::APP_WINDOW),
            );
        } else {
            click(&t.ctx, &mut t.app, &out, size, icon::APP_WINDOW);
        }
        t
    }
    fn loaded(size: [f32; 2], apps: Vec<entries::App>, ram: Ram) -> Self {
        let mut t = Self::new(size);
        assert!(matches!(t.requests()[..], [Request::Load]));
        t.reply(Reply::Loaded {
            apps: Apps {
                apps,
                unusable: 3,
                truncated: true,
            },
            ram,
            problem: None,
        });
        t
    }
    fn draw(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        frame(&self.ctx, &mut self.app, self.size, events)
    }
    /// A second frame shows the reaction to the first.
    fn text(&mut self) -> String {
        self.draw(vec![]);
        let out = self.draw(vec![]);
        let text = painted(&out);
        check_glyphs(&self.ctx, &text);
        text
    }
    fn reply(&mut self, reply: Reply) -> String {
        self.app.open.sender.send(reply).unwrap();
        self.text()
    }
    fn click(&mut self, label: &str) -> String {
        let out = self.draw(vec![]);
        click(&self.ctx, &mut self.app, &out, self.size, label);
        self.text()
    }
    fn press(&mut self, k: egui::Key) -> String {
        self.draw(vec![key(k, egui::Modifiers::NONE)]);
        self.text()
    }
    fn requests(&self) -> Vec<Request> {
        self.asked.borrow_mut().drain(..).collect()
    }
    fn dialog(&mut self) -> &mut Dialog {
        self.app.open.dialog.as_mut().expect("the dialog is open")
    }
    /// Open the editor with the suggested limit and return its number.
    fn open_editor(&mut self) -> u64 {
        self.click("Editor");
        self.requests();
        let text = self.click("Open with this limit");
        assert!(text.contains("Opening Editor…"), "{text}");
        match &self.requests()[..] {
            [Request::Open { id, app, limits }] => {
                assert_eq!(app.name, "Editor");
                assert_eq!(limits.hard, 6 << 30);
                assert_eq!(limits.soft, limits.hard, "nothing slows the app down");
                *id
            }
            other => panic!("{} requests", other.len()),
        }
    }
}

fn effective() -> Effective {
    Effective {
        limits: Limits::new(6 << 30, None).unwrap(),
        swap: Some(0),
        outer: None,
    }
}

fn outside() -> Step {
    Step::Placed(Place::Outside {
        units: vec!["app-org.example.Editor-7.scope".into()],
    })
}

fn ended(early: bool, code: u8, kill: Kill) -> Step {
    Step::Ended { early, code, kill }
}

#[test]
fn every_size_and_theme_shows_the_risk_and_the_buttons() {
    for size in [SMALLEST, SIZE] {
        for light in [false, true] {
            let mut t = Test::loaded(size, apps(), RAM);
            t.app.light = light;
            let text = t.click("Editor");
            for want in ["6.00 GiB", "of 16.00 GiB total", "Available now", "Editor"] {
                assert!(text.contains(want), "missing {want:?} in:\n{text}");
            }

            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size.into());
            for label in [RISK, "Open with this limit", "Cancel"] {
                let out = t.draw(vec![]);
                let at = out.shapes.iter().find_map(|s| match &s.shape {
                    egui::epaint::Shape::Text(x) if x.galley.job.text == label => {
                        Some((x.visual_bounding_rect(), s.clip_rect))
                    }
                    _ => None,
                });
                let (rect, clip) = at.unwrap();
                assert!(
                    screen.contains_rect(rect) && clip.contains_rect(rect),
                    "{label}"
                );
            }
        }
    }
}

#[test]
fn the_dialog_explains_what_is_missing() {
    let mut t = Test::new(SIZE);
    assert!(t.text().contains("Looking for installed apps…"));
    // A second dialog waits for the same answer.
    t.press(egui::Key::Escape);
    assert!(t.app.open.dialog.is_none());
    t.click(&format!("{}  Open app with limit…", icon::APP_WINDOW));
    assert_eq!(t.requests().len(), 1);
    let answer = |apps, problem: Option<&str>| Reply::Loaded {
        apps: Apps {
            apps,
            ..Default::default()
        },
        ram: RAM,
        problem: problem.map(Into::into),
    };
    let text = t.reply(answer(vec![], None));
    assert!(text.contains("No installed apps were found."), "{text}");
    let text = t.reply(answer(apps(), Some("memory limits need cgroup v2")));
    assert!(text.contains("cannot limit apps here: memory limits need cgroup v2."));
    assert!(!text.contains("Editor"));
    t.click("Open with this limit");
    assert!(t.requests().is_empty(), "the button is off");
    // An answer after the dialog was closed changes nothing.
    t.click("Cancel");
    t.reply(answer(apps(), None));
    assert!(t.app.open.dialog.is_none() && t.app.banner.is_empty());
}

#[test]
fn apps_are_found_by_name_and_with_the_keyboard() {
    let mut t = Test::loaded(SIZE, apps(), RAM);
    let text = t.text();
    // The font has no Chinese characters, so that name stays in English.
    assert!(text.contains("Dateien") && text.contains("Maps") && !text.contains("地図"));
    assert!(text.contains("program is missing: 3") && text.contains("Some are missing here"));
    assert!(text.contains("Choose an app."));
    // The search field has the focus from the start.
    t.draw(vec![egui::Event::Text("FILES".into())]);
    let text = t.text();
    assert!(
        text.contains("Dateien") && !text.contains("Editor"),
        "{text}"
    );
    t.press(egui::Key::ArrowDown);
    assert_eq!(t.dialog().app().unwrap().name, "Files");
    assert!(matches!(&t.requests()[..], [Request::Check(a)] if a.name == "Files"));
    // What is no longer listed is no longer chosen.
    t.draw(vec![egui::Event::Text("x".into())]);
    assert!(t.text().contains("No app matches the search."));
    assert!(t.dialog().app().is_none());
    t.requests();
    t.click("Open with this limit");
    assert!(t.requests().is_empty(), "nothing is chosen");
    t.dialog().focus = true;
    t.dialog().search.clear();
    t.dialog().filter();
    t.text();
    for name in ["Broken", "Editor", "Files"] {
        t.press(egui::Key::ArrowDown);
        assert_eq!(t.dialog().app().unwrap().name, name);
    }
    t.press(egui::Key::ArrowUp);
    assert_eq!(t.dialog().app().unwrap().name, "Editor");
}

#[test]
fn the_limit_starts_low_enough_and_warns() {
    let ram = |total: u64, available: u64| Ram {
        total: Some(total << 20),
        available: Some(available << 20),
    };
    for (ram, expected) in [
        (ram(16 << 10, 12 << 10), 8 << 30),
        (ram(16 << 10, 6 << 10), 6 << 30),
        (ram(16 << 10, 3000), 2816 << 20),
        (ram(16 << 10, 200), 1 << 30),
        (Ram::default(), 2 << 30),
    ] {
        assert_eq!(suggested(ram) * STEP, expected);
    }
    let mut t = Test::loaded(SIZE, apps(), RAM);
    let above = "above the RAM that is available now";
    let small = "Many apps need more than this";
    let text = t.click("Editor");
    assert!(!text.contains(above) && !text.contains(small), "{text}");
    t.dialog().steps = 25;
    assert!(t.text().contains(above));
    t.dialog().steps = 3;
    assert!(t.text().contains(small));
    // The whole RAM can be chosen, but not more.
    assert_eq!(t.dialog().max_steps() * STEP, 16 << 30);
    // The figures follow the computer while the dialog is open.
    let now = Ram {
        available: Some(512 << 20),
        ..RAM
    };
    let text = t.reply(Reply::Checked {
        app: "org.example.Editor.desktop".into(),
        running: false,
        ram: now,
    });
    assert!(text.contains("512.0 MiB") && text.contains(above), "{text}");
    let mut t = Test::loaded(SIZE, apps(), Ram::default());
    assert!(t.click("Editor").contains("could not be read"));
}

#[test]
fn problems_with_an_app_are_named_before_it_is_opened() {
    let mut t = Test::loaded(SIZE, apps(), RAM);
    let text = t.click("Top");
    assert!(text.contains("Top needs a terminal"), "{text}");
    assert!(
        text.contains(r"nerocore run --limit 6G -- top -d 'it'\''s 1'"),
        "{text}"
    );
    t.requests();
    t.click("Open with this limit");
    let text = t.click("Broken");
    assert!(text.contains("cannot open Broken: a quote in its command is not closed."));
    t.click("Open with this limit");
    let opened = |r: &Request| matches!(r, Request::Open { .. });
    assert!(!t.requests().iter().any(opened), "the button is off");

    let text = t.click("Packed");
    assert!(text.contains("Flatpak normally moves its apps out of the limit"));
    let text = t.click("Editor");
    assert!(text.contains("Some apps, such as Chrome") && !text.contains("Flatpak"));
    let warning = "Editor seems to be running";
    assert!(!text.contains(warning));
    let answer = |app: &str| Reply::Checked {
        app: format!("org.example.{app}.desktop"),
        running: true,
        ram: RAM,
    };
    // An answer about another app is ignored.
    assert!(!t.reply(answer("Files")).contains("seems to be running"));
    assert!(t.reply(answer("Editor")).contains(warning));
    // It is still possible to open it.
    t.requests();
    t.click("Open with this limit");
    assert!(t.requests().iter().any(opened));
}

#[test]
fn the_dialog_tells_whether_the_limit_applies() {
    let part = Step::Placed(Place::Partly {
        outside: 2,
        units: vec!["kitty-1-0.scope".into()],
    });
    let likely = Kill::OwnLimit { processes: 1 };
    let inside = || Step::Placed(Place::Inside);
    for (steps, expected, bad) in [
        (vec![], "Editor was started. Checking whether", false),
        (
            vec![inside()],
            "The limit of 6.00 GiB applies to Editor.",
            false,
        ),
        (
            vec![inside(), outside()],
            "The limit does not apply to Editor, because it moved to app-org.example.Editor-7.scope",
            true,
        ),
        (
            vec![part],
            "Processes that moved to kitty-1-0.scope: 2.",
            true,
        ),
        // The scope ended, but the app did not.
        (
            vec![outside(), ended(false, 0, Kill::None)],
            "The limit did not apply to Editor",
            true,
        ),
        (
            vec![ended(true, 0, Kill::None)],
            "If you see its window, another copy shows it, and the limit does not apply there.",
            true,
        ),
        (vec![ended(true, 3, Kill::None)], "with exit code 3.", true),
        (
            vec![inside(), ended(false, 137, likely)],
            "Editor: the job reached its limit of 6.00 GiB and Linux ended 1 process in it.",
            true,
        ),
        (
            vec![inside(), ended(false, 137, Kill::Unknown)],
            "it is not known whether the job reached its limit",
            true,
        ),
        (
            vec![inside(), ended(false, 0, Kill::Unknown)],
            "Editor no longer runs with the limit.",
            false,
        ),
    ] {
        let mut t = Test::loaded(SIZE, apps(), RAM);
        let id = t.open_editor();
        t.reply(Reply::Step(id, Step::Started(effective())));
        for step in steps {
            t.reply(Reply::Step(id, step));
        }
        let text = t.text();
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        assert_eq!(t.app.open.opened[0].text().1, bad, "{expected}");
        assert!(t.app.banner.is_empty(), "the dialog already says it");
        // Closing the window is explained while it matters.
        let explained = text.contains("NeroCore can no longer tell you");
        let opened = &t.app.open.opened[0];
        let outside = matches!(opened.state, State::Placed(_, Place::Outside { .. }));
        assert_eq!(explained, !opened.over && !outside, "{text}");
    }
    let mut t = Test::loaded(SIZE, apps(), RAM);
    let id = t.open_editor();
    let limits = Effective {
        swap: None,
        outer: Some(1 << 30),
        ..effective()
    };
    t.reply(Reply::Step(id, Step::Started(limits)));
    let text = t.reply(Reply::Step(id, inside()));
    assert!(
        text.contains("lower limit of 1.00 GiB. It can still use swap."),
        "{text}"
    );
    let failed = Failure::NotOpened("could not run 'editor' (x)".into());
    let text = t.reply(Reply::Failed(id, failed));
    assert!(text.contains("Editor was not opened: could not run 'editor' (x)."));
    let text = t.click("Open another app");
    assert!(text.contains("Memory limit"), "{text}");
    assert!(
        t.app.open.opened.is_empty(),
        "forgotten once it is not shown"
    );
}

#[test]
fn news_after_the_dialog_closed_appears_above_the_page() {
    let mut t = Test::loaded(SIZE, apps(), RAM);
    let id = t.open_editor();
    t.click("Close");
    t.reply(Reply::Step(id, Step::Started(effective())));
    assert!(t.app.banner.is_empty());
    let text = t.reply(Reply::Step(id, Step::Placed(Place::Inside)));
    assert!(text.contains("The limit of 6.00 GiB applies to Editor.") && !t.app.failed);
    let text = t.reply(Reply::Step(id, outside()));
    assert!(text.contains("The limit does not apply to Editor") && t.app.failed);
    t.app.banner.clear();
    let kill = Kill::OwnLimit { processes: 1 };
    t.reply(Reply::Step(id, ended(false, 137, kill)));
    assert!(t.app.banner.contains("reached its limit of 6.00 GiB") && t.app.failed);
    assert!(t.app.open.opened.is_empty());
    // An app that the user closed is no news.
    t.app.banner.clear();
    t.click(&format!("{}  Open app with limit…", icon::APP_WINDOW));
    t.reply(Reply::Loaded {
        apps: Apps {
            apps: apps(),
            ..Default::default()
        },
        ram: RAM,
        problem: None,
    });
    t.requests();
    let id = t.open_editor();
    t.click("Close");
    t.reply(Reply::Step(id, Step::Started(effective())));
    t.reply(Reply::Step(id, ended(false, 0, Kill::None)));
    assert!(t.app.banner.is_empty() && t.app.open.opened.is_empty());
}

#[test]
fn the_number_of_watched_apps_is_bounded() {
    let mut t = Test::loaded(SIZE, apps(), RAM);
    for _ in 0..MAX_WATCHED {
        t.open_editor();
        t.click("Open another app");
    }
    assert!(t.text().contains("already watches 16 apps"));
    t.requests();
    t.click("Open with this limit");
    assert!(
        !t.requests()
            .iter()
            .any(|r| matches!(r, Request::Open { .. }))
    );
}

#[test]
fn an_open_dialog_does_not_draw_all_the_time() {
    let mut t = Test::loaded(SIZE, apps(), RAM);
    t.click("Editor");
    for _ in 0..30 {
        t.draw(vec![]);
    }
    let out = t.draw(vec![]);
    let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
    // The cursor in the search field blinks.
    assert!(delay >= Duration::from_millis(100), "{delay:?}");
}
