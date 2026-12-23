use super::{Lifecycle, live_error, output, status};
use nerocore_ipc::other_version;
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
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
    nerocore_ipc::stop(dir, Duration::from_secs(10)).map_err(|e| match e.kind() {
        io::ErrorKind::TimedOut => e,
        _ => live_error(e),
    })
}

fn start(dir: &Path) -> io::Result<u32> {
    match status(dir) {
        Ok(s) => return Ok(s.pid),
        // A second daemon could not start beside it.
        Err(e) if other_version(&e).is_some() => return Err(e),
        Err(_) => {}
    }
    let mut daemon = nerocore_platform::daemon::start(|_| {})?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let pid = daemon.pid()?;
        if let Ok(s) = status(dir)
            && Some(s.pid) == pid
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
