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
        (&["daemon", "stop"], 4),
    ] {
        assert!(run(args, code)["error"].is_string());
    }
}
