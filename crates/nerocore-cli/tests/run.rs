//! `nerocore run` with stand-ins for systemd and the cgroup folder. The gate
//! and the commands are real, but no scope is created.
#![cfg(target_os = "linux")]
use nerocore_engine::limit::{Kill, Limits};
use nerocore_platform::linux::limit::{End, Failure, Host, Job};
use std::{
    ffi::OsString,
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::Command,
};

const NEROCORE: &str = env!("CARGO_BIN_EXE_nerocore");
const LIMIT: u64 = 64 << 20;

/// Creates the scope folder from its arguments, joins it by name and becomes
/// the program, as systemd-run does.
const SYSTEMD_RUN: &str = r#"
here=$(dirname "$0")
if [ "$1" = --version ]; then cat "$here/version"; exit; fi
printf '%s\n' "$@" >"$here/args"
[ ! -f "$here/refuse" ] || exit 1
while [ "$1" != -- ]; do
    case $1 in
    --unit=*) scope="$here/slice/${1#--unit=}"; mkdir "$scope"; echo $$ >"$scope/cgroup.procs" ;;
    --property=MemoryMax=*) echo "${1##*=}" >"$scope/memory.max" ;;
    --property=MemoryHigh=*) echo "${1##*=}" >"$scope/memory.high" ;;
    --property=MemorySwapMax=*) echo "${1##*=}" >"$scope/memory.swap.max" ;;
    esac
    shift
done
shift
[ ! -f "$here/no-limit" ] || echo max >"$scope/memory.max"
printf 'oom 0\noom_kill 0\n' >"$scope/memory.events"
cp "$scope/memory.events" "$scope/memory.events.local"
rm -f "$here/scope"
ln -s "$scope" "$here/scope"
exec "$@"
"#;

const SYSTEMCTL: &str = r#"
here=$(dirname "$0")
[ "$1 $2 $3" = "--user --no-pager --no-ask-password" ] || exit 9
shift 3
echo "$*" >>"$here/log"
case $1 in
show-environment) cat "$here/env" ;;
show) cat "$here/show" ;;
esac
"#;

struct Fake {
    dir: tempfile::TempDir,
    uid: u32,
}

impl Fake {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let uid = fs::metadata("/proc/self").unwrap().uid();
        let fake = Self { dir, uid };
        let slice = fake.manager().join("app.slice");
        fs::create_dir_all(&slice).unwrap();
        std::os::unix::fs::symlink(&slice, fake.path("slice")).unwrap();
        fs::write(fake.manager().join("cgroup.controllers"), "cpu memory\n").unwrap();
        fake.write("cgroup.controllers", "cpu memory\n");
        fake.write("systemd-run", SYSTEMD_RUN);
        fake.write("systemctl", SYSTEMCTL);
        fake.write("version", "systemd 262 (262.2-1-arch)\n+PAM\n");
        fake.write("env", &format!("XDG_RUNTIME_DIR=/run/user/{uid}\n"));
        fake.write(
            "show",
            "LoadState=not-found\nActiveState=inactive\nResult=success\n",
        );
        fake
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn write(&self, name: &str, text: &str) {
        fs::write(self.path(name), text).unwrap();
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }
    fn manager(&self) -> PathBuf {
        let uid = self.uid;
        self.path(&format!("user.slice/user-{uid}.slice/user@{uid}.service"))
    }
    fn host(&self) -> Host {
        Host {
            systemd_run: vec!["sh".into(), self.path("systemd-run").into()],
            systemctl: vec!["sh".into(), self.path("systemctl").into()],
            cgroup: self.dir.path().into(),
            gate: vec![NEROCORE.into(), "--limit-gate".into()],
            runtime_dir: Some(format!("/run/user/{}", self.uid).into()),
            bus: None,
        }
    }
    /// Output of the command goes to the file `out`.
    fn start(&self, command: &[&str]) -> Result<Job, Failure> {
        let command: Vec<OsString> = command.iter().map(Into::into).collect();
        let limits = Limits::new(LIMIT, None).unwrap();
        let ready = self.host().check().unwrap();
        let prepare = |c: &mut Command| {
            c.current_dir(self.dir.path())
                .env("NEROCORE_TEST", "a b")
                .stdin(File::open(self.path("version")).unwrap())
                .stdout(File::create(self.path("out")).unwrap());
        };
        ready.start(limits, Some("test"), &command, None, prepare, |unit, e| {
            assert!(self.read("args").contains(&format!("--unit={unit}\n")));
            assert_eq!((e.limits, e.swap, e.outer), (limits, Some(0), None));
        })
    }
    fn run(&self, command: &[&str]) -> End {
        self.start(command).unwrap().wait(None).unwrap()
    }
    fn sh(&self, script: &str) -> End {
        self.run(&["sh", "-c", script])
    }
}

