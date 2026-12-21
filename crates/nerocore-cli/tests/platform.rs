//! Argument checks run before any connection to an active user session.
use std::process::Command;

#[test]
fn lifecycle_commands_document_confirmation() {
    for command in ["restart", "stop"] {
        let output = Command::new(env!("CARGO_BIN_EXE_nerocore"))
            .args(["daemon", command, "--help"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("--yes"));
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn unsupported_actions_explain_the_platform_limit_before_connecting() {
    for step in ["terminate", "close", "pause", "enforce"] {
        let output = Command::new(env!("CARGO_BIN_EXE_nerocore"))
            .args(["recover", "--dry-run", "--pid", "42", "--action", step])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("Only cooperative release"));
    }
}
