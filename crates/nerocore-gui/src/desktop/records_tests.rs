//! Every record here is made up and lies in a temporary folder.
use super::*;
use crate::desktop::tests::{check_glyphs, click, frame, harness, loaded, painted, status};
use nerocore_engine::{
    incidents::{Cause, End, FORMAT, Figures, Growth, Line, Sample, Start, Usage},
    metrics::Unavailable,
};
use std::fs;

const MIB: u64 = 1 << 20;
const SIZE: [f32; 2] = [1120., 3000.];

/// A shortage in which "zebra" grew, in another boot.
fn lines(id: u64, how: Option<How>) -> Vec<Line> {
    let v = Metric::Value;
    let mut lines = vec![Line::Start(Start {
        format: FORMAT,
        unix_seconds: id,
        cause: Cause::Pressure,
        boot_id: Some("another-boot".into()),
        daemon: "0.3.0".into(),
        total_bytes: v(16 << 30),
        swap_total_bytes: v(4 << 30),
    })];
    for i in 0..24 {
        lines.push(Line::Sample(Sample {
            unix_seconds: id + i * 5,
            level: if i < 12 {
                Level::High
            } else {
                Level::Emergency
            },
            available_bytes: v((1500 - i * 55) * MIB),
            swap_used_bytes: v(MIB),
            shared_bytes: v(300 * MIB),
        }));
    }
    let usage = |name: &str, mib: u64| Usage {
        name: Some(name.into()),
        app_bytes: mib * MIB,
        swap_bytes: Metric::Missing(Unavailable::Io),
        estimate: name == "shell",
    };
    lines.push(Line::Apps(Figures {
        unix_seconds: id + 110,
        error: None,
        partial: false,
        largest: vec![usage("zebra", 8192), usage("shell", 512)],
        growing: vec![Growth {
            name: Some("zebra".into()),
            grown_bytes: 3174 * MIB,
            seconds: 240,
            new: false,
            estimate: false,
        }],
    }));
    if let Some(how) = how {
        lines.push(Line::End(End {
            unix_seconds: id + 900,
            how,
        }));
    }
    lines
}

fn write(dir: &Path, id: u64, how: Option<How>) {
    let text: String = lines(id, how)
        .iter()
        .map(|l| serde_json::to_string(l).unwrap() + "\n")
        .collect();
    fs::write(storage::incident_path(dir, id), text).unwrap();
}

/// What the reader finds for these records, whose times count from 2026.
fn records(all: &[(u64, How)]) -> Records {
    let tmp = tempfile::tempdir().unwrap();
    for (id, how) in all {
        write(tmp.path(), T + id, Some(*how));
    }
    Records::read(tmp.path(), &Records::default(), || true)
}
const T: u64 = 1_797_949_800;

struct Window {
    app: App,
    ctx: egui::Context,
    tx: SyncSender<Message>,
    jobs: Receiver<Job>,
    asks: Receiver<Ask>,
}

impl Window {
    fn new(page: usize) -> Self {
        let (mut app, tx, jobs) = harness();
        let (records, asks) = mpsc::sync_channel(4);
        app.client.records = records;
        app.page = page;
        let ctx = egui::Context::default();
        style(&ctx);
        tx.send(Message::Sample(Box::new(status(1, 1)))).unwrap();
        Self {
            app,
            ctx,
            tx,
            jobs,
            asks,
        }
    }
    fn send(&self, records: Records) {
        self.tx.send(Message::Records(records)).unwrap();
    }
    fn draw(&mut self) -> egui::FullOutput {
        frame(&self.ctx, &mut self.app, SIZE, vec![]);
        frame(&self.ctx, &mut self.app, SIZE, vec![])
    }
    fn text(&mut self) -> String {
        painted(&self.draw())
    }
    fn click(&mut self, label: &str) {
        let out = self.draw();
        click(&self.ctx, &mut self.app, &out, SIZE, label);
    }
}

fn row_label(record: &Records, i: usize, caret: &str) -> String {
    let e = &record.entries[i];
    format!("{caret}  {}  ·  {}", e.when, e.report.title())
}

