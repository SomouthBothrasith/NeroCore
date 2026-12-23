//! Headless rendering: every page is drawn through egui without a window, with
//! synthetic daemon data fed through the same message channel as the worker.
use super::*;
use nerocore_engine::{
    apps::{App as AppTotal, AppList},
    metrics::{Sample, Unavailable},
    pressure::{Assessment, Confidence},
    snapshot::SystemMetrics,
};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

pub fn status(pid: u32, sequence: u64) -> Status {
    let m = SystemMetrics {
        physical_total_bytes: Metric::Value(16 << 30),
        used_bytes: Metric::Value(8 << 30),
        available_bytes: Metric::Value(8 << 30),
        utilization_bps: Metric::Value(5000),
        swap_total_bytes: Metric::Value(4 << 30),
        swap_used_bytes: Metric::Value(0),
        ..Default::default()
    };
    Status {
        pressure: Some(Assessment {
            level: Level::Elevated,
            confidence: Confidence::High,
            reason: "Utilization above 75%".into(),
            changed: false,
            suggestion: String::new(),
        }),
        forecast: Default::default(),
        contributors: vec![],
        largest: vec![],
        pid,
        sequence,
        uptime: Duration::from_secs(600),
        latest: Some(Sample {
            collected_at: Duration::from_secs(1),
            data: m,
        }),
        sample_age: Some(Duration::from_millis(300)),
        collection_error: None,
        config_fallback: false,
        native_pressure_events: true,
        process_count: 3,
        process_age: Some(Duration::from_secs(1)),
        scan_error: None,
        truncated: false,
        interval_ms: 2000,
        scan_interval_ms: 15000,
        guard: Default::default(),
        killers: Default::default(),
    }
}