#[test]
fn the_command_gets_its_arguments_input_folder_and_environment() {
    let fake = Fake::new();
    let script = r#"printf '%s\n' "$@" "$PWD" "$NEROCORE_TEST"; head -n 1"#;
    let end = fake.run(&[
        "sh", "-c", script, "name", "--json", "$HOME", "${HOME}", "a  b", "", "--", "%h", "*",
    ]);
    assert_eq!((end.code(), end.kill), (0, Kill::None));
    let folder = fs::canonicalize(fake.dir.path()).unwrap();
    assert_eq!(
        fake.read("out"),
        format!(
            "--json\n$HOME\n${{HOME}}\na  b\n\n--\n%h\n*\n{}\na b\nsystemd 262 (262.2-1-arch)\n",
            folder.display()
        )
    );
    let args = fake.read("args");
    assert!(args.starts_with("--user\n--scope\n"), "{args}");
    assert!(args.contains("\n--unit=nerocore-run-test-"), "{args}");
    assert!(args.contains("\n--property=MemoryMax=67108864\n"), "{args}");
}

#[test]
fn the_exit_code_is_the_commands_own() {
    let fake = Fake::new();
    for code in [0, 1, 3, 125, 255] {
        assert_eq!(fake.sh(&format!("exit {code}")).code(), code);
    }
    // Not INT: a job that a shell starts in the background ignores it, and so
    // does everything below this test then.
    for (signal, code) in [("USR1", 138), ("KILL", 137), ("TERM", 143)] {
        assert_eq!(fake.sh(&format!("kill -{signal} $$")).code(), code);
    }
}

#[test]
fn a_command_that_cannot_run_is_not_a_failed_limit() {
    let fake = Fake::new();
    let failure = |command| fake.start(&[command]).err().unwrap();
    let missing = failure("nerocore-no-such-command");
    assert_eq!(missing.code, 127);
    assert!(missing.message.contains("nerocore-no-such-command"));
    fake.write("plain", "");
    assert_eq!(failure(fake.path("plain").to_str().unwrap()).code, 126);
}

#[test]
fn without_its_limit_the_command_never_starts() {
    let fake = Fake::new();
    let marker = fake.path("marker");
    let touch = ["touch", marker.to_str().unwrap()];
    let refused = |reason: &str| {
        let failure = fake.start(&touch).err().unwrap();
        assert_eq!(failure.code, 125);
        assert!(failure.message.contains(reason), "{}", failure.message);
        assert!(!marker.exists());
    };
    fake.write("no-limit", "");
    refused("memory.max is max instead of 67108864");
    fake.write("refuse", "");
    refused("could not create a scope");
    for name in ["no-limit", "refuse"] {
        fs::remove_file(fake.path(name)).unwrap();
    }
    assert_eq!(fake.run(&touch).code(), 0);
    assert!(marker.exists());
}

#[test]
fn each_missing_requirement_is_named() {
    let fake = Fake::new();
    let refused = |host: Host, reason: &str| {
        let error = host.check().err().unwrap();
        assert!(error.contains(reason), "{error}");
    };
    assert!(fake.host().check().is_ok());
    let mut host = fake.host();
    host.runtime_dir = Some("/tmp/x".into());
    refused(host, "XDG_RUNTIME_DIR");
    let mut host = fake.host();
    host.bus = Some("unix:path=/tmp/x".into());
    refused(host, "different session bus");
    let mut host = fake.host();
    host.systemd_run = vec!["/nonexistent/systemd-run".into()];
    refused(host, "could not run systemd-run");
    fake.write("version", "other 1\n");
    refused(fake.host(), "version");
    fs::write(fake.manager().join("cgroup.controllers"), "cpu pids\n").unwrap();
    refused(fake.host(), "memory controller");
    fake.write("systemctl", "echo 'Failed to connect to bus' >&2; exit 1");
    refused(fake.host(), "Failed to connect to bus");
    fs::remove_file(fake.path("cgroup.controllers")).unwrap();
    refused(fake.host(), "cgroup v2");
}

