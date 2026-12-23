use super::*;
use crate::desktop::tests::{click, frame, harness, key, loaded, painted, status};
use nerocore_engine::breakdown::{Figures, RamFolder, breakdown};

const TALL: [f32; 2] = [1120., 1600.];
const HOME: &str = "/home/someone/.cache/ram";

pub fn figures() -> Figures {
    let v = |mib: u64| Metric::Value(mib << 20);
    Figures {
        mem_total: 16_000 << 20,
        anon_pages: v(6000),
        cached: v(5000),
        buffers: v(100),
        shmem: v(2000),
        s_reclaimable: v(300),
        s_unreclaim: v(400),
        kernel_stack: v(0),
        page_tables: v(0),
        sec_page_tables: v(0),
        percpu: v(0),
        zswap: v(1),
        zram: v(0),
        mem_free: v(1000),
        mem_available: v(4000),
        free_lists: v(0),
        graphics: v(700),
        hugetlb: v(0),
    }
}

pub fn report(f: &Figures) -> Box<Report> {
    let folder = |path: &str, mib: u64| RamFolder {
        path: path.into(),
        bytes: mib << 20,
    };
    Box::new(Report {
        memory: breakdown(f),
        folders: Metric::Value(RamFolders {
            largest: vec![
                folder("/tmp", 900),
                folder(HOME, 800),
                folder("/dev/shm", 200),
                folder("/run", 50),
                folder("/run/user/1000", 40),
                folder("/sixth", 30),
            ],
            omitted: 2,
            unchecked: 1,
        }),
    })
}

fn answer(f: &Figures) -> Message {
    Message::Memory(Instant::now(), Some(Metric::Value(report(f))))
}

struct Test {
    app: App,
    tx: std::sync::mpsc::SyncSender<Message>,
    jobs: Receiver<Job>,
    ctx: egui::Context,
}