/// Fifty programs. Linux measures the first ten as apps of their own.
fn scan(n: usize) -> ProcessList {
    let mut apps = AppList {
        apps: (0..10)
            .map(|i| AppTotal {
                unit: Some(format!("app-launcher-{i}.scope")),
                app_bytes: Metric::Value((2000 + i) << 20),
                cache_bytes: Metric::Value(700 << 20),
                swap_bytes: Metric::Value(30 << 20),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let mut rows = (0..n)
        .map(|i| {
            let mut r = processes::tests::row(
                i as u32 + 100,
                &format!("app{}", i % 50),
                &format!("/usr/bin/app{}", i % 50),
                (i % 7 != 0).then_some(i as u64 % 900 + 1),
            );
            r.data.growth_bytes_per_second = Metric::Value(i as i64 * 100 - 5000);
            r.data.swap_bytes = Metric::Value((i as u64 % 40) << 20);
            r.data.app = match i % 50 {
                app @ 0..10 => Metric::Value(app as u32),
                _ => Metric::Missing(Unavailable::Unsupported),
            };
            r
        })
        .collect::<Vec<_>>();
    apps.finish(&mut rows);
    let growing = rows.first().map(|r| r.data.identity().unwrap());
    let finding = |identity| nerocore_engine::growth::GrowthFinding {
        identity,
        score: 80,
        from_bytes: 1 << 20,
        to_bytes: 900 << 20,
        elapsed_ms: 600_000,
        explanation: "Grew steadily for 10 minutes".into(),
    };
    ProcessList {
        budgets: vec![],
        findings: growing.map(finding).into_iter().collect(),
        rows,
        apps,
        age: Some(Duration::from_secs(1)),
        truncated: false,
        error: None,
    }
}

pub fn harness() -> (App, SyncSender<Message>, Receiver<Job>) {
    let (jobs, job_rx) = sync_channel(16);
    let (tx, replies) = sync_channel(64);
    let app = App::new(
        Client {
            jobs,
            records: sync_channel(1).0,
            replies,
        },
        Config::default(),
        std::env::temp_dir().join("nerocore-gui-test-none"),
    );
    (app, tx, job_rx)
}

pub fn frame(
    ctx: &egui::Context,
    app: &mut App,
    size: [f32; 2],
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
        events,
        max_texture_side: Some(ATLAS_SIDE),
        ..Default::default()
    };
    ctx.run(input, |ctx| app.draw(ctx))
}

pub fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

pub fn loaded(tx: &SyncSender<Message>, rows: usize) {
    let mut history = HistoryPage {
        enabled: true,
        ..Default::default()
    };
    let now = wall();
    for i in 0..600u64 {
        history.timeline.push_back(Record {
            unix_seconds: now - 3000 + i * 5,
            event: Event::Observation,
            level: if (200..260).contains(&i) {
                Level::Critical
            } else {
                Level::Normal
            },
            before_bytes: None,
            available_bytes: Some(4 << 30),
            utilization_bps: (i % 13 != 0).then_some(5000 + i as u16),
        });
    }
    tx.send(Message::Sample(Box::new(status(1, 5)))).unwrap();
    tx.send(Message::History(history)).unwrap();
    tx.send(Message::Scan(scan(rows))).unwrap();
    let report = ram::tests::report(&ram::tests::figures());
    tx.send(Message::Memory(Instant::now(), Some(Metric::Value(report))))
        .unwrap();
}

#[test]
fn every_page_renders_in_both_themes_sizes_and_data_states() {
    for data in [false, true] {
        for light in [false, true] {
            for (size, scale) in [
                ([640., 480.], 1.),
                ([1120., 764.], 1.),
                ([1600., 1000.], 2.),
            ] {
                let (mut app, tx, _jobs) = harness();
                let ctx = egui::Context::default();
                ctx.set_pixels_per_point(scale);
                style(&ctx);
                app.light = light;
                if data {
                    loaded(&tx, 300);
                }
                for page in 0..5 {
                    app.page = page;
                    app.procs.selected = Some(ProcessIdentity {
                        pid: 100,
                        start_ticks: 1000,
                    });
                    for group in [false, true] {
                        app.procs.group = group;
                        let output = frame(&ctx, &mut app, size, vec![]);
                        check_glyphs(&ctx, &painted(&output));
                    }
                }
                if data {
                    assert!(app.online());
                    assert_eq!(app.scan.as_ref().unwrap().rows.len(), 300);
                } else {
                    assert!(!app.online());
                }
            }
        }
    }
}

#[test]
fn keyboard_navigation_switches_pages_and_moves_selection() {
    let (mut app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 20);
    frame(&ctx, &mut app, [1120., 764.], vec![]);
    frame(
        &ctx,
        &mut app,
        [1120., 764.],
        vec![key(egui::Key::Num3, egui::Modifiers::CTRL)],
    );
    assert_eq!(app.page, 2);
    frame(
        &ctx,
        &mut app,
        [1120., 764.],
        vec![key(egui::Key::Num2, egui::Modifiers::CTRL)],
    );
    assert_eq!(app.page, 1);
    assert!(app.procs.group, "a new window shows whole apps");
    app.procs.group = false;
    frame(
        &ctx,
        &mut app,
        [1120., 764.],
        vec![key(egui::Key::ArrowDown, egui::Modifiers::NONE)],
    );
    let first = app.procs.selected.expect("arrow selects the first row");
    frame(
        &ctx,
        &mut app,
        [1120., 764.],
        vec![key(egui::Key::ArrowDown, egui::Modifiers::NONE)],
    );
    assert_ne!(app.procs.selected, Some(first));
    while jobs.try_recv().is_ok() {}
    frame(
        &ctx,
        &mut app,
        [1120., 764.],
        vec![key(egui::Key::F5, egui::Modifiers::NONE)],
    );
    assert!(matches!(jobs.try_recv(), Ok(Job::Refresh)));
}

/// Whether the window waits for something to happen after this frame.
pub fn idle(out: &egui::FullOutput) -> bool {
    out.viewport_output[&egui::ViewportId::ROOT].repaint_delay == Duration::MAX
}

#[test]
fn idle_window_does_not_repaint_continuously() {
    for page in 0..5 {
        let (mut app, tx, _jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        loaded(&tx, 50);
        app.page = page;
        // Let short layout animations (such as scroll bars appearing) finish.
        for _ in 0..30 {
            frame(&ctx, &mut app, [1120., 764.], vec![]);
        }
        let out = frame(&ctx, &mut app, [1120., 764.], vec![]);
        let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        if delay != Duration::MAX {
            eprintln!("page {page} repaint causes: {:?}", ctx.repaint_causes());
        }
        assert_eq!(delay, Duration::MAX, "page {page} keeps repainting");
    }
}

#[test]
fn daemon_restart_and_stale_connection_are_shown() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 10);
    frame(&ctx, &mut app, [900., 700.], vec![]);
    assert!(!app.live.is_empty() && !app.tracks.is_empty() && app.online());
    tx.send(Message::Offline(
        "Daemon unavailable. Retrying automatically.".into(),
    ))
    .unwrap();
    frame(&ctx, &mut app, [900., 700.], vec![]);
    assert!(!app.online(), "offline replaces live status");
    tx.send(Message::Sample(Box::new(status(2, 1)))).unwrap();
    frame(&ctx, &mut app, [900., 700.], vec![]);
    assert!(app.online() && app.scan.is_none() && app.tracks.is_empty());
    assert_eq!(app.live.len(), 1, "a restarted daemon starts a new series");
    let mut stale = status(2, 2);
    stale.sample_age = Some(Duration::from_secs(60));
    tx.send(Message::Sample(Box::new(stale))).unwrap();
    frame(&ctx, &mut app, [900., 700.], vec![]);
    assert!(!app.online(), "stale samples are not presented as live");
}

#[test]
fn messages_about_starting_go_away_when_monitoring_answers() {
    let (mut app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    let size = [900., 700.];
    let text = |app: &mut App| {
        frame(&ctx, app, size, vec![]);
        painted(&frame(&ctx, app, size, vec![]))
    };
    let press = |app: &mut App, label: &str| {
        let out = frame(&ctx, app, size, vec![]);
        click(&ctx, app, &out, size, label);
    };
    let started = || jobs.try_iter().filter(|j| matches!(j, Job::Start)).count();
    let sample = |pid| Message::Sample(Box::new(status(pid, 1)));
    let offline = || Message::Offline("Daemon unavailable.".into());
    const STARTING: &str = "Starting monitoring…";

    tx.send(offline()).unwrap();
    text(&mut app);
    press(&mut app, "Start monitoring");
    assert!(text(&mut app).contains(STARTING));
    // One start is enough, and another poll without an answer changes nothing.
    press(&mut app, "Start monitoring");
    tx.send(offline()).unwrap();
    assert!(text(&mut app).contains(STARTING));
    assert_eq!(started(), 1);
    tx.send(sample(7)).unwrap();
    let now = text(&mut app);
    assert!(!now.contains(STARTING) && !now.contains("Dismiss"), "{now}");

    // The daemon can answer once more after it was asked to stop.
    tx.send(Message::Result(Ok(Response::Stopping))).unwrap();
    tx.send(sample(7)).unwrap();
    assert!(text(&mut app).contains("Monitoring stopped."));
    tx.send(sample(8)).unwrap();
    assert!(!text(&mut app).contains("Monitoring stopped."));

    // An error takes the place of the message, until monitoring runs.
    tx.send(offline()).unwrap();
    text(&mut app);
    press(&mut app, "Start monitoring");
    tx.send(Message::Result(Err("could not launch".into())))
        .unwrap();
    let now = text(&mut app);
    assert!(now.contains("could not launch") && !now.contains(STARTING));
    press(&mut app, "Start monitoring");
    assert_eq!(started(), 2, "it can be tried again");
    tx.send(sample(9)).unwrap();
    assert!(!text(&mut app).contains("Dismiss"));

    // Other messages stay until they were read.
    app.notify("Exported", false);
    tx.send(sample(9)).unwrap();
    assert!(text(&mut app).contains("Exported"));
}

#[test]
fn large_process_lists_render_quickly() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 20_000);
    app.page = 1;
    // Let layout and CPU frequency settle. Report the original short
    // sample as well as a sustained average for release comparisons.
    frame(&ctx, &mut app, [1400., 900.], vec![]);
    let measure = |app: &mut App, count| {
        let start = Instant::now();
        for _ in 0..count {
            frame(&ctx, app, [1400., 900.], vec![]);
        }
        start.elapsed() / count
    };
    let short = measure(&mut app, 10);
    eprintln!("20,000-row process table (first 10): {short:?} per frame");
    let per = measure(&mut app, if cfg!(debug_assertions) { 10 } else { 250 });
    eprintln!("20,000-row process table: {per:?} per frame");
    assert!(per < Duration::from_millis(250), "{per:?}");
    app.procs.group = true;
    frame(&ctx, &mut app, [1400., 900.], vec![]);
    assert_eq!(app.procs.lines.len(), 50, "rows grouped by executable");
}

