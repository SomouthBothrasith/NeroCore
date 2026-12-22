use super::*;

/// A computer where every text that comes from outside holds `secret`.
struct Case {
    local: Local,
    metrics: SystemMetrics,
    pressure: Assessment,
    guard: [String; 3],
}

fn case(secret: &str) -> Case {
    // The names of rules have fewer characters.
    let rule = secret.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let toml = format!(
        r#"version = 1
[ui]
hotkey = "Ctrl+Alt+M"
[policy]
protected = ["/home/{secret}/bin/{secret}", "/opt/{secret}"]
[[policy.rules]]
name = "{rule}"
executables = ["/home/{secret}/apps/{secret}"]
soft_mib = 512
actions = ["enforce"]
scope = "nerocore-{rule}.scope"
accept_limit_risk = true
"#
    );
    let folder = |name: &str, at: &str| (name.to_owned(), format!("/mnt/{secret}/{at}"));
    let assessment = |text: &str| Assessment {
        level: Level::High,
        confidence: Confidence::Moderate,
        reason: text.into(),
        changed: true,
        suggestion: text.into(),
    };
    Case {
        local: Local {
            os_release: Some(format!(
                "NAME=\"{secret}\"\nPRETTY_NAME=\"{secret} Linux\"\nID={secret}\nID_LIKE=\"{secret} debian\"\nVERSION_ID=\"12.4 ({secret})\"\nVARIANT={secret}\n"
            )),
            kernel: Some(format!("6.8.0-{secret}")),
            desktop: Some(format!("{secret}:GNOME")),
            session: Some(secret.into()),
            home: format!("/home/{secret}"),
            program: format!("/home/{secret}/{secret}/nerocore"),
            folders: vec![
                folder("XDG_CONFIG_HOME", "config"),
                folder("XDG_STATE_HOME", secret),
                ("XDG_CACHE_HOME".into(), format!("/home/{secret}/.cache")),
                (RUNTIME.into(), format!("/run/user/{secret}")),
                (secret.into(), secret.into()),
            ],
            copies: 1,
            service: Some(false),
            direct_reason: Some(format!(
                "nerocore.service does not run /home/{secret}/bin/nerocore-daemon"
            )),
            settings_file: true,
            settings: Ok(crate::config::fixture(&toml)),
            records: Some(3),
        },
        metrics: SystemMetrics {
            physical_total_bytes: Metric::Value(16 << 30),
            used_bytes: Metric::Value(9 << 30),
            available_bytes: Metric::Value(7 << 30),
            oom_kills_total: Metric::Value(4),
            ..Default::default()
        },
        pressure: assessment(secret),
        guard: [
            format!(
                "Your desktop does not start applications in their own systemd scopes: {secret}"
            ),
            format!("The application {secret} is still running."),
            format!("Locking the freeze guard's code in memory failed ({secret})."),
        ],
    }
}

fn show(c: &Case) -> String {
    let [unavailable, stopped, lock] = &c.guard;
    report(
        &c.local,
        &Ok(Daemon {
            uptime: Duration::from_secs(725),
            metrics: Some(&c.metrics),
            pressure: Some(&c.pressure),
            interval_ms: 2000,
            sample_age: Some(Duration::from_millis(300)),
            collection_error: None,
            processes: 412,
            process_age: Some(Duration::from_secs(4)),
            scan_error: Some(Unavailable::PermissionDenied),
            truncated: false,
            pressure_events: true,
            safe_defaults: false,
            guard_unavailable: Some(unavailable),
            guard_stopped: Some(stopped),
            guard_lock_warning: Some(lock),
            killers: &Metric::Value(vec![Killer::SystemdOomd, Killer::Earlyoom]),
            kernel_kills: Metric::Value(1),
        }),
    )
}

/// Made-up names of a person, a computer, an app and a project. If any part of
/// one got into the text, the texts would differ from each other.
#[test]
fn the_report_is_the_same_whatever_the_private_names_are() {
    let secrets = ["zanele", "Zaneles-PC", "secret_diary", "q", "Ünal Öz 2026"];
    let all = secrets.map(|secret| (secret, case(secret)));
    let want = show(&all[0].1);
    for (secret, mut c) in all {
        let text = show(&c);
        assert_eq!(text, want, "{secret}");
        if secret.len() > 1 {
            assert!(!text.to_lowercase().contains(&secret.to_lowercase()));
        }
        assert!(!text.contains("/home") && !text.contains("/mnt"), "{text}");

        // Messages that are not known at all, also from the settings file.
        for unknown in &mut c.guard {
            *unknown = format!("{secret} /home/{secret}");
        }
        c.local.direct_reason = Some(format!("Failed to connect to {secret}"));
        for (error, says) in [
            (
                format!(
                    "TOML parse error at line 12, column 1\n   |\n12 | name = \"{secret}\"\n   | ^^^^ unknown field `{secret}`"
                ),
                "it has a setting that this version does not know (line 12)",
            ),
            (format!("rule {secret} is wrong"), "another reason"),
            (
                "Permission denied (os error 13)".into(),
                "reading it is not permitted",
            ),
        ] {
            c.local.settings = Err(error);
            let text = show(&c);
            assert!(text.contains(says), "{text}");
            assert!(text.matches("another reason").count() >= 4, "{text}");
            if secret.len() > 1 {
                assert!(!text.contains(secret), "{text}");
            }
            assert!(!text.contains("/home"), "{text}");
        }
    }
}