/// Connected, on the Dashboard, without a memory answer yet.
fn connected() -> Test {
    let (app, tx, jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    crate::desktop::tests::unfold(&ctx, "ram");
    tx.send(Message::Sample(Box::new(status(1, 1)))).unwrap();
    Test { app, tx, jobs, ctx }
}

impl Test {
    fn show(&mut self) -> String {
        frame(&self.ctx, &mut self.app, TALL, vec![]);
        painted(&frame(&self.ctx, &mut self.app, TALL, vec![]))
    }
    fn send(&mut self, m: Message) -> String {
        self.tx.send(m).unwrap();
        self.show()
    }
    fn press(&mut self, k: egui::Key) -> String {
        frame(
            &self.ctx,
            &mut self.app,
            TALL,
            vec![key(k, egui::Modifiers::NONE)],
        );
        self.show()
    }
    /// The requests for memory since the last call.
    fn asked(&self) -> Vec<bool> {
        self.jobs
            .try_iter()
            .filter_map(|j| match j {
                Job::Memory { soon } => Some(soon),
                _ => None,
            })
            .collect()
    }
    /// Let the last request or answer be this long ago.
    fn wait(&mut self, seconds: u64) {
        self.app.ram.last = Instant::now().checked_sub(Duration::from_secs(seconds));
        assert!(self.app.ram.last.is_some());
    }
}

#[test]
fn every_group_has_a_name_a_size_and_a_share() {
    for light in [false, true] {
        let mut t = connected();
        t.app.light = light;
        let text = t.send(answer(&figures()));
        for want in [
            "Where did my RAM go?",
            "It is given back when apps need RAM.",
            "5.86 GiB",
            "37.5%",
            // A small group is not shown as zero.
            "1.0 MiB",
            "<0.1%",
        ] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        for g in &t.app.ram.report.as_ref().unwrap().1.memory.groups {
            assert!(text.contains(g.kind.label()), "missing {:?}", g.kind);
        }
        // The titles show the same as the cards at the top: 4000 of 16000 MiB.
        for want in [
            "In use",
            "11.72 GiB",
            "75.0%",
            "Available",
            "3.91 GiB",
            "25.0%",
        ] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        assert!(!text.contains(HOME), "paths are shown on request only");
    }
}

#[test]
fn a_group_without_a_size_shows_the_reason() {
    let mut t = connected();
    t.app.ram.open = Some(Kind::CompressedSwap);
    let denied = Metric::Missing(Unavailable::PermissionDenied);
    let f = Figures {
        zswap: denied,
        zram: denied,
        shmem: Metric::Missing(Unavailable::Unsupported),
        ..figures()
    };
    let text = t.send(answer(&f));
    assert!(text.contains("No permission"), "{text}");
    assert!(text.contains("Not reported"), "{text}");
    assert!(text.contains("counted as Other."), "{text}");
    t.app.ram.open = Some(Kind::Other);
    let text = t.show();
    assert!(
        text.contains("does not report Shmem, Zswap, zram."),
        "{text}"
    );
    assert!(text.contains("700.0 MiB of it is reported by graphics drivers."));
    assert!(!text.contains("huge pages"), "nothing is said about zero");
}

#[test]
fn labels_are_not_cut_in_any_window_width() {
    let find = |out: &egui::FullOutput, label: &str| {
        out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text.ends_with(label) => {
                Some((t.galley.elided, t.pos.x, t.pos.x + t.galley.size().x))
            }
            _ => None,
        })
    };
    let mut columns = [false; 2];
    // 640 is the narrowest window. The others are around each layout change.
    for width in [
        640., 700., 900., 959., 960., 1000., 1073., 1074., 1080., 1120., 1920.,
    ] {
        let mut t = connected();
        t.tx.send(answer(&figures())).unwrap();
        frame(&t.ctx, &mut t.app, [width, 2000.], vec![]);
        let out = frame(&t.ctx, &mut t.app, [width, 2000.], vec![]);
        for g in &report(&figures()).memory.groups {
            let (cut, left, right) = find(&out, g.kind.label()).expect("every label is drawn");
            assert!(!cut, "{:?} is cut at {width}", g.kind);
            assert!(left > 0. && right < width, "{:?} at {width}", g.kind);
        }
        let x = |k: Kind| find(&out, k.label()).unwrap().1;
        columns[usize::from(x(Kind::Apps) != x(Kind::Free))] = true;
    }
    assert_eq!(columns, [true; 2], "one and two columns were both tested");
}

#[test]
fn rows_open_with_the_keyboard_and_the_mouse() {
    let mut t = connected();
    t.send(answer(&figures()));
    let row = |k: Kind| egui::Id::new(("ram", k));
    let focus = |t: &Test| t.ctx.memory(|m| m.focused());
    for _ in 0..60 {
        if focus(&t) == Some(row(Kind::Apps)) {
            break;
        }
        t.press(egui::Key::Tab);
    }
    assert_eq!(
        focus(&t),
        Some(row(Kind::Apps)),
        "Tab reaches the first row"
    );
    let text = t.press(egui::Key::Enter);
    assert!(text.contains(Kind::Apps.explanation()), "{text}");
    t.press(egui::Key::Tab);
    let text = t.press(egui::Key::Enter);
    // Closing the row above did not move the focus.
    assert_eq!(focus(&t), Some(row(Kind::SharedMemory)));
    assert!(!text.contains(Kind::Apps.explanation()));
    for want in [
        Kind::SharedMemory.explanation(),
        "/tmp",
        "900.0 MiB",
        HOME,
        "/run/user/1000",
        "Smaller folders not shown: 3.",
        "Folders that could not be checked: 1.",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    assert!(!text.contains("/sixth"));
    let text = t.press(egui::Key::Enter);
    assert!(!text.contains(HOME), "Enter closes the row again");

    frame(&t.ctx, &mut t.app, TALL, vec![]);
    let out = frame(&t.ctx, &mut t.app, TALL, vec![]);
    let label = format!("{}  {}", icon::CARET_RIGHT, Kind::FileCache.label());
    click(&t.ctx, &mut t.app, &out, TALL, &label);
    assert_eq!(t.app.ram.open, Some(Kind::FileCache));
}

#[test]
fn the_bar_opens_the_nearest_group() {
    let mut t = connected();
    t.send(answer(&figures()));
    let out = frame(&t.ctx, &mut t.app, TALL, vec![]);
    let fill = t.app.p.ram(Kind::CompressedSwap);
    // The segment is the tallest rectangle in the colour of the group.
    let at = out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.fill == fill => Some(r.rect),
            _ => None,
        })
        .max_by(|a, b| a.height().total_cmp(&b.height()))
        .unwrap();
    assert!(at.width() >= MIN_SEGMENT - 0.01, "{at:?}");
    for pressed in [true, false] {
        let press = egui::Event::PointerButton {
            pos: at.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let events = vec![egui::Event::PointerMoved(at.center()), press];
        frame(&t.ctx, &mut t.app, TALL, events);
    }
    assert_eq!(t.app.ram.open, Some(Kind::CompressedSwap));
}