#[test]
fn loosening_saves_need_confirmation_and_carry_the_base() {
    let (mut app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    tx.send(Message::Sample(Box::new(status(1, 1)))).unwrap();
    frame(&ctx, &mut app, [900., 700.], vec![]);
    while jobs.try_recv().is_ok() {}
    let mut quiet = app.saved.clone();
    quiet.ui.theme = Theme::Light;
    app.submit(quiet.clone());
    assert!(app.dialog.is_none());
    let Ok(Job::Action(Operation::Update {
        config,
        base,
        confirmed: false,
    })) = jobs.try_recv()
    else {
        panic!("theme change saves directly")
    };
    assert_eq!((*config, base), (quiet, app.saved.fingerprint()));
    let mut risky = app.saved.clone();
    risky.automation.enabled = true;
    risky.automation.dry_run = false;
    app.submit(risky.clone());
    assert!(jobs.try_recv().is_err(), "nothing sent before confirmation");
    let Some(dialogs::Dialog::Save { changes, .. }) = &app.dialog else {
        panic!()
    };
    assert_eq!(changes.len(), 2);
    let d = app.dialog.take().unwrap();
    app.confirm(d);
    assert!(matches!(
        jobs.try_recv(),
        Ok(Job::Action(Operation::Update {
            confirmed: true,
            ..
        }))
    ));
    let mut invalid = app.saved.clone();
    invalid.pressure.high_percent = 10;
    app.submit(invalid);
    assert!(jobs.try_recv().is_err() && app.failed);
}

#[test]
fn confirmed_actions_use_the_identity_shown_in_the_dialog() {
    let (mut app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 5);
    frame(&ctx, &mut app, [900., 700.], vec![]);
    let shown = processes::target(&app.scan.as_ref().unwrap().rows[0].data).unwrap();
    app.dialog = Some(dialogs::Dialog::Act {
        target: shown.clone(),
        name: "app0".into(),
        action: nerocore_engine::rules::Action::Close,
        understood: true,
    });
    // The process is replaced by a new one with the same PID while the dialog is open.
    let mut replaced = scan(5);
    replaced.rows[0].data.start_ticks = Metric::Value(999_999);
    tx.send(Message::Scan(replaced)).unwrap();
    frame(&ctx, &mut app, [900., 700.], vec![]);
    while jobs.try_recv().is_ok() {}
    let d = app.dialog.take().unwrap();
    app.confirm(d);
    let Ok(Job::Action(Operation::Recover {
        target,
        confirmed: true,
        preview: false,
        ..
    })) = jobs.try_recv()
    else {
        panic!()
    };
    assert_eq!(
        target, shown,
        "the daemon receives the pinned identity and rejects it as stale"
    );
}

/// Click the control showing exactly `label` in the last frame.
pub fn click(
    ctx: &egui::Context,
    app: &mut App,
    out: &egui::FullOutput,
    size: [f32; 2],
    label: &str,
) {
    let at = out
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::epaint::Shape::Text(t) if t.galley.job.text == label => {
                Some(t.pos + t.galley.size() / 2.)
            }
            _ => None,
        })
        .unwrap();
    for pressed in [true, false] {
        let click = egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(ctx, app, size, vec![egui::Event::PointerMoved(at), click]);
    }
}

#[test]
fn an_upgraded_program_is_protected_by_its_installed_path() {
    let (mut app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 1);
    let mut list = scan(1);
    list.rows[0].data.executable = Metric::Value("/usr/bin/app0 (deleted)".into());
    app.page = 1;
    app.procs.selected = list.rows[0].data.identity().ok();
    tx.send(Message::Scan(list)).unwrap();
    let size = [1600., 1000.];
    frame(&ctx, &mut app, size, vec![]);
    let out = frame(&ctx, &mut app, size, vec![]);
    while jobs.try_recv().is_ok() {}
    click(&ctx, &mut app, &out, size, "Protect application");
    let sent = std::iter::from_fn(|| jobs.try_recv().ok()).find_map(|j| match j {
        Job::Action(Operation::Protect { path, .. }) => Some(path),
        _ => None,
    });
    assert_eq!(sent, Some("/usr/bin/app0".into()));
    // Once protected, removing it is offered instead.
    app.saved.policy.protected.push("/usr/bin/app0".into());
    let text = painted(&frame(&ctx, &mut app, size, vec![]));
    assert!(text.contains("Remove protection…") && !text.contains("Protect application"));
}

#[cfg(target_os = "linux")]
#[test]
fn actions_are_not_offered_for_a_program_upgraded_while_running() {
    for upgraded in [false, true] {
        let (mut app, tx, _jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        loaded(&tx, 1);
        let mut list = scan(1);
        if upgraded {
            list.rows[0].data.executable = Metric::Value("/usr/bin/app0 (deleted)".into());
        }
        app.saved.policy.rules.push(processes::tests::toml_rule(
            "name='app0'\nexecutables=['/usr/bin/app0']\nhard_mib=64",
        ));
        app.page = 1;
        app.procs.selected = list.rows[0].data.identity().ok();
        tx.send(Message::Scan(list)).unwrap();
        let size = [1600., 1000.];
        frame(&ctx, &mut app, size, vec![]);
        let out = frame(&ctx, &mut app, size, vec![]);
        assert!(app.online());
        let text = painted(&out);
        assert!(text.contains("Advisory 64 MiB"), "the rule is still shown");
        assert_eq!(text.contains("Check limit"), !upgraded);
        click(&ctx, &mut app, &out, size, "Terminate…");
        assert_eq!(
            matches!(app.dialog, Some(dialogs::Dialog::Act { .. })),
            !upgraded
        );
    }
}

#[test]
fn settings_from_another_client_do_not_overwrite_edits() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    app.draft.history.retention_days = 30;
    let mut other = Config::default();
    other.ui.theme = Theme::Light;
    tx.send(Message::Config(Box::new(other.clone()))).unwrap();
    frame(&ctx, &mut app, [900., 700.], vec![]);
    assert_eq!(app.saved, other);
    assert_eq!(app.draft.history.retention_days, 30);
    assert!(app.failed && app.banner.contains("changed elsewhere"));
    assert!(app.light);
}

/// Every string egui painted in a frame, for asserting on what users see.
pub fn painted(out: &egui::FullOutput) -> String {
    let mut all = String::new();
    for s in &out.shapes {
        collect(&s.shape, &mut all);
    }
    all
}
fn collect(shape: &egui::epaint::Shape, all: &mut String) {
    match shape {
        egui::epaint::Shape::Text(t) => {
            all.push_str(&t.galley.job.text);
            all.push('\n');
        }
        egui::epaint::Shape::Vec(v) => v.iter().for_each(|s| collect(s, all)),
        _ => {}
    }
}

