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
