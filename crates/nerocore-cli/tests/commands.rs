#![cfg(target_os = "linux")]
use std::process::Command;

#[test]
fn config_and_failure_codes_without_any_daemon() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str], expected: i32| {
        let output = Command::new(env!("CARGO_BIN_EXE_nerocore"))
            .env("XDG_RUNTIME_DIR", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(expected), "{args:?}");
        let bytes = if expected == 0 {
            output.stdout
        } else {
            output.stderr
        };
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    };
    assert_eq!(run(&["config", "validate"], 0)["source"], "defaults");
    assert_eq!(run(&["config", "show"], 0)["automation"]["dry_run"], true);
    for (args, code) in [
        (&["top", "--limit", "0"][..], 2),
        (&["status"], 3),
        (&["memory"], 3),
        (&["apps", "--limit", "513"], 2),
        (&["apps"], 3),
        (&["daemon", "stop"], 4),
    ] {
        assert!(run(args, code)["error"].is_string());
    }
}

#[test]
fn incident_records_are_deleted_only_after_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("nerocore/incidents");
    std::fs::create_dir_all(&dir).unwrap();
    let record = dir.join("incident-5.jsonl");
    std::fs::write(&record, "{}").unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_nerocore"))
            .env("XDG_RUNTIME_DIR", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("XDG_STATE_HOME", temp.path())
            .stdin(std::process::Stdio::null())
            .args(["--json", "incidents", "delete"])
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        (output.status.code(), text.trim().to_owned())
    };
    assert_eq!(run(&[]).0, Some(4));
    assert!(record.exists());
    let compact = |s: String| s.split_whitespace().collect::<String>();
    let (code, text) = run(&["--yes"]);
    assert_eq!((code, &*compact(text)), (Some(0), r#"{"deleted":1}"#));
    assert!(!record.exists());
    let (code, text) = run(&["--yes"]);
    assert_eq!((code, &*compact(text)), (Some(0), r#"{"deleted":0}"#));
}

/// A made-up record of a shortage that started at `at` and has no end.
fn record(at: u64) -> String {
    let sample = |t: u64, level: &str, mib: u64| {
        format!(
            r#"{{"sample":{{"unix_seconds":{t},"level":"{level}","available_bytes":{{"Value":{}}},"swap_used_bytes":{{"Value":0}},"shared_bytes":{{"Value":1}}}}}}"#,
            mib << 20
        )
    };
    let app = |name: &str, bytes: u64| {
        format!(
            r#"{{"name":"{name}","app_bytes":{bytes},"swap_bytes":{{"Value":0}},"estimate":false}}"#
        )
    };
    [
        format!(
            r#"{{"start":{{"format":1,"unix_seconds":{at},"cause":"pressure","boot_id":"not-this-boot","daemon":"0.3.0","total_bytes":{{"Value":17179869184}},"swap_total_bytes":{{"Value":0}}}}}}"#
        ),
        sample(at, "High", 1500),
        format!(
            r#"{{"apps":{{"unix_seconds":{},"error":null,"partial":false,"largest":[{},{}],"growing":[{{"name":"zebra-app","grown_bytes":3328599654,"seconds":240,"new":false,"estimate":false}}]}}}}"#,
            at + 60,
            app("zebra-app", 8 << 30),
            app("other-app", 1 << 30)
        ),
        sample(at + 60, "Emergency", 200),
        r#"{"sample":{"unix_"#.into(),
    ]
    .join("\n")
}

#[test]
fn incidents_are_explained_in_local_time_without_a_daemon() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("nerocore/incidents");
    let run = |args: &[&str], code: i32| {
        let output = Command::new(env!("CARGO_BIN_EXE_nerocore"))
            .env("XDG_RUNTIME_DIR", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("XDG_STATE_HOME", temp.path())
            // Berlin, with rules that need no time zone files.
            .env("TZ", "CET-1CEST,M3.5.0,M10.5.0/3")
            .arg("incidents")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        String::from_utf8(if code == 0 {
            output.stdout
        } else {
            output.stderr
        })
        .unwrap()
    };
    let text = run(&[], 0);
    for want in ["Recording is off", "names of your largest", "Settings"] {
        assert!(text.contains(want), "{want}: {text}");
    }
    let config = temp.path().join("nerocore/config.toml");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&config, "version=1\n[incidents]\nenabled=true").unwrap();
    assert!(run(&[], 0).contains("Recording is on. No memory shortage"));

    // 12:00 UTC on 15 January and on 15 July 2026.
    let (winter, summer) = (1_768_478_400u64, 1_784_116_800u64);
    for at in [winter, summer] {
        std::fs::write(dir.join(format!("incident-{at}.jsonl")), record(at)).unwrap();
    }
    std::fs::write(dir.join("incident-5.jsonl"), "damaged").unwrap();
    let text = run(&[], 0);
    let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s}: {text}"));
    let first = at("2026-07-15 14:00 UTC+02:00  The PC restarted");
    assert!(first < at("2026-01-15 13:00 UTC+01:00  The PC restarted"));
    at(
        "Memory ran out at 14:01. zebra-app grew the most: 3.1 GiB in 4 minutes. The PC restarted before memory recovered.",
    );
    at("Memory ran out at 13:01.");
    at("could not be read: 1");

    let id = winter.to_string();
    let text = run(&["show", &id], 0);
    assert!(text.contains("2026-01-15 13:00 UTC+01:00 (2026-01-15 12:00 UTC)"));
    assert!(text.contains("zebra-app") && text.contains("other-app"));
    let hidden = run(&["show", &id, "--hide-names"], 0);
    assert!(!hidden.contains("-app") && hidden.contains("App 1 grew the most"));

    let json =
        |args: &[&str]| -> serde_json::Value { serde_json::from_str(&run(args, 0)).unwrap() };
    let all = json(&["--json"]);
    assert_eq!(all["recording"], true);
    assert_eq!(all["unreadable"], 1);
    assert_eq!(all["incidents"][0]["id"], summer);
    assert_eq!(all["incidents"][0]["ended"], "restarted");
    assert!(all["incidents"][0]["chart"].is_null());
    let one = json(&["show", &id, "--json", "--hide-names"]);
    assert_eq!(one["growing"][0]["name"], "App 1");
    assert_eq!(one["chart"].as_array().unwrap().len(), 2);
    assert!(one["summary"].as_str().unwrap().contains("App 1"));
    assert!(!one.to_string().contains("-app"));
    assert!(run(&["show", "77"], 1).contains("there is no record 77"));
    assert!(run(&["show", "5"], 1).contains("cannot be read"));
    // Reading changes nothing.
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
}

/// With its own XDG folders, a client must not even ask the user's real
/// systemd manager, whose service would be another daemon.
#[test]
fn isolated_start_never_calls_systemctl() {
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let log = root.join("systemctl.log");
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let fake = bin.join("systemctl");
    fs::write(
        &fake,
        format!("#!/bin/sh\necho \"$*\" >>{}\n", log.display()),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_nerocore"))
            .env("PATH", &path)
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .arg("--json")
            .args(args)
            .output()
            .unwrap()
    };
    let started = run(&["daemon", "start"]);
    let doctor = run(&["doctor"]);
    let memory = run(&["memory"]);
    let stopped = run(&["daemon", "stop", "--yes"]);
    assert!(!log.exists(), "{}", fs::read_to_string(&log).unwrap());
    // The daemon is a sibling only when the whole workspace was built.
    if Path::new(env!("CARGO_BIN_EXE_nerocore"))
        .with_file_name("nerocore-daemon")
        .exists()
    {
        assert!(started.status.success() && stopped.status.success());
        let doctor: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
        assert_eq!(doctor["service"], false);
        let reason = doctor["direct_start_reason"].as_str().unwrap();
        assert!(reason.contains("XDG_RUNTIME_DIR"), "{reason}");
        let memory: serde_json::Value = serde_json::from_slice(&memory.stdout).unwrap();
        let memory = &memory["memory"];
        let sizes = memory["groups"].as_array().unwrap().iter();
        assert_eq!(
            sizes
                .map(|g| g["bytes"]["Value"].as_u64().unwrap())
                .sum::<u64>(),
            memory["total_bytes"].as_u64().unwrap()
        );
    }
}

#[test]
fn a_daemon_of_the_old_version_is_named_and_restarted_only_after_confirmation() {
    use std::{
        io::{Read, Write},
        sync::{Arc, Mutex},
        thread,
        time::{Duration, Instant},
    };
    let temp = tempfile::tempdir().unwrap();
    let endpoint = nerocore_ipc::local::Endpoint::bind(&temp.path().join("nerocore")).unwrap();
    // Answers as 0.2.0 does, and only understands its own version.
    let stops = Arc::new(Mutex::new(0));
    let seen = stops.clone();
    let daemon = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if !endpoint.wait_readable(Duration::from_millis(50)).unwrap() {
                continue;
            }
            let mut s = endpoint.accept().unwrap();
            let mut size = [0; 4];
            s.read_exact(&mut size).unwrap();
            let mut data = vec![0; u32::from_be_bytes(size) as usize];
            s.read_exact(&mut data).unwrap();
            let text = String::from_utf8(data).unwrap();
            let stop = text == r#"{"version":8,"message":"stop"}"#;
            let answer: &[u8] = if stop {
                br#"{"version":8,"message":"stopping"}"#
            } else {
                br#"{"version":8,"message":{"error":"invalid frame or unsupported IPC version"}}"#
            };
            s.write_all(&(answer.len() as u32).to_be_bytes()).unwrap();
            s.write_all(answer).unwrap();
            *seen.lock().unwrap() += u32::from(text.contains("stop"));
            if stop {
                return;
            }
        }
        panic!("never stopped");
    });
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_nerocore"))
            .env("XDG_RUNTIME_DIR", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("XDG_STATE_HOME", temp.path())
            .stdin(std::process::Stdio::null())
            .args(args)
            .output()
            .unwrap();
        let text = [output.stdout, output.stderr].concat();
        (output.status.code(), String::from_utf8(text).unwrap())
    };
    let message = "NeroCore was updated. Restart monitoring to finish.";
    for args in [
        &["status"][..],
        &["--json", "status"],
        &["monitor"],
        &["memory"],
        &["guard", "show"],
        &["automation", "pause"],
        &["protect", "/opt/sample"],
        // It must not start a second daemon beside the old one.
        &["daemon", "start"],
    ] {
        let (code, text) = run(args);
        assert_eq!(code, Some(3), "{args:?}: {text}");
        assert!(text.contains(message), "{args:?}: {text}");
        assert!(text.contains("nerocore daemon restart"), "{args:?}: {text}");
        assert!(!text.contains("IPC"), "{args:?}: {text}");
    }
    let (code, text) = run(&["doctor"]);
    assert!(code == Some(1) && text.contains(message), "{text}");
    for args in [["daemon", "restart"], ["daemon", "stop"]] {
        let (code, text) = run(&args);
        assert!(code == Some(4) && text.contains("--yes"), "{text}");
    }
    assert_eq!(*stops.lock().unwrap(), 0, "asked to stop too early");
    // `restart` ends it in the same way and then starts the new one.
    let (code, text) = run(&["daemon", "stop", "--yes"]);
    assert_eq!((code, text.trim()), (Some(0), "Monitoring stopped"));
    daemon.join().unwrap();
}