#[test]
fn dashboard_shows_the_snapshot_values() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    unfold(&ctx, "details");
    let mut s = status(7, 3);
    s.latest.as_mut().unwrap().data.used_bytes = Metric::Value(9_122_996_224);
    s.latest.as_mut().unwrap().data.physical_total_bytes = Metric::Value(16_566_796_288);
    s.latest.as_mut().unwrap().data.available_bytes = Metric::Value(7_443_800_064);
    s.latest.as_mut().unwrap().data.utilization_bps = Metric::Value(5506);
    s.latest.as_mut().unwrap().data.swap_used_bytes = Metric::Value(3_247_595_520);
    s.latest.as_mut().unwrap().data.swap_total_bytes = Metric::Value(4_294_963_200);
    tx.send(Message::Sample(Box::new(s))).unwrap();
    frame(&ctx, &mut app, [1280., 1600.], vec![]);
    let text = painted(&frame(&ctx, &mut app, [1280., 1600.], vec![]));
    // The same sample the CLI printed as 8700.4 / 15799.3 MiB, 7099.0 MiB
    // available and 3097.1 / 4096.0 MiB swap during the live comparison.
    for want in [
        "8.50 GiB",
        "of 15.43 GiB total",
        "6.93 GiB",
        "55.1% used",
        "3.02 GiB",
        "of 4.00 GiB total",
        "Elevated",
        "PID 7",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    tx.send(Message::Offline(
        "Daemon unavailable. Retrying automatically.".into(),
    ))
    .unwrap();
    frame(&ctx, &mut app, [1280., 1600.], vec![]);
    let text = painted(&frame(&ctx, &mut app, [1280., 1600.], vec![]));
    assert!(text.contains("Last observed, not current") && text.contains("Start monitoring"));
}

/// Where the first text that contains `label` was painted.
pub fn place(out: &egui::FullOutput, label: &str) -> egui::Rect {
    out.shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::epaint::Shape::Text(t) if t.galley.job.text.contains(label) => {
                Some(t.visual_bounding_rect())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing {label:?} in:\n{}", painted(out)))
}

#[test]
fn dashboard_lists_the_largest_apps() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    ctx.all_styles_mut(|s| s.interaction.tooltip_delay = 0.);
    let size = [1120., 1600.];
    let mut show = |list: Option<ProcessList>, events| {
        if let Some(list) = list {
            tx.send(Message::Scan(list)).unwrap();
        }
        frame(&ctx, &mut app, size, events);
        frame(&ctx, &mut app, size, vec![]);
        frame(&ctx, &mut app, size, vec![])
    };
    tx.send(Message::Sample(Box::new(status(1, 1)))).unwrap();
    assert!(painted(&show(None, vec![])).contains("Waiting for a process scan"));
    // The daemon has not finished its first scan.
    let mut early = scan(0);
    early.age = None;
    assert!(painted(&show(Some(early), vec![])).contains("Waiting for a process scan"));
    let mut empty = scan(0);
    empty.apps = Default::default();
    assert!(painted(&show(Some(empty), vec![])).contains("No apps in the latest scan"));

    let mut list = scan(0);
    list.apps.apps = (0..7)
        .map(|i| AppTotal {
            name: Metric::Value(format!("{}{i}", "large".repeat(i + 1))),
            app_bytes: Metric::Value((100 + i as u64) << 20),
            estimate: i == 6,
            ..Default::default()
        })
        .collect();
    let out = show(Some(list), vec![]);
    let text = painted(&out);
    // The real totals, largest first. The two smallest are left out.
    let sizes = [
        "~106.0 MiB",
        "105.0 MiB",
        "104.0 MiB",
        "103.0 MiB",
        "102.0 MiB",
    ];
    let at: Vec<_> = sizes.iter().map(|s| place(&out, s)).collect();
    assert!(at.windows(2).all(|w| w[0].top() < w[1].top()), "{text}");
    assert!(!text.contains("101.0 MiB") && !text.contains("~105.0 MiB"));
    assert!(text.contains("~ Estimate."));
    // Names start at the edge of the card, whatever their length.
    let left = place(&out, "Largest apps").left();
    for i in 2..7 {
        let name = place(&out, &format!("large{i}"));
        assert!((name.left() - left).abs() < 2., "{name:?} starts at {left}");
        assert!((name.top() - at[6 - i].top()).abs() < 3., "beside its size");
    }
    let tip = |label: &str| vec![egui::Event::PointerMoved(place(&out, label).center())];
    assert!(painted(&show(None, tip("105.0 MiB"))).contains("File cache holds copies"));
    assert!(painted(&show(None, tip("~106.0 MiB"))).contains("all processes added up"));
    let mut many = scan(0);
    many.apps.truncated = true;
    assert!(painted(&show(Some(many), vec![])).contains("Some are missing"));
}

#[test]
fn ram_is_explained_above_monitoring() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    unfold(&ctx, "details");
    loaded(&tx, 5);
    frame(&ctx, &mut app, [1120., 1600.], vec![]);
    let out = frame(&ctx, &mut app, [1120., 1600.], vec![]);
    let top = |label| place(&out, label).top();
    assert!(top("Where did my RAM go?") < top("Pressure events"));
}

/// The reason comes from the daemon, and the terminal prints it too.
#[test]
fn a_change_of_pressure_is_shown_without_missing_glyphs() {
    use nerocore_engine::{config::Pressure, prediction::Forecast, pressure::Classifier};
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    unfold(&ctx, "details");
    let mut s = status(1, 1);
    let mut sample = s.latest.unwrap();
    sample.data.utilization_bps = Metric::Value(8000);
    let mut c = Classifier::default();
    let changed = (1..20)
        .map(|t| {
            sample.collected_at = Duration::from_secs(t);
            c.observe(
                &sample,
                sample.collected_at,
                Duration::from_secs(4),
                &Pressure::default(),
                Forecast::default(),
            )
        })
        .find(|a| a.changed)
        .unwrap();
    s.pressure = Some(changed);
    tx.send(Message::Sample(Box::new(s))).unwrap();
    frame(&ctx, &mut app, [1120., 1600.], vec![]);
    let text = painted(&frame(&ctx, &mut app, [1120., 1600.], vec![]));
    assert!(text.contains("Normal to Elevated."), "{text}");
    check_glyphs(&ctx, &text);
}

/// An app of two processes, a program of two processes that Linux does not
/// measure, and one process without an app.
fn refreshed(generation: u64) -> ProcessList {
    let mut list = scan(0);
    let row = |pid, name, exe, mib, app| {
        let mut r = processes::tests::row(pid, name, exe, Some(mib));
        r.data.app = app;
        r
    };
    let outside = Metric::Missing(Unavailable::Unsupported);
    // Positions in the list and the name of the app differ between scans.
    let unit = |unit: &str, mib: u64| AppTotal {
        unit: Some(unit.into()),
        app_bytes: Metric::Value(mib << 20),
        cache_bytes: Metric::Value(77 << 20),
        ..Default::default()
    };
    list.apps.apps = vec![unit("app-terminal.scope", 500 + generation)];
    if generation % 2 == 1 {
        list.apps.apps.insert(0, unit("app-new.scope", 900));
    }
    let at = Metric::Value((generation % 2) as u32);
    let build = 100 + generation * 300;
    list.rows = vec![
        row(10, "terminal", "/usr/bin/terminal", 200, at),
        row(11, "compiler", "/usr/bin/compiler", build, at),
        row(20, "panel", "/usr/bin/panel", 30, outside),
        row(21, "panel", "/usr/bin/panel", 20, outside),
        row(
            30,
            "gone",
            "/usr/bin/gone",
            10,
            Metric::Missing(Unavailable::ProcessExited),
        ),
    ];
    if generation % 2 == 1 {
        list.rows
            .push(row(40, "new", "/usr/bin/new", 5, Metric::Value(0)));
    }
    list.apps.finish(&mut list.rows);
    list
}

