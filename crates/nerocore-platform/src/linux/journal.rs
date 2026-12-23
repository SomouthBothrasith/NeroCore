//! Messages of the system journal about programs that were ended because of
//! memory. `journalctl` runs with fixed arguments and without a shell.
use super::*;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    ffi::OsString,
    io::Read,
    os::fd::AsFd,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::Instant,
};

const LIMIT: Duration = Duration::from_secs(3);
const MAX_OUTPUT: usize = 64 * 1024;
const TICK: Duration = Duration::from_millis(100);

/// The ID of the running boot, as in `_BOOT_ID` but with hyphens.
pub fn boot_id() -> Option<String> {
    let id = read("/proc/sys/kernel/random/boot_id").ok()?;
    let id = id.trim_ascii();
    valid(id).then(|| id.to_owned())
}

fn valid(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Kill messages of the kernel and systemd-oomd from one boot, between two Unix
/// times, as JSON lines with the newest first. This takes at most three seconds
/// and ends early once `stop` is true. An empty answer means that none were
/// found.
pub fn kill_messages(
    boot: &str,
    since: u64,
    until: u64,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<u8>, Unavailable> {
    let id = read("/etc/machine-id")?;
    readable(
        &["/var/log/journal".into(), "/run/log/journal".into()],
        id.trim_ascii(),
    )?;
    query(&["journalctl".into()], boot, since, until, LIMIT, stop)
}

/// `journalctl` shows a user without access only their own messages. It must
/// not look as if nothing had happened.
fn readable(folders: &[PathBuf], machine: &str) -> Result<(), Unavailable> {
    let mut result = Err(Unavailable::Unsupported);
    for folder in folders {
        match fs::File::open(folder.join(machine).join("system.journal")) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => result = Err(reason(e)),
        }
    }
    result
}

fn query(
    program: &[OsString],
    boot: &str,
    since: u64,
    until: u64,
    limit: Duration,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<u8>, Unavailable> {
    if !valid(boot) {
        return Err(Unavailable::InvalidData);
    }
    let boot = format!("_BOOT_ID={}", boot.replace('-', ""));
    let mut child = Command::new(&program[0])
        .args(&program[1..])
        .args([
            "--quiet",
            "--no-pager",
            "--output=json",
            "--output-fields=MESSAGE,_TRANSPORT",
            "--lines=64",
            "--grep=Killed process|^Killed |^Marked ",
        ])
        .arg(format!("--since=@{since}"))
        .arg(format!("--until=@{until}"))
        .args([&boot, "_TRANSPORT=kernel", "+", &boot])
        .arg("_SYSTEMD_UNIT=systemd-oomd.service")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(reason)?;
    let result = collect(&mut child, Instant::now() + limit, stop);
    end(child);
    result
}

fn collect(
    child: &mut Child,
    deadline: Instant,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<u8>, Unavailable> {
    let mut out = child.stdout.take().ok_or(Unavailable::Io)?;
    let tick = Timespec::try_from(TICK).map_err(|_| Unavailable::Io)?;
    let mut data = Vec::new();
    let mut buf = [0; 8192];
    let check = || {
        if stop() {
            Err(Unavailable::NotCollected)
        } else if Instant::now() >= deadline {
            Err(Unavailable::TimedOut)
        } else {
            Ok(())
        }
    };
    loop {
        check()?;
        let ready = {
            let mut fds = [PollFd::new(&out, PollFlags::IN)];
            match poll(&mut fds, Some(&tick)) {
                Ok(n) => n > 0,
                Err(rustix::io::Errno::INTR) => false,
                Err(e) => return Err(reason(e.into())),
            }
        };
        if !ready {
            continue;
        }
        match out.read(&mut buf).map_err(reason)? {
            0 => break,
            n => data.extend_from_slice(&buf[..n]),
        }
        // Enough. The newest messages come first.
        if data.len() >= MAX_OUTPUT {
            data.truncate(MAX_OUTPUT);
            return Ok(data);
        }
    }
    let status = loop {
        if let Some(status) = child.try_wait().map_err(reason)? {
            break status;
        }
        check()?;
        thread::sleep(Duration::from_millis(5));
    };
    // Some versions exit with 1 when nothing matches. They print nothing.
    let silent = || {
        let mut fds = [PollFd::from_borrowed_fd(
            match &child.stderr {
                Some(e) => e.as_fd(),
                None => return true,
            },
            PollFlags::IN,
        )];
        let now = Timespec::default();
        poll(&mut fds, Some(&now)).is_ok() && !fds[0].revents().contains(PollFlags::IN)
    };
    if status.success() || status.code() == Some(1) && data.is_empty() && silent() {
        Ok(data)
    } else {
        Err(Unavailable::Io)
    }
}

/// Never wait long for a process that hangs on the disk, even after a kill.
fn end(mut child: Child) {
    let _ = child.kill();
    for _ in 0..20 {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT: &str = "01234567-89ab-cdef-0123-456789abcdef";

    /// Run a script in place of `journalctl`.
    fn fake(script: &str, limit: u64, stop: bool) -> (Result<Vec<u8>, Unavailable>, Duration) {
        let program = ["sh".into(), "-c".into(), script.into(), "journalctl".into()];
        let started = Instant::now();
        let limit = Duration::from_millis(limit);
        let result = query(&program, BOOT, 5, 9, limit, &|| stop);
        (result, started.elapsed())
    }

    #[test]
    fn arguments_are_fixed_and_failures_are_not_empty_answers() {
        let (args, _) = fake(r#"printf '%s\n' "$@""#, 5000, false);
        let args = String::from_utf8(args.unwrap()).unwrap();
        for want in [
            "--since=@5",
            "--until=@9",
            "_BOOT_ID=0123456789abcdef0123456789abcdef\n_TRANSPORT=kernel\n+\n_BOOT_ID=0123456789abcdef0123456789abcdef\n_SYSTEMD_UNIT=systemd-oomd.service",
        ] {
            assert!(args.contains(want), "{args}");
        }
        assert_eq!(fake("exit 0", 5000, false).0, Ok(vec![]));
        assert_eq!(fake("exit 1", 5000, false).0, Ok(vec![]));
        for failed in ["echo no pcre >&2; exit 1", "echo x; exit 1", "exit 3"] {
            assert_eq!(
                fake(failed, 5000, false).0,
                Err(Unavailable::Io),
                "{failed}"
            );
        }
        let none = query(&["/nonexistent".into()], BOOT, 1, 2, LIMIT, &|| false);
        assert_eq!(none, Err(Unavailable::Unsupported));
        let bad = query(&["true".into()], "x y", 1, 2, LIMIT, &|| false);
        assert_eq!(bad, Err(Unavailable::InvalidData));
    }

    #[test]
    fn a_hanging_or_endless_program_is_stopped() {
        let soon = Duration::from_secs(3);
        let (result, took) = fake("exec sleep 30", 200, false);
        assert_eq!(result, Err(Unavailable::TimedOut));
        assert!(took < soon, "{took:?}");
        let (result, took) = fake("exec sleep 30", 20_000, true);
        assert_eq!(result, Err(Unavailable::NotCollected));
        assert!(took < soon, "{took:?}");
        let (result, _) = fake("exec yes", 20_000, false);
        assert_eq!(result.unwrap().len(), MAX_OUTPUT);
    }

    #[test]
    fn an_unreadable_journal_is_reported() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folders = [dir.path().join("var"), dir.path().join("run")];
        assert_eq!(readable(&folders, "id"), Err(Unavailable::Unsupported));
        let file = folders[0].join("id/system.journal");
        fs::create_dir_all(folders[0].join("id")).unwrap();
        fs::write(&file, "").unwrap();
        assert_eq!(readable(&folders, "id"), Ok(()));
        // Root reads everything.
        if !rustix::process::geteuid().is_root() {
            fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(readable(&folders, "id"), Err(Unavailable::PermissionDenied));
        }
    }

    #[test]
    fn this_boot_has_an_id() {
        assert!(valid(&boot_id().unwrap()));
    }
}