/// Every place that this program reads is named after a made-up person, app or
/// project. `doctor` shows some of them, the report none.
#[test]
fn the_report_for_bug_reports_hides_private_data() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("zanele-home");
    let dir = |name: &str| {
        let path = home.join(name).join("nerocore");
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let config = dir("zanele-config").join("config.toml");
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_nerocore"))
            .env("HOME", &home)
            .env("USER", "zanele")
            .env("HOSTNAME", "zanele-pc")
            .env("XDG_CONFIG_HOME", home.join("zanele-config"))
            .env("XDG_STATE_HOME", home.join("zanele-state"))
            .env("XDG_CACHE_HOME", home.join("zanele-cache"))
            .env("XDG_DATA_HOME", home.join("zanele-data"))
            .env("XDG_RUNTIME_DIR", home.join("zanele-run"))
            .env("XDG_CURRENT_DESKTOP", "zanele-desktop")
            .env("XDG_SESSION_TYPE", "zanele-session")
            .arg("doctor")
            .args(args)
            .output()
            .unwrap();
        let text = [output.stdout, output.stderr].concat();
        (output.status.code(), String::from_utf8(text).unwrap())
    };
    let rule = r#"version = 1
[policy]
protected = ["/home/zanele/bin/diary-app"]
[[policy.rules]]
name = "diary-app"
executables = ["/home/zanele/bin/diary-app"]
"#;
    let broken = format!("{rule}zanele-setting = 'diary-app'\n");
    for (text, want) in [
        (rule, "Rules: 1, protected apps: 1"),
        (&broken, "it has a setting that this version does not know"),
        ("name = 'diary-app", "(line 1)"),
    ] {
        std::fs::write(&config, text).unwrap();
        assert!(run(&[]).1.contains("zanele"));
        let (code, plain) = run(&["--report"]);
        assert_eq!(code, Some(0), "{plain}");
        let (_, json) = run(&["--report", "--json"]);
        let json: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(json["report"], plain);
        assert!(plain.contains(want), "missing {want:?} in:\n{plain}");
        assert!(plain.contains("Monitoring: not running"), "{plain}");
        assert!(plain.contains("XDG_CONFIG_HOME"), "{plain}");
        for private in ["zanele", "diary", "/home", "/tmp"] {
            assert!(!plain.contains(private), "{private:?} in:\n{plain}");
        }
        assert!(!plain.contains(temp.path().to_str().unwrap()));
    }
}