#[test]
fn groups_keep_their_state_when_the_data_refreshes() {
    use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
    let (mut app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    let size = [1600., 1000.];
    tx.send(Message::Sample(Box::new(status(1, 1)))).unwrap();
    app.page = 1;
    app.procs.group = true;
    let generation = std::cell::Cell::new(0);
    let refresh = || {
        tx.send(Message::Scan(refreshed(generation.get()))).unwrap();
        generation.set(generation.get() + 1);
    };
    refresh();
    let press = |app: &mut App, k| {
        frame(&ctx, app, size, vec![key(k, egui::Modifiers::NONE)]);
        painted(&frame(&ctx, app, size, vec![]))
    };
    frame(&ctx, &mut app, size, vec![]);
    let terminal = processes::GroupKey::Unit("app-terminal.scope".into());
    let text = press(&mut app, ArrowDown);
    assert_eq!(app.procs.selected_group, Some(terminal.clone()));
    for want in [
        "terminal  (2)",
        "500.0 MiB",
        "app-terminal.scope",
        "77.0 MiB",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    // A group offers no action.
    let actions = [
        "Terminate…",
        "shutdown…",
        "Protect application",
        "Create memory rule…",
    ];
    assert!(actions.iter().all(|a| !text.contains(a)), "{text}");
    press(&mut app, ArrowRight);
    assert!(app.procs.expanded.contains(&terminal));

    // The app moved in the list and has another name. It stays open and selected.
    refresh();
    let text = press(&mut app, egui::Key::F1);
    assert!(
        text.contains("compiler  (2)") && text.contains("501.0 MiB"),
        "{text}"
    );
    assert_eq!(app.procs.selected_group, Some(terminal.clone()));
    press(&mut app, ArrowDown);
    let compiler = app
        .procs
        .selected
        .expect("the first process of the open app");
    assert_eq!(compiler.pid, 11);
    refresh();
    let text = press(&mut app, egui::Key::F1);
    assert_eq!(app.procs.selected, Some(compiler));
    assert!(actions.iter().all(|a| text.contains(a)), "{text}");

    // Closing goes through the parent. The selection never gets lost.
    press(&mut app, ArrowLeft);
    assert_eq!(app.procs.selected_group, Some(terminal.clone()));
    assert_eq!(app.procs.selected, None);
    press(&mut app, ArrowLeft);
    assert!(app.procs.expanded.is_empty());
    press(&mut app, ArrowDown);
    let row = processes::tests::row(1, "", "/usr/bin/panel", None);
    let panel = processes::GroupKey::Program(val(row.data.executable).unwrap());
    assert_eq!(app.procs.selected_group, Some(panel));
    press(&mut app, ArrowDown);
    assert_eq!(
        app.procs.selected.unwrap().pid,
        30,
        "a process without an app"
    );
    press(&mut app, ArrowUp);
    assert_eq!(app.procs.selected, None);

    // A selected process in a closed group is found at its group.
    app.procs.selected = Some(compiler);
    press(&mut app, ArrowRight);
    assert!(app.procs.expanded.contains(&terminal));
    assert_eq!(app.procs.selected, Some(compiler));

    // The search and its result survive a refresh as well.
    app.procs.query = "comp".into();
    refresh();
    let text = press(&mut app, egui::Key::F1);
    assert!(text.contains("compiler  (1 of 2)"), "{text}");
    assert_eq!(app.procs.lines.len(), 2);
    while let Ok(job) = jobs.try_recv() {
        assert!(!matches!(job, Job::Action(_)));
    }
}

#[test]
fn clicking_a_group_selects_it_and_explains_its_memory() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    ctx.all_styles_mut(|s| s.interaction.tooltip_delay = 0.);
    // Narrow, so that the details are below the table.
    let size = [1000., 800.];
    tx.send(Message::Sample(Box::new(status(1, 1)))).unwrap();
    tx.send(Message::Scan(refreshed(0))).unwrap();
    app.page = 1;
    app.procs.group = true;
    frame(&ctx, &mut app, size, vec![]);
    let out = frame(&ctx, &mut app, size, vec![]);
    let measured = "File cache holds copies of files";
    assert!(!painted(&out).contains(measured));
    let hover = |app: &mut App, label: &str| {
        let at = egui::Event::PointerMoved(place(&out, label).center());
        frame(&ctx, app, size, vec![at]);
        frame(&ctx, app, size, vec![]);
        painted(&frame(&ctx, app, size, vec![]))
    };
    assert!(hover(&mut app, "500.0 MiB").contains(measured));
    assert!(hover(&mut app, "~50.0 MiB").contains("all processes added up"));
    assert!(!hover(&mut app, "terminal  (2)").contains(measured));
    let label = format!("{}  terminal  (2)", icon::CARET_RIGHT);
    click(&ctx, &mut app, &out, size, &label);
    let text = painted(&frame(&ctx, &mut app, size, vec![]));
    assert_eq!(app.procs.lines.len(), 5);
    assert!(text.contains("select the process") && text.contains(measured));
    assert!(text.contains("~10.0 MiB"), "a program with one process");
    // Without groups there is no group to show.
    app.procs.group = false;
    let text = painted(&frame(&ctx, &mut app, size, vec![]));
    assert!(!text.contains("select the process"), "{text}");
    assert!(text.contains("10.0 MiB") && !text.contains("~10.0 MiB"));
}

#[test]
fn dry_run_preview_shows_the_daemon_decision() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 5);
    frame(&ctx, &mut app, [1280., 900.], vec![]);
    let id = app.scan.as_ref().unwrap().rows[2].data.identity().unwrap();
    tx.send(Message::Result(Ok(Response::Decisions(vec![Decision {
        target: id,
        rule: Some("app2".into()),
        level: Level::Normal,
        available_bytes: Some(1 << 30),
        rss_bytes: Some(1 << 20),
        stage: nerocore_engine::recovery::Stage::Observation,
        action: Some(nerocore_engine::rules::Action::Release),
        risk: String::new(),
        reason: "Pressure is stale, uncertain or sufficient headroom remains".into(),
        eligible: false,
        dry_run: true,
    }]))))
    .unwrap();
    app.page = 2;
    frame(&ctx, &mut app, [1280., 4000.], vec![]);
    let text = painted(&frame(&ctx, &mut app, [1280., 4000.], vec![]));
    for want in [
        "app2 (102)",
        "Ask to release memory",
        "Not now",
        "Pressure is stale, uncertain or sufficient headroom remains",
    ] {
        assert!(text.contains(want), "missing {want:?}");
    }
}

