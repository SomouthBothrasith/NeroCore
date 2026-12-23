//! What everybody must be able to read and to click, in both themes and on every
//! page. The checks look at what was really painted.
use super::*;
use crate::desktop::tests::{frame, harness, idle, loaded, painted, status, unfold};
use dialogs::{Dialog, RuleEditor, RuleMode};
use eframe::egui::epaint::Shape;

const LEVELS: [Level; 5] = [
    Level::Normal,
    Level::Elevated,
    Level::High,
    Level::Critical,
    Level::Emergency,
];
const FOLDS: [&str; 5] = ["ram", "details", "limits", "guard", "tuning"];

fn at(level: Level) -> Message {
    let mut s = status(1, 9);
    s.pressure.as_mut().unwrap().level = level;
    if level >= Level::High {
        let m = &mut s.latest.as_mut().unwrap().data;
        m.available_bytes = Metric::Value(700 << 20);
        m.utilization_bps = Metric::Value(9570);
    }
    Message::Sample(Box::new(s))
}

/// Calls `check` with every page, tab, level and dialog, in both themes.
pub fn everywhere(size: [f32; 2], mut check: impl FnMut(&str, &egui::Context, &egui::FullOutput)) {
    for light in [false, true] {
        let (mut app, tx, _jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        FOLDS.iter().for_each(|f| unfold(&ctx, f));
        app.light = light;
        loaded(&tx, 60);
        frame(&ctx, &mut app, size, vec![]);
        let theme = if light { "light" } else { "dark" };
        let mut show = |app: &mut App, name: &str| {
            frame(&ctx, app, size, vec![]);
            let out = frame(&ctx, app, size, vec![]);
            let text = painted(&out);
            assert!(!text.contains("use of widget ID"), "{name}: {text}");
            crate::desktop::tests::check_glyphs(&ctx, &text);
            check(&format!("{name}, {theme}"), &ctx, &out);
        };
        for level in LEVELS {
            tx.send(at(level)).unwrap();
            show(&mut app, &format!("Dashboard at {level:?}"));
        }
        let mut rows = app.scan.as_ref().unwrap().rows.iter();
        let first = rows.next().unwrap().data.clone();
        app.page = 1;
        app.procs.all_columns = true;
        app.procs.selected = first.identity().ok();
        show(&mut app, "a process");
        app.procs.selected = None;
        app.show_app(0);
        show(&mut app, "an app");
        app.procs.query = "nothing has this name".into();
        show(&mut app, "no process found");
        app.page = 2;
        show(&mut app, "Automation");
        let mut on = app.saved.clone();
        on.guard.enabled = true;
        on.guard.dry_run = false;
        app.saved = on.clone();
        app.draft = on;
        app.draft_base = app.saved.fingerprint();
        app.draft.history.retention_days = 3;
        app.notify("Not saved", true);
        show(
            &mut app,
            "Automation that can close apps, and unsaved changes",
        );
        app.notify("Saved", false);
        app.page = 3;
        show(&mut app, "History");
        app.page = 4;
        for (tab, name) in settings::TABS.iter().enumerate() {
            app.prefs.tab = tab;
            show(&mut app, name);
        }
        let act = |action| Dialog::Act {
            target: processes::target(&first).unwrap(),
            name: "app0".into(),
            action,
            understood: true,
        };
        use nerocore_engine::rules::Action;
        let mut rule =
            RuleEditor::for_path(RuleMode::Add, Path::new("/usr/bin/x"), &Default::default());
        rule.rule.actions = vec![Action::Pause, Action::Enforce];
        for (name, dialog) in [
            ("close", act(Action::Close)),
            ("terminate", act(Action::Terminate)),
            ("rule", Dialog::Rule(rule)),
            ("leave", Dialog::Leave(None)),
            ("restart", Dialog::Restart),
            ("unprotect", Dialog::Unprotect("/usr/bin/x".into())),
        ] {
            app.dialog = Some(dialog);
            show(&mut app, &format!("the dialog {name}"));
        }
        app.dialog = None;
        tx.send(Message::Offline("Daemon unavailable.".into()))
            .unwrap();
        app.page = 0;
        show(&mut app, "offline");
    }
}

/// The gauge without its colours: the parts and the width of its ring, and
/// whether the star and the disc are light or dark.
fn shape(out: &egui::FullOutput) -> (usize, u32, [bool; 2]) {
    let light = |c: Color| c.r() > 128 && c.g() > 128;
    let mut ring = (0, 0.);
    let mut star = false;
    let mut disc = (0., false);
    for s in &out.shapes {
        match &s.shape {
            Shape::Path(p) if !p.closed && p.stroke.width > 12. => {
                ring = (ring.0 + 1, p.stroke.width);
            }
            Shape::Path(p) if p.closed && p.visual_bounding_rect().width() > 90. => {
                star = light(p.fill);
            }
            Shape::Circle(c) if c.radius > disc.0 && c.fill.a() > 0 => {
                disc = (c.radius, light(c.fill));
            }
            _ => {}
        }
    }
    (ring.0, ring.1.round() as u32, [star, disc.1])
}

#[test]
fn a_level_is_told_by_words_and_by_the_shape_of_the_gauge() {
    let size = [1120., 764.];
    for light in [false, true] {
        let (mut app, tx, _jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        app.light = light;
        loaded(&tx, 10);
        let (mut answers, mut shapes) = (Vec::new(), Vec::new());
        for level in LEVELS {
            tx.send(at(level)).unwrap();
            frame(&ctx, &mut app, size, vec![]);
            let out = frame(&ctx, &mut app, size, vec![]);
            let text = painted(&out);
            let answer = verdict::verdict(app.facts()).answer;
            assert!(text.contains(answer), "{text}");
            assert!(text.contains(&format!("Memory pressure: {level:?}")));
            assert!(!answers.contains(&answer));
            answers.push(answer);
            let short = level >= Level::High;
            assert_eq!(text.contains("Show all apps"), short);
            assert_eq!(text.contains("NeroCore closes no app by itself."), short);
            let warm: Vec<_> = LEVELS
                .iter()
                .filter_map(|l| app.p.alarm(Some(*l)))
                .collect();
            // A warning is a sign and words, never a coloured field.
            for s in &out.shapes {
                if let Shape::Rect(r) = &s.shape {
                    let area = r.rect.intersect(s.clip_rect).area();
                    assert!(!warm.contains(&r.fill) || area < 100., "{level:?}");
                }
            }
            if level != Level::Elevated {
                let shape = shape(&out);
                assert!(!shapes.contains(&shape), "{level:?}: {shape:?}");
                shapes.push(shape);
            }
        }
    }
}

/// On KDE Plasma it said "close an app that you do not need. The largest is
/// plasmashell", which is the desktop itself.
#[test]
fn a_shortage_never_suggests_to_close_the_desktop() {
    use nerocore_engine::apps::App as Program;
    let program = |name: &str, unit: Option<&str>, mib: u64| Program {
        name: Metric::Value(name.into()),
        unit: unit.map(Into::into),
        app_bytes: Metric::Value(mib << 20),
        estimate: unit.is_none(),
        ..Default::default()
    };
    let largest_of = |apps: Vec<Program>, readable: bool| {
        let (mut app, tx, _jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        loaded(&tx, 5);
        frame(&ctx, &mut app, [1120., 764.], vec![]);
        let scan = app.scan.as_mut().unwrap();
        scan.apps.apps = apps;
        scan.rows.truncate(1);
        scan.rows[0].data.app = Metric::Value(0);
        scan.rows[0].data.executable = match readable {
            true => Metric::Value("/bin/program".into()),
            false => Metric::Missing(nerocore_engine::metrics::Unavailable::PermissionDenied),
        };
        app.largest().map(|(_, a)| val(a.name.clone()).unwrap())
    };
    let largest = |apps| largest_of(apps, true);
    let shell = program("plasmashell", None, 900);
    let editor = program("kate", Some("app-org.kde.kate@1.service"), 500);
    assert_eq!(
        largest(vec![shell.clone(), editor]).as_deref(),
        Some("kate")
    );
    // Of 16 GiB, this one holds almost nothing, and nobody closes NeroCore.
    let small = program("kcalc", Some("app-org.kde.kcalc@1.service"), 60);
    let own = program("nerocore-gui", Some("app-n@1.service"), 700);
    assert_eq!(largest(vec![shell.clone(), small, own]), None);
    // Without units, for example on macOS, there is nothing better to go by.
    assert_eq!(largest(vec![shell]).as_deref(), Some("plasmashell"));
    // But a program of the system is still nothing to close.
    let system = program("WindowServer", None, 900);
    assert_eq!(largest_of(vec![system], false), None);
}

/// At this width a panel leaves the list of processes little room.
#[test]
fn the_title_does_not_run_into_the_buttons() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 5);
    app.page = 1;
    for (width, words) in [(960., false), (1300., true)] {
        frame(&ctx, &mut app, [width, 610.], vec![]);
        let text = painted(&frame(&ctx, &mut app, [width, 610.], vec![]));
        assert_eq!(text.contains("Closes no apps"), words, "{width}");
    }
}

#[test]
fn good_news_goes_away_by_itself() {
    let (mut app, _tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    app.news("Saved");
    let size = [1120., 764.];
    assert!(painted(&frame(&ctx, &mut app, size, vec![])).contains("Saved"));
    app.outdated = Some(Outdated::After(Instant::now()));
    frame(&ctx, &mut app, size, vec![]);
    assert!(app.banner.is_empty());
    // An error stays until it is read.
    app.news("Saved");
    app.notify("It did not work", true);
    assert!(app.outdated.is_none());
}

#[test]
fn the_way_from_a_shortage_to_the_largest_app_is_one_click_that_closes_nothing() {
    let size = [1120., 764.];
    let (mut app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 100);
    tx.send(at(Level::Critical)).unwrap();
    app.procs.query = "something else".into();
    frame(&ctx, &mut app, size, vec![]);
    let (_, largest) = app.largest().unwrap();
    let name = val(largest.name.clone()).unwrap();
    let out = frame(&ctx, &mut app, size, vec![]);
    while jobs.try_recv().is_ok() {}
    crate::desktop::tests::click(&ctx, &mut app, &out, size, &format!("Show {name}"));
    assert_eq!(app.page, 1);
    let text = painted(&frame(&ctx, &mut app, size, vec![]));
    assert!(app.procs.selected_group.is_some() && app.procs.query.is_empty());
    assert!(
        text.contains("Its processes") && text.contains(&name),
        "{text}"
    );
    assert!(app.dialog.is_none());
    assert!(!jobs.try_iter().any(|j| matches!(j, Job::Action(_))));
}

#[test]
fn long_names_stay_inside_the_window() {
    for size in [[640., 480.], [1120., 764.]] {
        let (mut app, tx, _jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        loaded(&tx, 60);
        tx.send(at(Level::High)).unwrap();
        frame(&ctx, &mut app, size, vec![]);
        let long = "Thisappnamenever".repeat(12);
        let scan = app.scan.as_mut().unwrap();
        for a in &mut scan.apps.apps {
            a.name = Metric::Value(long.clone());
        }
        for r in &mut scan.rows {
            r.data.name = Metric::Value(long.clone());
            r.data.executable = Metric::Value(format!("/opt/{long}/{long}").into());
        }
        app.generation += 1;
        for page in 0..5 {
            app.page = page;
            if page == 1 {
                app.show_app(0);
            }
            frame(&ctx, &mut app, size, vec![]);
            let out = frame(&ctx, &mut app, size, vec![]);
            for s in &out.shapes {
                if let Shape::Text(t) = &s.shape
                    && !t.galley.job.text.is_empty()
                {
                    let r = t.visual_bounding_rect();
                    // What a scroll area hides counts as inside.
                    assert!(
                        r.intersect(s.clip_rect).width() < 1. || r.right() <= size[0],
                        "{:?} on page {page} ends at {}",
                        t.galley.job.text,
                        r.right()
                    );
                }
            }
        }
    }
}

#[test]
fn everything_that_can_be_clicked_is_large_enough() {
    for size in [[640., 480.], [1120., 2600.]] {
        everywhere(size, |place, ctx, _| {
            let small: Vec<_> = ctx.viewport(|v| {
                let layers = v.prev_pass.widgets.layers();
                layers
                    .flat_map(|(_, widgets)| widgets)
                    .filter(|w| w.enabled && w.sense.senses_click() && w.sense.is_focusable())
                    // The bar of a scroll area is wide only under the pointer.
                    .filter(|w| !(w.sense.senses_drag() && w.rect.width() < 12.))
                    .map(|w| w.rect)
                    .filter(|r| r.height() < 28. || r.width() < 28.)
                    .collect()
            });
            assert!(small.is_empty(), "{place}: {small:?}");
        });
    }
}

#[test]
fn no_state_of_the_window_keeps_repainting() {
    for level in LEVELS {
        for tab in 0..settings::TABS.len() {
            let (mut app, tx, _jobs) = harness();
            let ctx = egui::Context::default();
            style(&ctx);
            FOLDS.iter().for_each(|f| unfold(&ctx, f));
            loaded(&tx, 20);
            tx.send(at(level)).unwrap();
            app.prefs.tab = tab;
            app.page = if tab == 0 { 0 } else { 4 };
            for _ in 0..30 {
                frame(&ctx, &mut app, [1120., 764.], vec![]);
            }
            let out = frame(&ctx, &mut app, [1120., 764.], vec![]);
            assert!(idle(&out), "{level:?}, tab {tab}");
        }
    }
}