#[test]
fn off_explains_the_feature_and_turning_it_on_is_confirmed() {
    let mut w = Window::new(3);
    assert!(w.text().contains("Reading the records"));
    w.send(Records::default());
    let text = w.text();
    assert!(text.contains("Recording is off. ") && text.contains("names of your largest"));
    while w.jobs.try_recv().is_ok() {}
    w.click("Turn on recording…");
    let text = w.text();
    for want in [
        "Turn on incident records",
        "affects your privacy",
        "stores the names of your largest",
        "nothing is sent anywhere",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    assert!(!text.contains("recovery more likely"), "{text}");
    let updates = |w: &Window| {
        let all = std::iter::from_fn(|| w.jobs.try_recv().ok());
        all.filter_map(|j| match j {
            Job::Action(Operation::Update {
                config, confirmed, ..
            }) => Some((config.incidents.enabled, confirmed)),
            _ => None,
        })
        .collect::<Vec<_>>()
    };
    assert!(updates(&w).is_empty(), "nothing before confirmation");
    w.click("Save changes");
    assert_eq!(updates(&w), [(true, true)]);

    // Other unsaved edits are not saved along with it.
    w.app.draft.history.retention_days = 3;
    w.app.turn_on_recording();
    assert!(updates(&w).is_empty() && w.app.dialog.is_none());
    assert!(w.app.draft.incidents.enabled && w.app.banner.contains("Save them"));
}

#[test]
fn an_empty_list_a_failed_read_and_damaged_files_are_told_apart() {
    let mut w = Window::new(3);
    w.app.saved.incidents.enabled = true;
    w.send(Records::default());
    let text = w.text();
    assert!(text.contains("No memory shortage has been recorded yet."));
    assert!(!text.contains("Turn on recording"));

    let tmp = tempfile::tempdir().unwrap();
    fs::write(storage::incident_path(tmp.path(), 5), "damaged").unwrap();
    w.send(Records::read(tmp.path(), &Records::default(), || true));
    assert!(w.text().contains("could not be read: 1"));
    let file = storage::incident_path(tmp.path(), 5);
    w.send(Records::read(&file, &Records::default(), || true));
    assert!(w.text().contains("The records could not be read: invalid"));
}

#[test]
fn one_record_opens_with_its_explanation() {
    let mut w = Window::new(3);
    w.app.saved.incidents.enabled = true;
    let data = records(&[(0, How::Restarted)]);
    w.send(data.clone());
    let text = w.text();
    assert!(text.contains("The PC restarted") && text.contains("lowest 235 MiB"));
    assert!(!text.contains("zebra"));
    w.click(&row_label(&data, 0, icon::CARET_RIGHT));
    let out = w.draw();
    let text = painted(&out);
    for want in [
        "zebra grew the most: 3.1 GiB in 4 minutes. The PC restarted before memory recovered.",
        "Largest apps at",
        "8.0 GiB",
        "~512 MiB",
        "Grew the most until then",
        "Lowest 235 MiB",
        "a likely cause, not proof",
        "A freeze, a crash, a reset and a power cut look the same",
        "Highest pressure",
        "Copy report",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    check_glyphs(&w.ctx, &text);
    // The line of the chart, without a gap.
    let lines = |out: &egui::FullOutput| {
        let line = |s: &&egui::epaint::ClippedShape| matches!(&s.shape, egui::Shape::LineSegment { stroke, .. } if stroke.width == 2. && stroke.color == w.app.p.blue);
        out.shapes.iter().filter(line).count()
    };
    assert_eq!(lines(&out), 23);
    w.click(&row_label(&data, 0, icon::CARET_DOWN));
    assert!(!w.text().contains("zebra"));
}

#[test]
fn many_records_show_the_newest_first() {
    let mut w = Window::new(3);
    let all: Vec<_> = (0..20).map(|i| (i * 86400, How::Recovered)).collect();
    let data = records(&all);
    assert_eq!(data.entries[0].report.id, T + 19 * 86400);
    w.send(data.clone());
    let count = |text: &str| text.matches("Memory recovered").count();
    let text = w.text();
    assert_eq!(count(&text), FIRST);
    assert!(text.contains(&data.entries[0].when) && text.contains("not recorded"));
    w.click("Show 15 older");
    assert_eq!(count(&w.text()), 20);
    // Opening an old one shows it, too.
    w.app.records.older = false;
    w.app.records.open = Some(T);
    assert!(w.text().contains("zebra"));
}

#[test]
fn both_themes_and_narrow_windows_show_the_whole_report() {
    for light in [false, true] {
        for size in [[640., 480.], [640., 3000.], [1600., 3000.]] {
            for page in [0, 3] {
                let mut w = Window::new(page);
                w.app.light = light;
                loaded(&w.tx, 5);
                w.send(records(&[(0, How::DaemonLost), (999, How::Unknown)]));
                w.app.records.open = Some(T);
                for _ in 0..30 {
                    frame(&w.ctx, &mut w.app, size, vec![]);
                }
                let out = frame(&w.ctx, &mut w.app, size, vec![]);
                check_glyphs(&w.ctx, &painted(&out));
                let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
                assert_eq!(delay, Duration::MAX, "page {page} keeps repainting");
            }
        }
    }
}

#[test]
fn the_dashboard_card_is_shown_once() {
    let card = "The PC restarted during a memory shortage";
    let mut w = Window::new(0);
    w.send(records(&[(0, How::Recovered), (1, How::DaemonStopped)]));
    assert!(!w.text().contains("See what happened"));

    let data = records(&[(0, How::DaemonLost), (100, How::Restarted)]);
    w.send(data.clone());
    let text = w.text();
    assert!(text.contains(card) && text.contains("zebra grew the most"));
    assert_eq!(text.matches("during a memory shortage").count(), 1);
    w.click("Dismiss");
    assert!(!w.text().contains("during a memory shortage"));
    let Ok(Ask::Dismiss(ids)) = w.asks.try_recv() else {
        panic!("the reader saves it")
    };
    // Also the older one, which would be next.
    assert_eq!(ids, [T + 100, T]);
    // Read just before the click.
    w.send(data);
    assert!(!w.text().contains("during a memory shortage"));
    assert_eq!(w.app.page, 0);

    // A new record is new.
    w.send(records(&[(100, How::Restarted), (200, How::Restarted)]));
    assert!(w.text().contains(card));
    w.click("See what happened");
    assert_eq!((w.app.page, w.app.records.open), (3, Some(T + 200)));
    assert!(w.text().contains("Copy report"));
    w.app.page = 0;
    assert!(!w.text().contains(card));
}

#[test]
fn the_copied_report_hides_names_unless_asked() {
    let mut w = Window::new(3);
    w.send(records(&[(0, How::Restarted)]));
    w.app.records.open = Some(T);
    let copy = |w: &mut Window| {
        let out = w.draw();
        let at = |label: &str| {
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == label => {
                    Some(t.pos + t.galley.size() / 2.)
                }
                _ => None,
            })
        };
        let pos = at("Copy report").unwrap();
        let mut copied = Vec::new();
        for pressed in [true, false] {
            let event = egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            let events = vec![egui::Event::PointerMoved(pos), event];
            let out = frame(&w.ctx, &mut w.app, SIZE, events);
            copied.extend(
                out.platform_output
                    .commands
                    .into_iter()
                    .filter_map(|c| match c {
                        egui::OutputCommand::CopyText(t) => Some(t),
                        _ => None,
                    }),
            );
        }
        assert_eq!(copied.len(), 1);
        copied.remove(0)
    };
    let text = copy(&mut w);
    assert!(text.contains("App 1 grew the most") && text.contains(" UTC)"));
    assert!(!text.contains("zebra") && !text.contains("shell"), "{text}");
    assert!(w.app.banner.contains("without app names"));
    w.click("Hide app names");
    let text = copy(&mut w);
    assert!(text.contains("zebra grew the most"), "{text}");
    assert!(w.app.banner.contains("contains app names"));
}