#[test]
fn a_new_window_leaves_room_for_the_panels() {
    let fit = |w: f32, h: f32| fitting(WINDOW.into(), Vec2::new(w, h));
    // The start buttons of the welcome screen were under the panel of KDE.
    assert_eq!(fit(1280., 800.), Some(Vec2::new(1120., 690.)));
    assert_eq!(fit(1366., 768.), Some(Vec2::new(1120., 658.)));
    assert_eq!(fit(960., 540.), Some(Vec2::new(960., 480.)));
    assert_eq!(fit(1920., 1080.), None);
    assert_eq!(fit(0., 0.), None);
}

/// On GNOME and KDE the guard reaches only some of the open apps.
#[cfg(target_os = "linux")]
#[test]
fn the_guard_says_which_open_apps_it_reaches() {
    use nerocore_platform::reach::{App as Open, How, Reach};
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 5);
    app.page = 2;
    frame(&ctx, &mut app, [1280., 4000.], vec![]);
    let open = |name: &str, how| Open {
        name: name.into(),
        how,
    };
    let apps = vec![open("Files", How::OutOfReach), open("Maps", How::CanEnd)];
    automation::set_reach(&ctx, Reach { apps });
    let text = painted(&frame(&ctx, &mut app, [1280., 4000.], vec![]));
    for want in [
        "It could end 1 of your 2 running apps now",
        "Files. They were not started",
    ] {
        assert!(text.contains(want), "missing {want:?}");
    }
}