#[test]
fn states_without_current_figures_are_named() {
    let offline = || Message::Offline("Daemon unavailable.".into());
    let mut t = connected();
    assert!(t.show().contains("Measuring…"));
    assert!(
        t.send(offline())
            .contains("Shown when the monitoring daemon is connected.")
    );

    let mut t = connected();
    let text = t.send(Message::Memory(Instant::now(), None));
    assert!(text.contains("The daemon did not answer. Trying again."));
    let failed = Some(Metric::Missing(Unavailable::Io));
    let text = t.send(Message::Memory(Instant::now(), failed));
    assert!(text.contains("could not measure this (Io)"), "{text}");
    // One failure does not remove figures that are still recent.
    t.send(answer(&figures()));
    let text = t.send(Message::Memory(Instant::now(), None));
    assert!(
        text.contains("37.5%") && !text.contains("Measured"),
        "{text}"
    );
    t.app.ram.report.as_mut().unwrap().0 -= Duration::from_secs(30);
    let text = t.show();
    assert!(text.contains("Measured 30s ago."), "{text}");
    assert!(text.contains("37.5%"), "{text}");
    let text = t.send(offline());
    assert!(text.contains("Last observed, not current."), "{text}");
    // A restarted daemon continues with the same figures until they are old.
    t.send(answer(&figures()));
    let text = t.send(Message::Sample(Box::new(status(2, 1))));
    assert!(text.contains("37.5%") && text.contains("It is given back"));
}

#[test]
fn an_unsupported_system_is_not_asked_again() {
    let mut t = connected();
    t.show();
    assert_eq!(t.asked(), [true]);
    let unsupported = || Some(Metric::Missing(Unavailable::Unsupported));
    let text = t.send(Message::Memory(Instant::now(), unsupported()));
    assert!(text.contains("Not available on this system."), "{text}");
    t.wait(60);
    t.show();
    assert!(t.asked().is_empty());
    // The user or a new daemon can change that.
    t.press(egui::Key::F5);
    assert_eq!(t.asked(), [true]);
    t.send(Message::Memory(Instant::now(), unsupported()));
    t.wait(60);
    t.send(Message::Sample(Box::new(status(2, 1))));
    assert_eq!(t.asked(), [true]);
}