#[test]
fn a_kill_is_explained_only_with_evidence() {
    let fake = Fake::new();
    let count = "printf 'oom 1\\noom_kill 1\\n' >scope/memory.events;";
    let own = "printf 'oom 1\\n' >scope/memory.events.local;";
    let die = "kill -KILL $$";
    let end = fake.sh(&format!("{own}{count}{die}"));
    assert_eq!(end.kill, Kill::OwnLimit { processes: 1 });
    assert_eq!(end.code(), 137);
    let end = fake.sh(&format!("{count}{die}"));
    assert_eq!(end.kill, Kill::Elsewhere { processes: 1 });

    // SIGKILL alone proves nothing.
    assert_eq!(fake.sh(die).kill, Kill::None);

    // The counters are gone. Now only systemd can tell.
    fake.write("log", "");
    let gone = format!(": >scope/memory.events;{die}");
    assert_eq!(fake.sh(&gone).kill, Kill::None);
    assert!(!fake.read("log").contains("reset-failed"));
    fake.write(
        "show",
        "LoadState=loaded\nActiveState=failed\nResult=oom-kill\n",
    );
    assert_eq!(fake.sh(&gone).kill, Kill::Unclear);
    let log = fake.read("log");
    let last = log.lines().last().unwrap();
    assert!(last.starts_with("reset-failed nerocore-run-test-"), "{log}");
    fake.write(
        "systemctl",
        &SYSTEMCTL.replace("show) cat", "show) exit 1; cat"),
    );
    assert_eq!(fake.sh(&gone).kill, Kill::Unknown);
}

/// The real program, which must stop before it reaches the user's systemd.
#[test]
fn failures_of_nerocore_itself_use_their_own_exit_code() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(NEROCORE)
            .env("XDG_RUNTIME_DIR", temp.path())
            .current_dir(temp.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(!temp.path().join("marker").exists(), "{args:?}");
        (
            output.status.code().unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let touch = ["--", "touch", "marker"];
    for (args, reason) in [
        (&["--limit", "64M"][..], "The command was not started"),
        (&["--limit", "63M"], "at least 64 MiB"),
        (&["--limit", "1G", "--soft", "2G"], "above the limit"),
        (&["--limit", "0G"], "zero"),
        (&["--limit", "8"], "not a size"),
        (&["--limit", "99999999999G"], "too large"),
        (&["--limit", "1G", "--name", "a b"], "letters, digits"),
        (&[], "--limit"),
    ] {
        for json in [false, true] {
            let mut all = vec!["run"];
            if json {
                all.insert(0, "--json");
            }
            all.extend(args);
            all.extend(touch);
            let (code, text) = run(&all);
            assert_eq!(code, 125, "{all:?}: {text}");
            assert!(text.contains(reason), "{all:?}: {text}");
            if json {
                let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert!(value["error"].is_string());
            }
        }
    }
    // No `--`, and options after it that belong to the command.
    assert_eq!(run(&["run", "--limit", "1G", "touch", "marker"]).0, 125);
    let (code, text) = run(&["run", "--limit", "1", "--", "touch", "--json"]);
    assert_eq!(code, 125);
    assert!(!text.starts_with('{'), "{text}");
    // Other commands keep their code.
    assert_eq!(run(&["top", "--limit", "0"]).0, 2);
}

/// Starts real scopes in the user's systemd session. They use a few MiB.
#[test]
#[ignore = "creates scopes in the systemd session of this user"]
fn live_scopes_work() {
    let run = |args: &[&str]| {
        let output = Command::new(NEROCORE)
            .args(["--json", "run", "--limit", "64M", "--name", "test", "--"])
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stderr).unwrap();
        (output.status.code().unwrap(), text)
    };
    let (code, text) = run(&["true"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains(r#""limit_bytes":67108864"#), "{text}");
    assert!(text.contains(r#""memory":{"reason":"none"}"#), "{text}");
    assert_eq!(run(&["sh", "-c", "exit 3"]).0, 3);
    assert_eq!(run(&["nerocore-no-such-command"]).0, 127);
}
