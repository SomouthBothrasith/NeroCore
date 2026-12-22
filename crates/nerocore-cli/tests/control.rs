#![cfg(target_os = "linux")]
use nerocore_engine::{
    config::Automation,
    metrics::{Metric, Sample},
    pressure::Level,
    recovery::{Decision, Stage},
    rules::{Action, Policy},
    snapshot::ProcessMetrics,
};
use nerocore_ipc::{
    Operation, ProcessList, Request, Response, local::Endpoint, read_request, send_response,
};
use std::{
    io,
    process::Command,
    thread,
    time::{Duration, Instant},
};

#[test]
fn cli_round_trips_confirmed_actions_and_rejects_stale_or_cancelled_targets() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(&dir.path().join("nerocore")).unwrap();
    let mut row = ProcessMetrics::new(42);
    row.start_ticks = Metric::Value(12);
    row.executable = Metric::Value("/apps/editor".into());
    let id = row.identity().unwrap();
    let scan = || ProcessList {
        rows: vec![Sample {
            collected_at: Duration::ZERO,
            data: row.clone(),
        }],
        age: Some(Duration::ZERO),
        findings: vec![],
        budgets: vec![],
        apps: Default::default(),
        error: None,
        truncated: false,
    };
    let mut policy = Policy::default();
    let mut actions = 0;
    let mut run = |args: &[&str], code: i32| {
        let result = thread::scope(|scope| {
            let cli = scope.spawn(|| {
                Command::new(env!("CARGO_BIN_EXE_nerocore"))
                    .env("XDG_RUNTIME_DIR", dir.path())
                    .arg("--json")
                    .args(args)
                    .output()
                    .unwrap()
            });
            let until = Instant::now() + Duration::from_secs(5);
            while !cli.is_finished() {
                assert!(Instant::now() < until);
                let mut client = match endpoint.accept() {
                    Ok(s) => s,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(e) => panic!("{e}"),
                };
                let response = match read_request(&mut client).unwrap() {
                    Request::Processes => Response::Processes(scan()),
                    Request::Control(op) => match *op {
                        Operation::Add { rule, .. } => {
                            rule.validate().unwrap();
                            policy.rules.push(rule);
                            Response::Rules {
                                policy: policy.clone(),
                                automation: Automation::default(),
                            }
                        }
                        Operation::List => Response::Rules {
                            policy: policy.clone(),
                            automation: Automation::default(),
                        },
                        Operation::Recover {
                            target,
                            action,
                            preview,
                            confirmed,
                        } => {
                            assert_eq!(target.identity, id);
                            assert_eq!(target.executable.to_str(), Some("/apps/editor"));
                            assert_eq!(confirmed, !preview);
                            if !preview {
                                actions += 1;
                            }
                            Response::Decisions(vec![Decision {
                                target: id,
                                rule: Some("test".into()),
                                level: Level::Critical,
                                available_bytes: Some(32),
                                rss_bytes: Some(1024),
                                stage: Stage::GracefulClose,
                                action,
                                risk: Action::Close.risk().into(),
                                reason: "approved".into(),
                                eligible: true,
                                dry_run: preview,
                            }])
                        }
                        other => panic!("{other:?}"),
                    },
                    other => panic!("{other:?}"),
                };
                send_response(client, &response).unwrap();
            }
            cli.join().unwrap()
        });
        assert_eq!(
            result.status.code(),
            Some(code),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(if code == 0 {
            &result.stdout
        } else {
            &result.stderr
        })
        .unwrap()
    };
    run(&["rules", "add", "--name", "demo", "--exe", "relative"], 1);
    run(
        &[
            "rules",
            "add",
            "--name",
            "demo",
            "--exe",
            "/apps/editor",
            "--action",
            "close",
        ],
        4,
    );
    run(
        &[
            "rules",
            "add",
            "--name",
            "demo",
            "--exe",
            "/apps/editor",
            "--action",
            "close",
            "--yes",
        ],
        0,
    );
    assert_eq!(
        run(&["rules", "list"], 0)["policy"]["rules"][0]["name"],
        "demo"
    );
    run(&["unprotect", "/apps/editor"], 4);
    run(
        &[
            "recover",
            "--pid",
            "42",
            "--start-ticks",
            "11",
            "--action",
            "close",
            "--yes",
        ],
        1,
    );
    assert_eq!(
        run(
            &["recover", "--pid", "42", "--action", "close", "--dry-run"],
            0
        )[0]["dry_run"],
        true
    );
    assert!(
        run(&["recover", "--pid", "42", "--action", "close"], 4)["error"]
            .as_str()
            .unwrap()
            .contains("unsaved")
    );
    assert_eq!(
        run(&["recover", "--pid", "42", "--action", "close", "--yes"], 0)[0]["dry_run"],
        false
    );
    assert_eq!(actions, 1);
}