#[test]
fn requests_are_sent_only_for_a_visible_dashboard() {
    let mut t = connected();
    for page in 1..5 {
        t.app.page = page;
        t.show();
        assert!(t.asked().is_empty(), "page {page} asks");
    }
    t.app.page = 0;
    let minimized = |t: &mut Test, minimized| {
        let mut input = egui::RawInput::default();
        input.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                minimized: Some(minimized),
                ..Default::default()
            },
        );
        let _ = t.ctx.run(input, |ctx| t.app.draw(ctx));
    };
    minimized(&mut t, true);
    assert!(t.asked().is_empty(), "a minimized window asks");
    minimized(&mut t, false);
    assert_eq!(t.asked(), [true], "the first answer is needed soon");
    // One request at a time, even when the daemon is slow.
    t.wait(60);
    t.show();
    assert!(t.asked().is_empty());
    t.send(answer(&figures()));
    assert!(t.asked().is_empty(), "too early");
    t.wait(6);
    t.show();
    assert_eq!(t.asked(), [false], "later answers come with a poll");
    t.send(answer(&figures()));
    t.press(egui::Key::F5);
    assert!(t.asked().is_empty(), "F5 does not go below the limit");
    t.wait(6);
    t.app.saved.ui.low_resource = true;
    t.show();
    assert_eq!(t.asked(), [true], "F5 is remembered");
    t.send(answer(&figures()));
    t.wait(6);
    t.show();
    assert!(t.asked().is_empty(), "low-resource mode asks less often");
    t.wait(16);
    t.show();
    assert_eq!(t.asked(), [false]);
    t.send(answer(&figures()));
    t.wait(60);
    t.send(Message::Offline("Daemon unavailable.".into()));
    assert!(t.asked().is_empty(), "offline");
}

#[test]
fn small_segments_stay_visible_and_the_bar_is_full() {
    let v = Metric::Value;
    let b = breakdown(&Figures {
        mem_total: 1 << 34,
        anon_pages: v(1 << 33),
        cached: v(4096),
        buffers: v(0),
        shmem: v(4096),
        s_reclaimable: v(1),
        s_unreclaim: v(1 << 20),
        mem_free: v(1 << 32),
        ..Default::default()
    });
    for width in [40., 480., 2000.] {
        let s = segments(&b, width);
        // No segment for the empty file cache or the unknown compressed swap.
        let kinds: Vec<_> = s.iter().map(|s| s.0).collect();
        assert_eq!(
            kinds,
            [
                Kind::Apps,
                Kind::SharedMemory,
                Kind::Kernel,
                Kind::Other,
                Kind::Free,
                Kind::KernelReclaimable,
            ]
        );
        assert!(
            s.iter().all(|(_, x)| x.span() >= MIN_SEGMENT - 0.01),
            "{s:?}"
        );
        assert!(
            s.windows(2)
                .all(|w| (w[1].1.min - w[0].1.max - GAP).abs() < 0.01)
        );
        assert!(
            s[0].1.min == 0. && (s[5].1.max - width).abs() < 0.01,
            "{s:?}"
        );
    }
    let s = segments(&b, 2000.);
    assert!((s[0].1.span() / s[4].1.span() - 2.).abs() < 0.01);
    assert!(segments(&b, 20.).is_empty(), "no room");
    assert!(segments(&breakdown(&Figures::default()), 500.).is_empty());
}