#[test]
fn the_report_says_what_a_developer_needs() {
    let text = show(&case("zanele"));
    for want in [
        concat!("NeroCore: version ", env!("CARGO_PKG_VERSION")),
        "another distribution (like debian) 12.4, kernel 6.8.0\n",
        "Desktop: GNOME, session type unknown",
        "Installed in: another folder",
        "Other installed copies: 1",
        "Changed folder variables: XDG_CONFIG_HOME, XDG_STATE_HOME, XDG_RUNTIME_DIR\n",
        "running for 12 minutes",
        "Started as a service: no, because the service belongs to another copy",
        "Last process scan: 4.0 seconds ago, 412 processes, failed: permission denied",
        "Memory pressure: High, moderate confidence",
        "RAM: 16.0 GiB total, 9.0 GiB in use, 7.0 GiB available",
        // Missing is not zero.
        "Swap: unknown (not read yet) total",
        "4 since the computer started, 1 of them while monitoring",
        "Other tools that close apps: systemd-oomd, earlyoom",
        "Freeze guard can work here: no, because the desktop does not start apps",
        "Freeze guard waits, because the last app did not end",
        "Automatic recovery: off",
        "Rules: 1, protected apps: 2",
        "Incident recording: off, 3 records",
        "hotkey: set",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    let c = case("x");
    let without = |daemon| report(&c.local, &Err(daemon));
    assert!(without(NoDaemon::NotRunning).contains("Monitoring: not running\n"));
    assert!(without(NoDaemon::OtherVersion(8)).contains("(protocol 8)"));
    assert!(without(NoDaemon::Failed).contains("the connection failed"));
}

#[test]
fn usual_places_are_recognized() {
    for (program, want) in [
        ("/usr/bin/nerocore", "/usr/bin, as from a package"),
        (
            "/home/a/.local/bin/nerocore",
            ".local/bin in the home folder",
        ),
        ("/home/b/.local/bin/nerocore", "another folder"),
        ("/src/n/target/release/nerocore", "a build from source"),
        ("/release/nerocore", "another folder"),
        ("", "another folder"),
    ] {
        assert_eq!(place(program, "/home/a"), want, "{program}");
    }
    let local = |folders: &[(&str, &str)]| Local {
        folders: folders
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect(),
        ..case("a").local
    };
    let usual = [
        ("XDG_CONFIG_HOME", "/home/a/.config"),
        // Relative paths do not count.
        ("XDG_DATA_HOME", "data"),
        (RUNTIME, "/run/user/1000"),
    ];
    assert!(moved(&local(&usual)).is_empty());
    assert_eq!(moved(&local(&[(RUNTIME, "/tmp/a")])), [RUNTIME]);
}

/// If a message is reworded, the report only says "another reason". This
/// keeps the two together.
#[test]
fn the_known_messages_still_exist() {
    let sources = [
        (
            DIRECT,
            concat!(
                include_str!("../../nerocore-platform/src/linux/service.rs"),
                include_str!("../../nerocore-platform/src/daemon.rs")
            ),
        ),
        (
            GUARD,
            concat!(
                include_str!("../../nerocore-platform/src/linux/control.rs"),
                include_str!("../../nerocore-platform/src/control.rs")
            ),
        ),
        (
            STOPPED,
            include_str!("../../nerocore-daemon/src/guard/engine.rs"),
        ),
        (
            LOCK,
            include_str!("../../nerocore-platform/src/linux/control.rs"),
        ),
        (
            SETTINGS,
            concat!(
                include_str!("config.rs"),
                include_str!("../../nerocore-platform/src/storage.rs")
            ),
        ),
    ];
    for (known, source) in sources {
        for (part, _) in known {
            // The state of a unit comes from systemd, two texts from libraries.
            let outside = [".service is", "ermission denied", "TOML parse error"];
            if !outside.iter().any(|o| part.contains(o)) {
                assert!(source.contains(part), "{part:?}");
            }
        }
    }
    // The settings file gives the messages of the parser.
    let error = |text: &str| reason(&Config::parse(text).unwrap_err(), SETTINGS);
    assert!(error("version=1\nnew_thing=2").contains("does not know"));
    assert!(error("version=").contains("typing error"));
    assert!(error("version=9").contains("version number"));
}
