//! Every record here is made up. Times are UTC unless a test says otherwise.
use super::*;
use crate::incidents::{End, FORMAT, Figures, Growth, KernelKills, Sample, Start};

/// 2026-12-22 14:30:00 UTC.
const T: u64 = 1_797_949_800;

fn v<T>(value: T) -> Metric<T> {
    Metric::Value(value)
}

fn start(cause: Cause) -> Line {
    Line::Start(Start {
        format: FORMAT,
        unix_seconds: T,
        cause,
        boot_id: Some("boot-a".into()),
        daemon: "0.3.0".into(),
        total_bytes: v(16 * GIB),
        swap_total_bytes: v(4 * GIB),
    })
}

fn sample(at: u64, level: Level, available_mib: u64, shared_mib: u64) -> Line {
    Line::Sample(Sample {
        unix_seconds: T + at,
        level,
        available_bytes: v(available_mib * MIB),
        swap_used_bytes: v(GIB),
        shared_bytes: v(shared_mib * MIB),
    })
}

/// Name and size in MiB.
type Large<'a> = &'a [(&'a str, u64)];
/// Name, growth in MiB, seconds and whether it is new.
type Growing<'a> = &'a [(&'a str, u64, u64, bool)];

fn apps(at: u64, largest: Large, growing: Growing) -> Line {
    Line::Apps(Figures {
        unix_seconds: T + at,
        error: None,
        partial: false,
        largest: largest
            .iter()
            .map(|(name, mib)| Usage {
                name: Some((*name).into()),
                app_bytes: mib * MIB,
                swap_bytes: v(0),
                estimate: false,
            })
            .collect(),
        growing: growing
            .iter()
            .map(|(name, mib, seconds, new)| Growth {
                name: Some((*name).into()),
                grown_bytes: mib * MIB,
                seconds: *seconds,
                new: *new,
                estimate: false,
            })
            .collect(),
    })
}

fn end(at: u64, how: How) -> Line {
    Line::End(End {
        unix_seconds: T + at,
        how,
    })
}

fn message(at: u64, by: Reporter, name: &str, limit: bool) -> Line {
    Line::Message(Message {
        unix_seconds: T + at,
        by,
        name: Some(name.into()),
        limit,
    })
}

fn kills(count: u64, while_down: bool) -> Line {
    Line::KernelKills(KernelKills {
        unix_seconds: T + 130,
        count,
        while_down,
    })
}

const READ: Line = Line::Journal(Journal { error: None });

fn report(lines: &[Line]) -> IncidentReport {
    IncidentReport::new(T, lines, outcome(lines, Some("boot-b"), false))
}

fn summary(lines: &[Line]) -> String {
    let r = report(lines);
    let all = format!("{} {}", r.summary(&utc), r.notes(&utc).join(" "));
    for word in ["caused", "because of firefox", "fault"] {
        assert!(!all.contains(word), "{all}");
    }
    r.summary(&utc)
}

fn has_note(lines: &[Line], text: &str) -> bool {
    report(lines).notes(&utc).iter().any(|n| n.contains(text))
}

/// Firefox grows until memory is gone. No end.
fn one_app() -> Vec<Line> {
    vec![
        start(Cause::Pressure),
        sample(0, Level::High, 1500, 300),
        apps(0, &[("firefox", 5100), ("code", 2100)], &[]),
        sample(60, Level::Critical, 700, 310),
        sample(120, Level::Emergency, 210, 300),
        apps(
            115,
            &[("firefox", 8200), ("code", 2150)],
            &[("firefox", 3174, 240, false), ("code", 50, 240, false)],
        ),
        sample(125, Level::Emergency, 220, 300),
    ]
}

fn with(mut lines: Vec<Line>, more: &[Line]) -> Vec<Line> {
    lines.extend_from_slice(more);
    lines
}

#[test]
fn one_growing_app_and_a_restart() {
    let lines = with(one_app(), &[end(900, How::Restarted), READ]);
    assert_eq!(
        summary(&lines),
        "Memory ran out at 14:32. firefox grew the most: 3.1 GiB in 4 minutes. \
         The PC restarted before memory recovered."
    );
    // The verdict's time is only when it was noticed.
    assert_eq!(report(&lines).last, T + 125);
    assert!(has_note(
        &lines,
        "The last entry is from 14:32:05. A freeze"
    ));
    assert!(has_note(&lines, "a likely cause, not proof"));
    assert!(has_note(&lines, "A reset can lose the last ones"));
    assert!(!summary(&lines).contains("freeze") && report(&lines).unfinished());
}

#[test]
fn slow_growth_in_many_apps_blames_none() {
    let names = ["a", "b", "c", "d", "e"];
    let at = |mib: u64| names.map(|n| (n, mib));
    // 20 MiB a minute each: little in five minutes, much in half an hour.
    let lines = [
        start(Cause::Pressure),
        sample(0, Level::High, 1500, 100),
        apps(0, &at(1000), &[]),
        apps(900, &at(1300), &names.map(|n| (n, 100, 300, false))),
        sample(1800, Level::Critical, 400, 100),
        apps(1800, &at(1600), &names.map(|n| (n, 100, 300, false))),
        sample(1900, Level::Elevated, 3000, 100),
        end(1960, How::Recovered),
        READ,
    ];
    let r = report(&lines);
    assert_eq!(r.evidence, Evidence::Several);
    assert_eq!(r.growing[0].seconds, 1800);
    assert_eq!(
        summary(&lines),
        "Memory almost ran out at 15:00. Several apps grew: a (600 MiB), b (600 MiB), \
         c (600 MiB) and 2 others. None of them stands out. Memory recovered at 15:01."
    );
    assert!(!r.unfinished());
}

#[test]
fn small_growth_and_steady_apps_are_called_weak_evidence() {
    let lines = [
        start(Cause::Pressure),
        sample(0, Level::High, 1500, 100),
        apps(0, &[("firefox", 6000)], &[("firefox", 200, 60, false)]),
        end(60, How::DaemonStopped),
    ];
    let text = summary(&lines);
    assert!(text.contains("Memory ran low at 14:30."), "{text}");
    assert!(
        text.contains("No app was seen to grow much. The largest was firefox with 5.9 GiB."),
        "{text}"
    );
    assert!(!has_note(&lines, "a likely cause"));
}

#[test]
fn a_full_tmpfs_is_told_apart_from_a_growing_app() {
    let filled = |app: Growing| {
        summary(&[
            start(Cause::Pressure),
            sample(0, Level::High, 1500, 1000),
            sample(120, Level::Emergency, 200, 5096),
            apps(115, &[("firefox", 2000)], app),
            end(500, How::Restarted),
        ])
    };
    let text = filled(&[]);
    assert!(
        text.starts_with(
            "Memory ran out at 14:32. Files in RAM and shared memory grew by 4.0 GiB in \
             2 minutes. This can be files in a folder such as /tmp. No app was seen to grow much."
        ),
        "{text}"
    );
    // The files count for the app that wrote them, too.
    let text = filled(&[("foot", 4100, 130, false)]);
    assert!(text.contains("foot grew the most: 4.0 GiB"), "{text}");
    assert!(text.contains("part of this can be files"), "{text}");
    // Full before the record started.
    let text = summary(&[
        start(Cause::Pressure),
        sample(0, Level::High, 1500, 7000),
        apps(0, &[("firefox", 2000)], &[]),
        end(500, How::Restarted),
    ]);
    assert!(text.contains("shared memory used 6.8 GiB"), "{text}");
}

#[test]
fn an_app_that_just_started_counts_from_zero() {
    let lines = [
        start(Cause::Pressure),
        sample(20, Level::Emergency, 100, 0),
        // The scan that shows it is a few seconds late.
        apps(5, &[("firefox", 2000)], &[]),
        apps(35, &[("rustc", 7000)], &[("rustc", 7000, 30, true)]),
        end(60, How::DaemonLost),
    ];
    let text = summary(&lines);
    assert!(
        text.contains("rustc grew the most: it started and reached 6.8 GiB within 30 seconds."),
        "{text}"
    );
    assert!(text.ends_with("before memory recovered. The PC kept running."));
    // Much later, it says nothing about the shortage.
    let late = with(
        lines[..3].to_vec(),
        &[apps(300, &[("rustc", 7000)], &[("rustc", 7000, 30, true)])],
    );
    assert!(!summary(&late).contains("rustc"));
}

#[test]
fn growth_that_was_gone_before_the_shortage_got_worse_is_left_out() {
    let lines = [
        start(Cause::Pressure),
        sample(0, Level::High, 1500, 0),
        apps(0, &[("rustc", 6000)], &[("rustc", 6000, 60, true)]),
        apps(600, &[("chrome", 7000)], &[("chrome", 5000, 200, false)]),
        sample(605, Level::Emergency, 100, 0),
    ];
    let r = report(&lines);
    let names: Vec<_> = r.growing.iter().map(|g| g.name.as_deref()).collect();
    assert_eq!(names, [Some("chrome")]);
}

#[test]
fn a_close_second_is_named() {
    let lines = [
        start(Cause::Pressure),
        sample(0, Level::Emergency, 100, 0),
        apps(
            0,
            &[("a", 5000)],
            &[("a", 2048, 100, false), ("b", 1536, 100, false)],
        ),
    ];
    let text = summary(&lines);
    assert!(
        text.contains("a grew the most: 2.0 GiB in 2 minutes. Next was b with 1.5 GiB."),
        "{text}"
    );
}

#[test]
fn missing_data_is_said_and_never_shown_as_zero() {
    let nothing = |error| {
        Line::Apps(Figures {
            unix_seconds: T,
            error,
            partial: error.is_none(),
            largest: Vec::new(),
            growing: Vec::new(),
        })
    };
    let blind = Line::Sample(Sample {
        unix_seconds: T,
        level: Level::High,
        available_bytes: Metric::default(),
        swap_used_bytes: Metric::default(),
        shared_bytes: Metric::default(),
    });
    let lines = [
        start(Cause::Pressure),
        blind,
        nothing(Some(Unavailable::Io)),
        nothing(None),
        Line::Lost { entries: 7 },
        end(60, How::Unknown),
        Line::Journal(Journal {
            error: Some(Unavailable::PermissionDenied),
        }),
    ];
    let text = summary(&lines);
    assert!(text.contains("the apps could not be measured"), "{text}");
    assert!(text.contains("The reason is not known"), "{text}");
    for note in [
        "another app may have grown more",
        "failed 1 of 2 times",
        "Some entries are missing",
        "You may not read the system log",
    ] {
        assert!(has_note(&lines, note), "{note}");
    }
    let r = report(&lines);
    assert_eq!((r.lowest, r.shared), (None, None));
    assert_eq!(r.facts(&utc).len(), 1);
    let all = r.text(&utc, false);
    assert!(all.contains("unknown  High"), "{all}");
    assert!(!all.contains(" 0 MiB"), "{all}");

    // Nothing but the start, or not even that.
    let text = summary(&lines[..1]);
    assert!(text.contains("no app sizes were saved"), "{text}");
    assert!(report(&[]).text(&utc, false).contains("14:30"));
}

#[test]
fn old_and_estimated_figures_are_marked() {
    let mut scan = apps(0, &[("firefox", 5000)], &[("firefox", 3000, 60, false)]);
    let Line::Apps(f) = &mut scan else { panic!() };
    f.growing[0].estimate = true;
    let lines = [
        start(Cause::Pressure),
        scan,
        sample(200, Level::Emergency, 100, 0),
    ];
    assert!(summary(&lines).contains("grew the most: ~2.9 GiB in 60 seconds"));
    assert!(has_note(
        &lines,
        "measured 3 minutes before the lowest point"
    ));
    assert!(has_note(&lines, "estimates that count shared memory"));
}

#[test]
fn kills_are_named_and_never_counted_twice() {
    let done = [end(200, How::Recovered)];
    let text = |more: &[Line]| summary(&with(with(one_app(), more), &done));
    let one = |more: &[Line], want: &str| {
        let text = text(more);
        assert!(text.contains(want), "{want}: {text}");
        assert_eq!(text.matches("Linux ended").count(), 1, "{text}");
    };
    let kernel = |name, limit| message(130, Reporter::Kernel, name, limit);
    one(
        &[kills(2, false)],
        "Linux ended 2 processes at 14:32, because the whole computer, or one app or container",
    );
    one(
        &[
            kills(2, false),
            kernel("firefox", false),
            kernel("code", false),
        ],
        "Linux ended firefox and code, because memory ran out.",
    );
    one(
        &[kills(5, false), kernel("firefox", false)],
        "Linux ended 5 processes, among them firefox, because memory ran out.",
    );
    one(
        &[kills(1, false), kernel("rustc", true)],
        "Linux ended rustc, because an app or container reached its own memory limit",
    );
    one(
        &[kills(2, true)],
        "This happened while NeroCore was not running.",
    );
    let text = text(&[message(130, Reporter::SystemdOomd, "firefox", false)]);
    assert!(text.contains("systemd-oomd ended firefox."), "{text}");
}

#[test]
fn a_kernel_kill_means_that_memory_ran_out() {
    let short = |limit, at| {
        summary(&[
            start(Cause::Pressure),
            sample(0, Level::High, 1500, 0),
            end(9000, How::DaemonLost),
            message(at, Reporter::Kernel, "firefox", limit),
        ])
    };
    assert!(short(false, 60).starts_with("Memory ran out at 14:31."));
    assert!(short(true, 60).starts_with("Memory ran low at 14:30."));
    // Hours later, before the daemon ran again.
    assert!(short(false, 8000).starts_with("Memory ran low at 14:30."));
}

#[test]
fn kills_that_nobody_watched_are_a_note() {
    let lines = [
        start(Cause::MissedKills),
        kills(3, true),
        end(0, How::NotWatched),
    ];
    assert_eq!(
        summary(&lines),
        "Linux ended 3 processes, because the whole computer, or one app or container with a \
         limit, was out of memory. NeroCore was not running, so nothing else is known."
    );
    assert!(has_note(&lines, "noticed this at 2026-12-22 14:30"));
    assert!(!report(&lines).unfinished());
}

#[test]
fn actions_say_only_what_is_known() {
    let act = |by, action, outcome| {
        Line::Action(Acted {
            unix_seconds: T + 121,
            by,
            name: Some("code".into()),
            action,
            outcome,
            processes: 2,
        })
    };
    let lines = with(
        one_app(),
        &[
            act(Actor::Guard, Action::Close, Outcome::Requested),
            act(Actor::Guard, Action::Terminate, Outcome::Ended),
            act(Actor::Recovery, Action::Terminate, Outcome::Failed),
        ],
    );
    let text = summary(&lines);
    for want in [
        "NeroCore's freeze guard asked code to close.",
        "NeroCore's freeze guard ended code.",
        "NeroCore could not end code.",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
}

#[test]
fn a_record_without_an_end_depends_on_boot_and_daemon() {
    let lines = one_app();
    assert_eq!(outcome(&lines, Some("boot-a"), true), None);
    assert_eq!(
        outcome(&lines, Some("boot-a"), false),
        Some(How::DaemonLost)
    );
    // Nothing can still write a record of another boot.
    for runs in [true, false] {
        assert_eq!(outcome(&lines, Some("boot-b"), runs), Some(How::Restarted));
    }
    assert_eq!(outcome(&lines, None, false), Some(How::Unknown));
    let done = with(lines, &[end(1, How::RecordingOff)]);
    assert_eq!(
        outcome(&done, Some("boot-b"), true),
        Some(How::RecordingOff)
    );
    let live = IncidentReport::new(T, &one_app(), None);
    assert!(
        live.summary(&utc)
            .ends_with("This is still being recorded.")
    );
    assert!(!live.unfinished());
}

#[test]
fn the_text_can_be_read_in_another_time_zone_and_without_names() {
    let lines = with(
        one_app(),
        &[
            message(126, Reporter::Kernel, "firefox", false),
            end(900, How::Restarted),
        ],
    );
    let mut r = report(&lines);
    let berlin = |t| if t < T + 100 { 7200 } else { 3600 };
    let text = r.text(&berlin, false);
    assert!(
        text.contains("2026-12-22 16:30 UTC+02:00 (2026-12-22 14:30 UTC)"),
        "{text}"
    );
    assert!(text.contains("It ends in UTC+01:00."), "{text}");
    assert!(text.contains("  15:32:00     210 MiB  Emergency"), "{text}");
    assert!(text.contains("This text contains app names."));
    let names = ["firefox", "code"];
    assert!(names.iter().all(|n| text.contains(n)));

    r.hide_names();
    let text = r.text(&berlin, true);
    assert!(names.iter().all(|n| !text.contains(n)), "{text}");
    assert!(text.contains("App 1 grew the most"), "{text}");
    // One app has one number everywhere.
    assert!(text.contains("Linux ended App 1"), "{text}");
    assert!(text.contains("App names were replaced"), "{text}");
    let all = format!("{r:?}");
    assert!(names.iter().all(|n| !all.contains(n)), "{all}");
}

#[test]
fn long_records_and_names_are_bounded() {
    let mut lines = vec![start(Cause::Pressure)];
    for i in 0..3000 {
        let mib = if i == 1234 { 7 } else { 900 };
        lines.push(sample(i * 5, Level::High, mib, 0));
        lines.push(message(i, Reporter::Kernel, "x", false));
    }
    let long = "/home/me/".to_owned() + &"y".repeat(500);
    lines.push(apps(1, &[(&long, 5)], &[]));
    let r = report(&lines);
    assert!(r.chart.len() <= MAX_POINTS, "{}", r.chart.len());
    assert_eq!(r.chart[0].unix_seconds, T);
    assert_eq!(r.chart.last().unwrap().unix_seconds, T + 2999 * 5);
    assert!(r.chart.iter().any(|p| p.available_bytes == Some(7 * MIB)));
    assert_eq!(r.messages.len(), MAX_MESSAGES);
    let name = r.largest[0].name.as_deref().unwrap();
    assert_eq!((name.len(), name.contains('/')), (40, false));
}

#[test]
fn the_notification_has_no_names() {
    let (title, text) = notice(T, How::Restarted, &|_| 3600);
    assert_eq!(title, "What happened to your memory?");
    assert_eq!(
        text,
        "Memory ran low on 2026-12-22 15:30. Then the PC restarted before memory recovered. \
         Open NeroCore to see the report."
    );
}

#[test]
fn durations_and_sizes_are_short() {
    for (s, want) in [
        (1, "1 second"),
        (89, "89 seconds"),
        (90, "2 minutes"),
        (3540, "59 minutes"),
        (3600, "1 hour"),
        (3900, "1 hour 5 minutes"),
        (7260, "2 hours 1 minute"),
    ] {
        assert_eq!(duration(s), want);
    }
    assert_eq!(size(GIB - 1), "1023 MiB");
    assert_eq!(about(3 * GIB, true), "~3.0 GiB");
}

#[test]
fn a_name_that_the_kernel_cut_is_completed_from_the_scans() {
    let named = |by, short: &str, apps_seen: Large| {
        let lines = [
            start(Cause::Pressure),
            apps(0, apps_seen, &[]),
            message(5, by, short, false),
        ];
        let report = IncidentReport::new(T, &lines, None);
        report.messages[0].name.clone().unwrap()
    };
    let calculator: Large = &[("gnome-calculator", 900), ("firefox", 800)];
    let kernel = Reporter::Kernel;
    assert_eq!(
        named(kernel, "gnome-calculato", calculator),
        "gnome-calculator"
    );
    // Not a cut name, or not one from the kernel.
    assert_eq!(named(kernel, "gnome-calc", calculator), "gnome-calc");
    let oomd = Reporter::SystemdOomd;
    assert_eq!(
        named(oomd, "gnome-calculato", calculator),
        "gnome-calculato"
    );
    // Two programs could be meant.
    let two: Large = &[("gnome-calculator", 900), ("gnome-calculator-search", 8)];
    assert_eq!(named(kernel, "gnome-calculato", two), "gnome-calculato");
}

#[test]
fn a_warning_names_the_app_that_grew_first_and_at_most_three() {
    let lines = |large, growing| match apps(0, large, growing) {
        Line::Apps(f) => leading(&f),
        _ => unreachable!(),
    };
    let large: Large = &[
        ("firefox", 1500),
        ("hog", 1300),
        ("shell", 300),
        ("editor", 200),
    ];
    assert_eq!(
        lines(
            large,
            &[("hog", 1200, 20, true), ("firefox", 200, 60, false)]
        ),
        [
            "hog: 1.3 GiB, grew by 1.2 GiB in 20 seconds",
            "firefox: 1.5 GiB",
            "shell: 300 MiB"
        ]
    );
    // A little growth is normal, and says nothing about the shortage.
    let calm = ["firefox: 1.5 GiB", "hog: 1.3 GiB", "shell: 300 MiB"];
    assert_eq!(lines(large, &[("shell", 9, 60, false)]), calm);
    assert_eq!(lines(large, &[]), calm);
    // Mostly in swap, so it is not among the largest.
    assert_eq!(
        lines(&[("shell", 300)], &[("hog", 900, 0, false)]),
        ["hog: grew by 900 MiB in 1 second", "shell: 300 MiB"]
    );
    let Line::Apps(mut f) = apps(0, large, &[]) else {
        unreachable!()
    };
    f.largest[0].estimate = true;
    assert_eq!(leading(&f)[0], "firefox: ~1.5 GiB");
    f.partial = true;
    assert!(leading(&f).is_empty());
}