#[test]
fn freeze_guard_is_shown_and_turning_it_on_is_confirmed() {
    let (mut app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 5);
    let mut live = status(1, 2);
    live.guard = nerocore_ipc::GuardStatus {
        unavailable: Some("No open app runs in its own systemd scope".into()),
        swap_percent: 10,
        stopped: Some("The freeze guard reached its limit".into()),
        lock_warning: Some("The memory lock limit is 64 KiB".into()),
        last: Some(Record {
            unix_seconds: wall() - 90,
            event: Event::Guard {
                target: ProcessIdentity {
                    pid: 4321,
                    start_ticks: 9,
                },
                kill: true,
                outcome: nerocore_ipc::Outcome::Succeeded,
                processes: 1,
            },
            level: nerocore_engine::pressure::Level::Emergency,
            before_bytes: Some(100 << 20),
            available_bytes: Some(900 << 20),
            utilization_bps: None,
        }),
        ..Default::default()
    };
    tx.send(Message::Sample(Box::new(live))).unwrap();
    app.page = 2;
    frame(&ctx, &mut app, [1280., 4000.], vec![]);
    let text = painted(&frame(&ctx, &mut app, [1280., 4000.], vec![]));
    for want in [
        "Freeze guard",
        "Turn on the freeze guard",
        "unsaved work in that application is lost",
        // 4% and 2% of the 16 GiB in the test sample.
        "close below 655.4 MiB and kill below 327.7 MiB available",
        "Unavailable: No open app runs in its own systemd scope",
        "Holding back: The freeze guard reached its limit",
        "The memory lock limit is 64 KiB",
        "PID 4321",
        "Kill",
        "1m ago",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    while jobs.try_recv().is_ok() {}
    let mut on = app.saved.clone();
    on.guard.enabled = true;
    app.submit(on);
    assert!(jobs.try_recv().is_err(), "nothing sent before confirmation");
    let Some(dialogs::Dialog::Save { changes, .. }) = &app.dialog else {
        panic!("turning the guard on needs confirmation")
    };
    assert!(changes[0].contains("freeze guard"), "{changes:?}");
    frame(&ctx, &mut app, [1280., 1000.], vec![]);
    let text = painted(&frame(&ctx, &mut app, [1280., 1000.], vec![]));
    assert!(text.contains("The freeze guard does not"), "{text}");
}

#[test]
fn recording_incidents_is_explained_and_confirmed() {
    let (mut app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 5);
    app.page = 4;
    app.prefs.tab = 2;
    frame(&ctx, &mut app, [1280., 4000.], vec![]);
    let text = painted(&frame(&ctx, &mut app, [1280., 4000.], vec![]));
    for want in [
        "Record what happens during memory shortages",
        "Stores the names of your largest and fastest growing apps on this computer",
        "nerocore incidents delete",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    assert!(!app.draft.incidents.enabled);
    while jobs.try_recv().is_ok() {}
    let mut on = app.saved.clone();
    on.incidents.enabled = true;
    app.submit(on);
    assert!(jobs.try_recv().is_err(), "nothing sent before confirmation");
    let Some(dialogs::Dialog::Save { changes, .. }) = &app.dialog else {
        panic!("storing app names needs confirmation")
    };
    assert!(changes[0].contains("names"), "{changes:?}");
}

#[test]
fn other_killers_and_kernel_kills_are_shown() {
    use nerocore_engine::{killers::Killer, metrics::Unavailable};
    let page = |page, killers: Option<nerocore_ipc::KillerStatus>| {
        let (mut app, tx, _jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        if let Some(killers) = killers {
            loaded(&tx, 5);
            let mut live = status(1, 6);
            live.latest.as_mut().unwrap().data.oom_kills_total = Metric::Value(4);
            live.killers = killers;
            tx.send(Message::Sample(Box::new(live))).unwrap();
            let mut history = HistoryPage {
                enabled: true,
                ..Default::default()
            };
            history.events.push_back(Record {
                unix_seconds: wall() - 130,
                event: Event::KernelKills { count: 3 },
                level: Level::Normal,
                before_bytes: None,
                available_bytes: Some(2 << 30),
                utilization_bps: None,
            });
            tx.send(Message::History(history)).unwrap();
        }
        app.page = page;
        frame(&ctx, &mut app, [1280., 4000.], vec![]);
        painted(&frame(&ctx, &mut app, [1280., 4000.], vec![]))
    };
    let known = nerocore_ipc::KillerStatus {
        tools: Metric::Value(vec![Killer::SystemdOomd, Killer::Nohang]),
        kernel_kills: Metric::Value(3),
        last_kernel_kill: Some(wall() - 130),
    };
    let text = page(2, Some(known.clone()));
    for want in [
        "Other out-of-memory killers",
        "systemd-oomd and nohang are also running",
        "3 of them while NeroCore was running",
        "Last seen: 2m ago",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    let text = page(3, Some(known));
    for want in ["Processes ended by Linux", "3 processes", "2m ago"] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    assert!(page(2, None).contains("Unknown while the daemon is offline"));
    let elsewhere = nerocore_ipc::KillerStatus {
        tools: Metric::Missing(Unavailable::Unsupported),
        kernel_kills: Metric::Missing(Unavailable::Unsupported),
        last_kernel_kill: None,
    };
    assert!(!page(2, Some(elsewhere)).contains("Other out-of-memory killers"));
}

#[test]
fn dialogs_render_with_their_warnings() {
    use dialogs::{Dialog, RuleEditor, RuleMode};
    use nerocore_engine::rules::Action;
    let (mut app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 5);
    frame(&ctx, &mut app, [1280., 1000.], vec![]);
    let target = processes::target(&app.scan.as_ref().unwrap().rows[0].data).unwrap();
    // The fixture's Unix paths are not absolute on Windows, which would show
    // the path error instead of the action warning checked below.
    let exe = if cfg!(windows) {
        r"C:\app\app0.exe"
    } else {
        "/usr/bin/app0"
    };
    let mut rule = RuleEditor::for_path(RuleMode::Add, Path::new(exe), &app.saved.policy);
    rule.rule.actions = vec![Action::Pause, Action::Close, Action::Enforce];
    rule.hard = Some(512);
    let cases: Vec<(Dialog, &[&str])> = vec![
        (
            Dialog::Act {
                target: target.clone(),
                name: "app0".into(),
                action: Action::Close,
                understood: false,
            },
            &[
                "Request graceful shutdown",
                "unsaved work",
                "rechecks the PID",
            ],
        ),
        (
            Dialog::Act {
                target,
                name: "app0".into(),
                action: Action::Terminate,
                understood: false,
            },
            &[
                "Terminate application",
                "I understand unsaved work will be lost",
            ],
        ),
        (
            Dialog::Rule(rule),
            &[
                "Create memory rule",
                "stays resident in RAM",
                "memory.max",
                "nerocore-*.scope",
                "pause and termination require explicit disposable status",
            ],
        ),
        (
            Dialog::Rule(RuleEditor::for_path(
                RuleMode::Draft(None),
                Path::new("/usr/bin/app0"),
                &app.saved.policy,
            )),
            &["Apply to draft", "advisory unless"],
        ),
        (
            Dialog::Save {
                base: app.saved.fingerprint(),
                config: Config::default(),
                changes: vec!["Allow automatic recovery".into()],
            },
            &["Confirm safety changes", "Allow automatic recovery"],
        ),
        (
            Dialog::Unprotect("/usr/bin/app0".into()),
            &["Remove protection"],
        ),
        (Dialog::Resume, &["Resume automation"]),
        (
            Dialog::Stop,
            &["Stop monitoring", "disconnects every client"],
        ),
        (
            Dialog::Restart,
            &["Restart monitoring", "Settings and history are kept"],
        ),
        (Dialog::Reset, &["Reset to defaults", "dry run"]),
    ];
    for (dialog, wants) in cases {
        app.dialog = Some(dialog);
        frame(&ctx, &mut app, [1280., 1000.], vec![]);
        let text = painted(&frame(&ctx, &mut app, [1280., 1000.], vec![]));
        for want in wants {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        assert!(app.dialog.is_some(), "dialogs stay open until answered");
        // Escape closes without acting.
        while jobs.try_recv().is_ok() {}
        frame(
            &ctx,
            &mut app,
            [1280., 1000.],
            vec![key(egui::Key::Escape, egui::Modifiers::NONE)],
        );
        assert!(app.dialog.is_none());
        assert!(jobs.try_recv().is_err(), "cancel sends nothing");
    }
}

#[test]
fn changing_settings_during_a_confirmation_cannot_overwrite_new_protection() {
    let (mut app, _, jobs) = harness();
    app.draft.automation.enabled = true;
    app.submit(app.draft.clone());
    let d = app.dialog.take().unwrap();
    let mut new = app.saved.clone();
    new.policy.protected.push("/apps/new".into());
    app.adopt(new);
    app.confirm(d);
    assert!(app.failed && jobs.try_recv().is_err());
    app.submit(app.draft.clone());
    assert!(app.failed && jobs.try_recv().is_err());
}

#[test]
fn budget_reply_cannot_follow_selection_or_executable_changes() {
    let (mut app, _, _) = harness();
    let list = scan(2);
    let t = processes::target(&list.rows[0].data).unwrap();
    app.procs.selected = list.rows[1].data.identity().ok();
    app.receive(Message::Scan(list));
    app.receive(Message::Budget(t.clone(), Default::default()));
    assert!(app.budget.is_none());
    app.procs.selected = Some(t.identity);
    app.receive(Message::Budget(t.clone(), Default::default()));
    assert_eq!(app.budget.take().unwrap().0, t.identity);
    app.scan.as_mut().unwrap().rows[0].data.executable = Metric::Value("/other".into());
    app.receive(Message::Budget(t, Default::default()));
    assert!(app.budget.is_none());
}

/// Heap accounting for memory budgets. Counters are per thread, so tests that
/// run in parallel do not disturb each other.
mod heap {
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        cell::Cell,
    };

    thread_local! {
        static LIVE: Cell<isize> = const { Cell::new(0) };
        static ALLOCATED: Cell<usize> = const { Cell::new(0) };
    }

    fn count(delta: isize) {
        let _ = LIVE.try_with(|n| n.set(n.get() + delta));
        if delta > 0 {
            let _ = ALLOCATED.try_with(|n| n.set(n.get() + delta.unsigned_abs()));
        }
    }

    /// Bytes allocated and not yet freed by this thread.
    pub fn live() -> isize {
        LIVE.with(Cell::get)
    }

    /// Bytes ever allocated by this thread, including reallocation growth.
    pub fn allocated() -> usize {
        ALLOCATED.with(Cell::get)
    }

    struct Counting;

    // SAFETY: every call is forwarded unchanged to the system allocator. The
    // counters are const-initialized thread locals without destructors, so
    // updating them never allocates or reenters the allocator.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
            let ptr = unsafe { System.alloc(layout) };
            if !ptr.is_null() {
                count(layout.size() as isize);
            }
            ptr
        }
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`'s contract.
            let ptr = unsafe { System.alloc_zeroed(layout) };
            if !ptr.is_null() {
                count(layout.size() as isize);
            }
            ptr
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: `ptr` came from this allocator with `layout`, which
            // forwarded the allocation to `System`.
            unsafe { System.dealloc(ptr, layout) };
            count(-(layout.size() as isize));
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            // SAFETY: `ptr` came from this allocator with `layout`, and the
            // caller upholds `GlobalAlloc::realloc`'s contract for `new_size`.
            let new = unsafe { System.realloc(ptr, layout, new_size) };
            if !new.is_null() {
                count(new_size as isize - layout.size() as isize);
            }
            new
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;
}

/// A frame as eframe runs it, with the window focused or not.
fn window_frame(ctx: &egui::Context, app: &mut App, focused: bool) -> egui::FullOutput {
    let mut input = egui::RawInput {
        max_texture_side: Some(ATLAS_SIDE),
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            [1400., 900.].into(),
        )),
        ..Default::default()
    };
    input.viewports.insert(
        egui::ViewportId::ROOT,
        egui::ViewportInfo {
            focused: Some(focused),
            ..Default::default()
        },
    );
    ctx.run(input, |ctx| {
        app.draw(ctx);
        app.release_memory(ctx);
    })
}

#[test]
fn caches_drop_once_per_pressure_episode_and_rebuild() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 500);
    let sequence = std::cell::Cell::new(5);
    let at = |level| {
        sequence.set(sequence.get() + 1);
        let mut s = status(1, sequence.get());
        s.pressure.as_mut().unwrap().level = level;
        Message::Sample(Box::new(s))
    };
    tx.send(at(Level::High)).unwrap();
    app.page = 1;
    window_frame(&ctx, &mut app, true);
    let before = painted(&window_frame(&ctx, &mut app, true));
    assert!(!app.procs.lines.is_empty());
    // In the foreground, High pressure keeps the caches.
    assert_eq!(app.release.drops, 0);
    // In the background, they are dropped once.
    window_frame(&ctx, &mut app, false);
    assert_eq!(app.release.drops, 1);
    assert!(app.procs.lines.is_empty());
    // The next frames rebuild the rows and the font atlas and draw the same.
    let rebuilt = window_frame(&ctx, &mut app, false);
    assert!(
        rebuilt
            .textures_delta
            .set
            .iter()
            .any(|(id, delta)| { *id == egui::TextureId::default() && delta.pos.is_none() }),
        "the entire font texture must be replaced"
    );
    let after = painted(&window_frame(&ctx, &mut app, false));
    assert!(!app.procs.lines.is_empty());
    assert_eq!(before, after);
    // Further frames in the same episode do not drop again.
    for _ in 0..20 {
        tx.send(at(Level::Critical)).unwrap();
        window_frame(&ctx, &mut app, false);
    }
    assert_eq!(app.release.drops, 1);
    // After pressure eases, a new episode may drop again.
    tx.send(at(Level::Elevated)).unwrap();
    window_frame(&ctx, &mut app, false);
    tx.send(at(Level::High)).unwrap();
    window_frame(&ctx, &mut app, false);
    assert_eq!(app.release.drops, 2);
}

/// Bytes the dashboard keeps and allocates per frame with full graph buffers.
/// A failure means memory use grew: find the cause before raising a budget.
#[test]
fn dashboard_memory_stays_within_budget() {
    const KIB: isize = 1 << 10;
    const MIB: isize = 1 << 20;
    // (processes, retained, allocated per frame), about 25% above the
    // measured baseline of 1.94 MiB, 7.20 MiB and 0.16 MiB per frame.
    let budgets = [(500, 2560 * KIB, 256 * KIB), (20_000, 9 * MIB, 256 * KIB)];
    for (rows, retained_budget, frame_budget) in budgets {
        let before = heap::live();
        let (mut app, tx, _jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        loaded(&tx, rows);
        frame(&ctx, &mut app, [1400., 900.], vec![]);
        // Fill every graph buffer to its limit, as after an hour of sampling.
        let now = wall();
        app.live = (0..3601).map(|i| (now - 3600 + i, 50.)).collect();
        for track in app.tracks.values_mut() {
            *track = (0..processes::POINTS as u64)
                .map(|i| (now - processes::POINTS as u64 + i, 64.))
                .collect();
        }
        assert_eq!(app.tracks.len(), processes::TRACKED);
        for page in (0..5).chain([0]) {
            app.page = page;
            frame(&ctx, &mut app, [1400., 900.], vec![]);
            frame(&ctx, &mut app, [1400., 900.], vec![]);
        }
        let start = heap::allocated();
        for _ in 0..10 {
            frame(&ctx, &mut app, [1400., 900.], vec![]);
        }
        let per_frame = ((heap::allocated() - start) / 10) as isize;
        let retained = heap::live() - before;
        eprintln!(
            "{rows} processes: {:.2} MiB retained, {:.2} MiB allocated per dashboard frame",
            retained as f64 / MIB as f64,
            per_frame as f64 / MIB as f64
        );
        assert!(
            retained <= retained_budget,
            "{rows} processes retain {retained} bytes"
        );
        assert!(
            per_frame <= frame_budget,
            "{rows} processes allocate {per_frame} bytes per frame"
        );
    }
}

/// Open a part of a page that is closed at first.
pub fn unfold(ctx: &egui::Context, id: &str) {
    ctx.data_mut(|d| d.insert_temp(look::fold_id(id), true));
}

pub fn check_glyphs(ctx: &egui::Context, text: &str) {
    let font = egui::FontId::proportional(14.);
    ctx.fonts_mut(|fonts| {
        // egui draws "?" for missing glyphs and reports "?" itself as missing.
        for ch in text.chars().filter(|c| !c.is_control() && *c != '?') {
            assert!(
                fonts.has_glyph(&font, ch),
                "missing glyph {ch:?} U+{:04X}",
                ch as u32
            );
        }
    });
}

#[test]
fn bundled_fonts_cover_all_icons_and_process_names() {
    let ctx = egui::Context::default();
    style(&ctx);
    let (mut app, _, _) = harness();
    frame(&ctx, &mut app, [1120., 764.], vec![]);
    let icons = [
        icon::APP_WINDOW,
        icon::ARROW_CLOCKWISE,
        icon::ARROW_LEFT,
        icon::ARROW_RIGHT,
        icon::CARET_DOWN,
        icon::CARET_RIGHT,
        icon::CARET_UP,
        icon::CHECK_CIRCLE,
        icon::CLOCK_COUNTER_CLOCKWISE,
        icon::GEAR_SIX,
        icon::LIGHTNING,
        icon::LOCK_SIMPLE,
        icon::LOCK_SIMPLE_OPEN,
        icon::MAGNIFYING_GLASS,
        icon::MOON,
        icon::PENCIL_SIMPLE,
        icon::PLUS,
        icon::QUESTION,
        icon::SHIELD_CHECK,
        icon::SQUARES_FOUR,
        icon::STACK,
        icon::SUN,
        icon::TRASH,
        icon::WARNING,
        icon::WARNING_CIRCLE,
        icon::X,
    ];
    check_glyphs(&ctx, &icons.concat());
    check_glyphs(&ctx, "·—–•…×~<%");
    for row in scan(500).rows {
        check_glyphs(&ctx, &processes::name(&row.data));
    }
}