#[test]
fn only_records_that_can_change_are_read_again() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write(dir, T, Some(How::Restarted));
    let asked = std::cell::Cell::new(0);
    let runs = || {
        asked.set(asked.get() + 1);
        true
    };
    let first = Records::read(dir, &Records::default(), runs);
    // No answer of the daemon is needed for a finished one.
    let second = Records::read(dir, &first, runs);
    assert!(Arc::ptr_eq(&first.entries[0], &second.entries[0]));
    assert_eq!((&first, asked.get()), (&second, 1));

    // Without an end, but of an earlier boot.
    write(dir, T + 1, None);
    let third = Records::read(dir, &second, runs);
    #[cfg(target_os = "linux")]
    assert_eq!(third.entries[0].report.ended, Some(How::Restarted));
    assert_ne!(second, third);
    // The daemon starts and adds its verdict.
    write(dir, T + 1, Some(How::Restarted));
    let fourth = Records::read(dir, &third, runs);
    assert!(fourth.entries[0].report.complete);
    fs::remove_file(storage::incident_path(dir, T)).unwrap();
    assert_eq!(Records::read(dir, &fourth, runs).entries.len(), 1);
}

#[test]
fn a_dismissed_card_stays_away_after_the_window_was_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("incidents");
    fs::create_dir(&dir).unwrap();
    write(&dir, T, Some(How::Restarted));
    let open = || {
        let (tx, rx) = mpsc::sync_channel(12);
        let none = tmp.path().join("none");
        let asks = watch(egui::Context::default(), dir.clone(), none, tx);
        (asks, rx)
    };
    let next = |rx: &Receiver<Message>| match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Message::Records(r)) => r,
        _ => panic!("no records"),
    };
    let (asks, rx) = open();
    let shown = next(&rx);
    assert!(shown.untold().is_some());
    asks.send(Ask::Dismiss(shown.told())).unwrap();
    // The reader ends with the window, after it has saved.
    drop(asks);
    while !matches!(
        rx.recv_timeout(Duration::from_secs(10)),
        Err(RecvTimeoutError::Disconnected)
    ) {}
    let (_asks, rx) = open();
    let shown = next(&rx);
    assert_eq!(shown.entries.len(), 1);
    assert!(shown.untold().is_none());
}

#[test]
fn the_chart_has_round_steps_and_leaves_gaps() {
    let at = |t, mib: u64| Point {
        unix_seconds: t,
        level: Level::High,
        available_bytes: Some(mib * MIB),
    };
    assert_eq!(axis(&[at(0, 900), at(5, 200)]), 1024 * MIB);
    assert_eq!(axis(&[at(0, 1025)]), 2048 * MIB);
    assert_eq!(axis(&[]), 64 * MIB);
    let every = |s: u64| (0..9).map(|i| at(i * s, 1)).collect::<Vec<_>>();
    assert_eq!(gap(&every(5)), 30);
    assert_eq!(gap(&every(40)), 160);
}
