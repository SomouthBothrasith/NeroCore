//! `nerocore run`: a command with a memory limit. It needs no daemon.
//! Standard output belongs to the command, so every message goes to stderr.
use nerocore_engine::limit::{Limits, check_name, parse_size};
use std::{ffi::OsString, process::ExitCode};

/// NeroCore itself failed and the command did not run. `env` and `timeout`
/// use the same code, because commands rarely do.
pub const FAILED: u8 = 125;

#[derive(clap::Args)]
pub struct Run {
    /// The most memory the job may use, such as 8G or 512M. 1G is 1024M. At least 64M.
    #[arg(long, value_name = "SIZE", value_parser = parse_size)]
    limit: u64,
    /// Slow the job down above this size. By default, nothing slows it down.
    #[arg(long, value_name = "SIZE", value_parser = parse_size)]
    soft: Option<u64>,
    /// Add a name to the job's systemd scope, to find it more easily.
    #[arg(long, value_parser = |s: &str| check_name(s).map(|()| s.to_owned()))]
    name: Option<String>,
    /// The command and its arguments. No shell is involved.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    command: Vec<OsString>,
}

/// Runs the command and returns its exit code, or NeroCore's own after an
/// error, which is always explained.
pub fn run(args: Run, json: bool) -> ExitCode {
    let result = Limits::new(args.limit, args.soft)
        .map_err(|e| (FAILED, e))
        .and_then(|limits| start(args, limits, json));
    ExitCode::from(result.unwrap_or_else(|(code, message)| {
        super::report_error(&format!("{message}. The command was not started"), json);
        code
    }))
}

#[cfg(not(target_os = "linux"))]
fn start(args: Run, _: Limits, _: bool) -> Result<u8, (u8, String)> {
    let _ = (args.name, args.command);
    Err((FAILED, "memory limits for a command need Linux".into()))
}

#[cfg(target_os = "linux")]
fn start(args: Run, limits: Limits, json: bool) -> Result<u8, (u8, String)> {
    use nerocore_engine::limit::Kill;
    use nerocore_platform::linux::limit::{Host, Signals, available_ram};
    use serde_json::json;

    let failed = |e: String| (FAILED, e);
    let ready = Host::current()
        .map_err(|e| e.to_string())
        .and_then(Host::check)
        .map_err(failed)?;
    let signals = Signals::block().map_err(|e| failed(e.to_string()))?;
    let warning = available_ram().and_then(|ram| ram_warning(limits.hard, ram));
    if let Some(warning) = &warning {
        say(json, json!({ "warning": warning }), warning);
    }
    let mut unit = String::new();
    let job = ready
        .start(
            limits,
            args.name.as_deref(),
            &args.command,
            Some(&signals),
            |_| {},
            |name, e| {
                unit = name.into();
                let started = json!({"started": {
                    "unit": name,
                    "limit_bytes": e.limits.hard,
                    "soft_limit_bytes": e.limits.soft,
                    "swap_limit_bytes": e.swap,
                    "outer_limit_bytes": e.outer,
                }});
                say(json, started, &started_text(&e, name));
            },
        )
        .map_err(|f| (f.code, f.message))?;

    let end = match job.wait(Some(&signals)) {
        Ok(end) => end,
        Err(e) => {
            let message = format!("lost track of the command, which may still run ({e})");
            super::report_error(&message, json);
            return Ok(FAILED);
        }
    };
    let code = end.code();
    let text = match end.kill {
        // Do not raise doubts about a command that succeeded or failed itself.
        Kill::Unknown if !matches!(code, 137 | 143) => None,
        kill => kill.text(limits, code != 0),
    };
    if json || text.is_some() {
        let ended = json!({"ended": {"unit": unit, "exit_code": code, "memory": end.kill}});
        say(json, ended, &text.unwrap_or_default());
    }
    Ok(code)
}

/// One line on stderr. A closed stderr must not end the job's supervisor.
#[cfg(target_os = "linux")]
fn say(json: bool, data: serde_json::Value, text: &str) {
    use std::io::Write;
    let mut err = std::io::stderr().lock();
    let _ = if json {
        writeln!(err, "{data}")
    } else {
        writeln!(err, "nerocore: {text}")
    };
}

#[cfg(target_os = "linux")]
fn ram_warning(limit: u64, available: u64) -> Option<String> {
    use nerocore_engine::limit::size_text;
    (limit > available).then(|| {
        format!(
            "warning: the limit of {} is above the {} of RAM that is available now. The computer can run out of memory before the job reaches its limit.",
            size_text(limit),
            size_text(available >> 20 << 20)
        )
    })
}

#[cfg(target_os = "linux")]
fn started_text(e: &nerocore_platform::linux::limit::Effective, unit: &str) -> String {
    use nerocore_engine::limit::size_text;
    let swap = match e.swap {
        Some(0) => "no swap".into(),
        Some(bytes) => format!("up to {} of swap", size_text(bytes)),
        None => "swap is not limited".into(),
    };
    let outer = e.outer.map_or(String::new(), |bytes| {
        format!(
            ". A group above it has a lower limit of {}",
            size_text(bytes)
        )
    });
    let slower = if e.limits.soft < e.limits.hard {
        format!(", slower above {}", size_text(e.limits.soft))
    } else {
        String::new()
    };
    format!(
        "limit {}{slower}, {swap} ({unit}){outer}",
        size_text(e.limits.hard)
    )
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use nerocore_platform::linux::limit::Effective;

    #[test]
    fn a_limit_above_the_available_ram_warns() {
        assert_eq!(ram_warning(1 << 30, 1 << 30), None);
        let text = ram_warning(8 << 30, (3 << 30) + 5).unwrap();
        assert!(
            text.contains("8 GiB is above the 3 GiB of RAM that is available"),
            "{text}"
        );
    }

    #[test]
    fn the_first_line_shows_the_limits_in_effect() {
        let limits = Limits::new(8 << 30, None).unwrap();
        let text = |swap, outer| {
            let e = Effective {
                limits,
                swap,
                outer,
            };
            started_text(&e, "x.scope")
        };
        assert_eq!(text(Some(0), None), "limit 8 GiB, no swap (x.scope)");
        let e = Effective {
            limits: Limits::new(8 << 30, Some(7 << 30)).unwrap(),
            swap: Some(0),
            outer: None,
        };
        assert_eq!(
            started_text(&e, "x.scope"),
            "limit 8 GiB, slower above 7 GiB, no swap (x.scope)"
        );
        assert!(text(None, None).contains("swap is not limited"));
        assert!(text(Some(1 << 30), None).contains("up to 1 GiB of swap"));
        assert!(text(Some(0), Some(1 << 30)).ends_with("lower limit of 1 GiB"));
    }
}
