use super::{Lifecycle, live_error, output, status};
use nerocore_ipc::{Request, Response, local::query};
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

fn wait(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "daemon transition timed out",
        ));
    }
    thread::sleep(Duration::from_millis(80));
    Ok(())
}

fn stop(dir: &Path, yes: bool) -> io::Result<()> {
    if !yes {
        let mut answer = String::new();
        if io::stdin().is_terminal() {
            eprint!("Stop monitoring and disconnect all clients? [y/N] ");
            io::stderr().flush()?;
            io::stdin().read_line(&mut answer)?;
        }
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "cancelled. Use --yes to confirm explicitly",
            ));
        }
    }
    if query(dir, Request::Stop).map_err(live_error)? != Response::Stopping {
        return Err(io::Error::other("stop was not acknowledged"));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while nerocore_ipc::local::running(dir)? {
        wait(deadline)?;
    }
    Ok(())
}

fn start(dir: &Path) -> io::Result<u32> {
    if let Ok(s) = status(dir) {
        return Ok(s.pid);
    }
    let mut cmd = nerocore_platform::background("nerocore-daemon")?;
    let exe = std::path::PathBuf::from(cmd.get_program());
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            io::Error::other(format!(
                "could not launch {} ({e}). Build both binaries with cargo build --workspace",
                exe.display()
            ))
        })?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(code) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "daemon exited during startup ({code}). Run {} in the foreground for details",
                exe.display()
            )));
        }
        if let Ok(s) = status(dir)
            && s.pid == child.id()
            && s.sequence > 0
            && s.process_age.is_some()
        {
            return Ok(s.pid);
        }
        wait(deadline)?;
    }
}

pub fn manage(dir: &Path, action: Lifecycle, as_json: bool) -> io::Result<()> {
    match action {
        Lifecycle::Stop { yes } | Lifecycle::Restart { yes } => stop(dir, yes)?,
        Lifecycle::Start => (),
    }
    let pid = if matches!(action, Lifecycle::Stop { .. }) {
        None
    } else {
        Some(start(dir)?)
    };
    if as_json {
        return output::json(&serde_json::json!({"running":pid.is_some(),"pid":pid}));
    }
    match pid {
        Some(pid) => writeln!(io::stdout(), "Monitoring active (PID {pid})"),
        None => writeln!(io::stdout(), "Monitoring stopped"),
    }
}