/// Distance between two colours in OKLab, times 100, for full colour vision
/// and with red or green blindness (Machado, Oliveira and Fernandes, 2009).
fn distances(a: Color, b: Color) -> [f32; 3] {
    const VISION: [[[f32; 3]; 3]; 3] = [
        [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        [
            [0.152286, 1.052583, -0.204868],
            [0.114503, 0.786281, 0.099216],
            [-0.003882, -0.048116, 1.051998],
        ],
        [
            [0.367322, 0.860646, -0.227968],
            [0.280085, 0.672501, 0.047413],
            [-0.011820, 0.042940, 0.968881],
        ],
    ];
    let times = |m: &[[f32; 3]; 3], v: [f32; 3]| {
        m.map(|row| (row[0] * v[0] + row[1] * v[1] + row[2] * v[2]).max(0.))
    };
    let lab = |c: Color, vision: &[[f32; 3]; 3]| {
        let c = egui::Rgba::from(c);
        let seen = times(vision, [c.r(), c.g(), c.b()]);
        let [l, m, s] = times(
            &[
                [0.412_221_46, 0.536_332_55, 0.051_445_995],
                [0.211_903_5, 0.680_699_5, 0.107_396_96],
                [0.088_302_46, 0.281_718_85, 0.629_978_7],
            ],
            seen,
        )
        .map(f32::cbrt);
        [
            0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
            1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
            0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
        ]
    };
    VISION.map(|v| {
        let (a, b) = (lab(a, &v), lab(b, &v));
        100. * (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
    })
}

/// The least of them.
pub fn distance(a: Color, b: Color) -> f32 {
    distances(a, b).into_iter().fold(f32::INFINITY, f32::min)
}

/// The first of them, for full colour vision.
pub fn seen(a: Color, b: Color) -> f32 {
    distances(a, b)[0]
}

#[test]
fn colours_stay_apart_for_colour_blind_users_in_both_themes() {
    for light in [false, true] {
        let p = Palette::new(light);
        for (i, a) in p.ram.iter().enumerate() {
            for b in &p.ram[..i] {
                let d = distance(*a, *b);
                assert!(d >= 8., "{a:?} and {b:?} differ by {d}");
            }
            assert!(distance(*a, p.card) >= 8., "{a:?} disappears in the card");
        }
    }
}

/// The worker against a daemon that answers in a temporary folder.
#[cfg(unix)]
#[test]
fn the_worker_answers_with_the_next_poll_or_at_once() {
    use nerocore_ipc::{Request, local::Endpoint, read_request, send_response};
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("runtime");
    let endpoint = Endpoint::bind(&dir).unwrap();
    let client = client::Client::new(egui::Context::default(), dir.clone(), dir.join("none"));
    let start = Instant::now();
    let (mut polls, mut answers) = (Vec::new(), Vec::new());
    let mut step = 0;
    while answers.len() < 3 {
        assert!(start.elapsed() < Duration::from_secs(20), "timed out");
        if endpoint.wait_readable(Duration::from_millis(20)).unwrap() {
            let mut stream = endpoint.accept().unwrap();
            let response = match read_request(&mut stream).unwrap() {
                Request::Status => {
                    polls.push(Instant::now());
                    Response::Status(Box::new(status(1, 1)))
                }
                // Like a daemon that does not know the request.
                Request::Memory if answers.len() == 2 => Response::Error("unknown".into()),
                Request::Memory => Response::Memory(Metric::Value(report(&figures()))),
                _ => Response::Error("not in this test".into()),
            };
            send_response(&mut stream, &response).unwrap();
        }
        for m in client.replies.try_iter() {
            if let Message::Memory(_, answer) = m {
                answers.push((answer.is_some(), Instant::now(), polls.len()));
            }
        }
        if step == answers.len() && !polls.is_empty() {
            // The first and last wait for the poll, the second does not.
            client.jobs.send(Job::Memory { soon: step == 1 }).unwrap();
            step += 1;
        }
    }
    assert_eq!(
        answers.iter().map(|a| a.0).collect::<Vec<_>>(),
        [true, true, false]
    );
    assert!(answers[1].1 - answers[0].1 < Duration::from_secs(1), "soon");
    assert!(
        answers[2].1 - answers[1].1 > Duration::from_secs(1),
        "deferred"
    );
    // No request adds a poll of its own unless it is urgent.
    assert_eq!(answers[2].2 - answers[1].2, 1);
}

#[test]
fn loaded_dashboard_includes_the_breakdown() {
    let (mut app, tx, _jobs) = harness();
    let ctx = egui::Context::default();
    style(&ctx);
    loaded(&tx, 5);
    frame(&ctx, &mut app, TALL, vec![]);
    assert!(app.ram.report.is_some(), "shared tests cover the card");
}
