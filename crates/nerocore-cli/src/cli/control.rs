use super::output;
use clap::{Args, Subcommand};
use nerocore_engine::{
    metrics::Metric,
    rules::{Action, Rule},
};
use nerocore_ipc::{Operation, Request, Response, Target, local::query};
use std::{
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub enum Command {
    /// Inspect or add executable rules.
    #[command(subcommand)]
    Rules(Rules),
    /// Exclude an executable from intervention.
    Protect { path: PathBuf },
    /// Removing protection may expose unsaved work to approved actions.
    Unprotect {
        path: PathBuf,
        #[arg(long)]
        yes: bool,
    },
    /// Pause or resume policy actions while monitoring continues.
    #[command(subcommand)]
    Automation(Automation),
    /// Preview up to 32 matches or request a single approved step.
    Recover {
        #[arg(long, required_unless_present = "pid", conflicts_with = "yes")]
        dry_run: bool,
        #[arg(long)]
        pid: Option<u32>,
        /// Reject a reused PID if you know the creation ticks.
        #[arg(long, requires = "pid")]
        start_ticks: Option<u64>,
        /// Use release on any platform. Linux also supports pause, close, terminate and enforce. Actions can lose unsaved work.
        #[arg(long,requires="pid",value_parser=action)]
        action: Option<Action>,
        /// Confirm the selected action and accept its risks.
        #[arg(long, requires = "action")]
        yes: bool,
    },
    /// Read native limit eligibility and effective values for one process.
    Budget {
        #[arg(long)]
        pid: u32,
    },
    /// Read the bounded recovery audit.
    Audit,
    /// Configure the freeze guard. When memory is nearly exhausted, it closes
    /// or kills your largest application without asking.
    #[command(subcommand)]
    Guard(Guard),
}

#[derive(Subcommand)]
pub enum Guard {
    /// Show the guard's settings, availability and last action.
    Show,
    /// Turn the guard on. Requires confirmation, because unsaved work in the
    /// application it ends is lost.
    Enable {
        /// Record what it would do without ending anything.
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        yes: bool,
    },
    /// Turn the guard off.
    Disable,
    /// Change thresholds. Acting with more memory left, waiting less or
    /// acting more often requires confirmation.
    Set {
        /// Ask the application to close below this share of RAM available (2–20).
        #[arg(long)]
        term_percent: Option<u8>,
        /// Kill it below this share (1 to below the close threshold).
        #[arg(long)]
        kill_percent: Option<u8>,
        /// Act only when free swap is at or below this share of swap. 100 ignores swap.
        #[arg(long)]
        swap_percent: Option<u8>,
        /// Seconds to wait for the application to close before killing it.
        #[arg(long)]
        term_wait_seconds: Option<u64>,
        /// Most actions within the window.
        #[arg(long)]
        max_actions: Option<usize>,
        #[arg(long)]
        window_seconds: Option<u64>,
        #[arg(long)]
        dry_run: Option<bool>,
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum Automation {
    Pause,
    Resume {
        #[arg(long)]
        yes: bool,
    },
}
#[derive(Subcommand)]
pub enum Rules {
    List,
    Add(Add),
}
#[derive(Args)]
pub struct Add {
    #[arg(long)]
    name: String,
    /// Repeat for a group. Use the absolute executable path from the scan.
    #[arg(long, required = true)]
    exe: Vec<PathBuf>,
    #[arg(long)]
    soft_mib: Option<u64>,
    #[arg(long)]
    hard_mib: Option<u64>,
    #[arg(long)]
    no_warn: bool,
    #[arg(long)]
    protected: bool,
    #[arg(long)]
    disposable: bool,
    #[arg(long)]
    track_children: bool,
    /// Unix timestamp.
    #[arg(long, default_value_t = 0)]
    disabled_until: u64,
    /// Repeat for each approval. Use release on any platform. Linux also supports pause, close, terminate and enforce.
    #[arg(long,value_parser=action)]
    action: Vec<Action>,
    /// Dedicated existing nerocore-*.scope.
    #[arg(long)]
    scope: Option<String>,
    /// Accept stalls, allocation failures and possible workload termination.
    #[arg(long)]
    accept_limit_risk: bool,
    #[arg(long)]
    yes: bool,
}

fn action(s: &str) -> Result<Action, String> {
    if !cfg!(target_os = "linux") && matches!(s, "pause" | "close" | "terminate" | "enforce") {
        return Err("Only cooperative release is supported here. Use the budget command to inspect existing limits.".into());
    }
    match s {
        "release" => Ok(Action::Release),
        "pause" => Ok(Action::Pause),
        "close" => Ok(Action::Close),
        "terminate" => Ok(Action::Terminate),
        "enforce" => Ok(Action::Enforce),
        _ => Err("expected release, pause, close, terminate or enforce".into()),
    }
}
pub(super) fn confirm(risk: &str, yes: bool) -> io::Result<()> {
    if yes {
        return Ok(());
    }
    let mut input = String::new();
    if io::stdin().is_terminal() {
        eprint!("{risk} Continue? [y/N] ");
        io::stderr().flush()?;
        io::stdin().read_line(&mut input)?;
    }
    if !matches!(input.trim().to_ascii_lowercase().as_str(), "yes" | "y") {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            format!("{risk} Cancelled. Use --yes to confirm explicitly"),
        ));
    }
    Ok(())
}

fn target(dir: &Path, pid: u32, ticks: Option<u64>) -> io::Result<Target> {
    let Response::Processes(scan) = query(dir, Request::Processes)? else {
        return Err(io::Error::other("invalid scan"));
    };
    let row = scan
        .rows
        .into_iter()
        .find(|s| s.data.pid == pid)
        .ok_or_else(|| io::Error::other("PID missing from latest scan"))?
        .data;
    let id = row
        .identity()
        .map_err(|_| io::Error::other("unknown identity"))?;
    if ticks.is_some_and(|t| t != id.start_ticks) {
        return Err(io::Error::other("stale process identity"));
    }
    let Metric::Value(executable) = row.executable else {
        return Err(io::Error::other("unknown executable"));
    };
    Ok(Target {
        identity: id,
        executable,
    })
}
fn call(dir: &Path, op: Operation) -> io::Result<Response> {
    query(dir, Request::Control(Box::new(op)))
}

/// Why protecting `path` may not protect what the user means. Protection goes
/// by the program that runs, and many commands are scripts that start another.
fn protection_note(path: &Path) -> Option<String> {
    let mut start = [0; 2];
    let what = match std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut start)) {
        Ok(()) if &start == b"#!" => "is a script. The program that it starts is not protected",
        Err(e) if e.kind() == io::ErrorKind::NotFound => "does not exist",
        _ => return None,
    };
    Some(format!(
        "{} {what}. Use the path of the running program from 'nerocore processes --json'.",
        path.display()
    ))
}

/// The settings the daemon holds.
fn settings(dir: &Path) -> io::Result<Box<nerocore_engine::config::Config>> {
    match call(dir, Operation::Settings)? {
        Response::Settings(current) => Ok(current),
        _ => Err(io::Error::other("invalid settings response")),
    }
}

/// Edit the guard settings the daemon holds, confirming any loosening.
fn guard(dir: &Path, command: Guard) -> io::Result<Operation> {
    let current = settings(dir)?;
    let mut next = current.clone();
    let g = &mut next.guard;
    let yes = match command {
        Guard::Show => unreachable!("handled by the caller"),
        Guard::Enable { dry_run, yes } => {
            g.enabled = true;
            g.dry_run = dry_run;
            yes
        }
        Guard::Disable => {
            g.enabled = false;
            false
        }
        Guard::Set {
            term_percent,
            kill_percent,
            swap_percent,
            term_wait_seconds,
            max_actions,
            window_seconds,
            dry_run,
            yes,
        } => {
            g.term_percent = term_percent.unwrap_or(g.term_percent);
            g.kill_percent = kill_percent.unwrap_or(g.kill_percent);
            g.swap_percent = swap_percent.unwrap_or(g.swap_percent);
            g.term_wait_seconds = term_wait_seconds.unwrap_or(g.term_wait_seconds);
            g.max_actions = max_actions.unwrap_or(g.max_actions);
            g.window_seconds = window_seconds.unwrap_or(g.window_seconds);
            g.dry_run = dry_run.unwrap_or(g.dry_run);
            yes
        }
    };
    next.validate().map_err(io::Error::other)?;
    let changes = next.loosened(&current);
    if !changes.is_empty() {
        confirm(&format!("{}.", changes.join(". ")), yes)?;
    }
    Ok(Operation::Update {
        base: current.fingerprint(),
        config: next,
        confirmed: !changes.is_empty(),
    })
}

pub fn run(dir: &Path, command: Command, json: bool) -> io::Result<()> {
    let op = match command {
        Command::Audit => Operation::Audit,
        Command::Guard(Guard::Show) => {
            let status = super::status(dir)?;
            let reach = output::reach(Some(&*settings(dir)?));
            if json {
                let mut shown = serde_json::to_value(&status.guard)?;
                shown["reach"] = output::reach_json(reach.as_ref());
                return output::json(&shown);
            }
            return output::guard(&status.guard, reach.as_ref(), &mut io::stdout().lock());
        }
        Command::Guard(g) => guard(dir, g)?,
        Command::Budget { pid } => Operation::Budget {
            target: target(dir, pid, None)?,
        },
        Command::Rules(Rules::List) => Operation::List,
        Command::Rules(Rules::Add(a)) => {
            let rule = Rule {
                name: a.name,
                executables: a.exe,
                soft_mib: a.soft_mib,
                hard_mib: a.hard_mib,
                warn: !a.no_warn,
                protected: a.protected,
                disposable: a.disposable,
                track_children: a.track_children,
                disabled_until: a.disabled_until,
                actions: a.action,
                scope: a.scope,
                accept_limit_risk: a.accept_limit_risk,
            };
            rule.validate().map_err(io::Error::other)?;
            if !rule.actions.is_empty() {
                let risks = rule
                    .actions
                    .iter()
                    .map(|a| a.risk())
                    .collect::<Vec<_>>()
                    .join(" ");
                confirm(
                    &format!(
                        "Approve {:?} for {:?}? {risks}",
                        rule.actions, rule.executables
                    ),
                    a.yes,
                )?;
            }
            Operation::Add {
                rule,
                confirmed: true,
            }
        }
        Command::Protect { path } => Operation::Protect {
            path,
            protected: true,
            confirmed: false,
        },
        Command::Unprotect { path, yes } => {
            confirm("Removing protection may put unsaved work at risk.", yes)?;
            Operation::Protect {
                path,
                protected: false,
                confirmed: true,
            }
        }
        Command::Automation(Automation::Pause) => Operation::Pause {
            paused: true,
            confirmed: false,
        },
        Command::Automation(Automation::Resume { yes }) => {
            confirm("Resuming approved actions may lose unsaved work.", yes)?;
            Operation::Pause {
                paused: false,
                confirmed: true,
            }
        }
        Command::Recover {
            pid: None,
            dry_run: true,
            ..
        } => Operation::Preview,
        Command::Recover {
            pid: Some(pid),
            dry_run,
            start_ticks,
            action,
            yes,
        } => {
            if !dry_run && action.is_none() {
                return Err(io::Error::other("use --dry-run or specify --action"));
            }
            let target = target(dir, pid, start_ticks)?;
            if let Some(step) = action
                && !dry_run
            {
                let preview = call(
                    dir,
                    Operation::Recover {
                        target: target.clone(),
                        action,
                        preview: true,
                        confirmed: false,
                    },
                )?;
                let Response::Decisions(d) = preview else {
                    return Err(io::Error::other("invalid preview"));
                };
                let decision = d
                    .first()
                    .filter(|d| d.target == target.identity)
                    .ok_or_else(|| io::Error::other("missing preview"))?;
                if !decision.eligible || decision.action != action {
                    return Err(io::Error::other(decision.reason.clone()));
                }
                confirm(
                    &format!(
                        "{step:?} {:?} (PID {pid}, start {})? {}",
                        target.executable,
                        target.identity.start_ticks,
                        step.risk()
                    ),
                    yes,
                )?;
            }
            Operation::Recover {
                target,
                action,
                preview: dry_run,
                confirmed: !dry_run,
            }
        }
        Command::Recover { .. } => return Err(io::Error::other("specify --pid or use --dry-run")),
    };
    let protected = match &op {
        Operation::Protect {
            path,
            protected: true,
            ..
        } => std::slice::from_ref(path),
        Operation::Add { rule, .. } if rule.protected => &rule.executables,
        _ => &[],
    };
    let notes: Vec<_> = protected
        .iter()
        .filter_map(|p| protection_note(p))
        .collect();
    let response = call(dir, op)?;
    for note in notes {
        if json {
            eprintln!("{}", serde_json::json!({"warning": note}));
        } else {
            eprintln!("nerocore: {note}");
        }
    }
    let mut out = io::stdout();
    match response {
        Response::History(page) => output::history(page, json),
        Response::Rules { policy, automation } => {
            if json {
                return output::json(&serde_json::json!({"policy":policy,"automation":automation}));
            }
            writeln!(
                out,
                "Automation enabled={} paused={} dry_run={} termination={}",
                automation.enabled,
                automation.paused,
                automation.dry_run,
                automation.allow_termination
            )?;
            for path in policy.protected {
                writeln!(out, "Protected  {}", path.display())?;
            }
            for r in policy.rules {
                writeln!(
                    out,
                    "{}  {:?}  soft={:?} MiB hard={:?} MiB  actions={:?}",
                    r.name, r.executables, r.soft_mib, r.hard_mib, r.actions
                )?;
                writeln!(
                    out,
                    "  warn={} protected={} disposable={} children={} disabled_until={} scope={:?} limit_consent={}",
                    r.warn,
                    r.protected,
                    r.disposable,
                    r.track_children,
                    r.disabled_until,
                    r.scope,
                    r.accept_limit_risk
                )?;
            }
            Ok(())
        }
        Response::Decisions(decisions) => {
            if json {
                return output::json(&decisions);
            }
            if decisions.is_empty() {
                writeln!(out, "No matching processes in the latest scan.")?;
            }
            for d in decisions {
                writeln!(
                    out,
                    "PID {} (start {}) · {} · {:?} {:?} · {:?} · available {:?} bytes · RSS {:?} bytes",
                    d.target.pid,
                    d.target.start_ticks,
                    d.rule.as_deref().unwrap_or("no matching rule"),
                    d.stage,
                    d.action,
                    d.level,
                    d.available_bytes,
                    d.rss_bytes
                )?;
                writeln!(out, "  {} {}", d.reason, d.risk)?;
            }
            Ok(())
        }
        Response::Settings(config) => {
            let status = super::status(dir)?;
            if json {
                return output::json(
                    &serde_json::json!({"guard":config.guard,"status":status.guard}),
                );
            }
            let reach = output::reach(Some(&config));
            output::guard(&status.guard, reach.as_ref(), &mut out)
        }
        Response::Budget(report) => {
            if json {
                return output::json(&report);
            }
            if !cfg!(target_os = "linux") {
                return writeln!(out, "{:?} · {}", report.mode, report.reason);
            }
            writeln!(
                out,
                "{:?} · {}\ncgroup v2={} memory controller={} user scope={} delegated={} PSI={}\nmemory.high={} memory.max={}",
                report.mode,
                report.reason,
                report.cgroup_v2,
                report.memory_controller,
                report.user_scope,
                report.delegated,
                report.psi,
                report.memory_high.as_deref().unwrap_or("unknown"),
                report.memory_max.as_deref().unwrap_or("unknown")
            )
        }
        _ => Err(io::Error::other("invalid policy response")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protecting_a_script_or_a_missing_file_is_not_silent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app");
        assert!(protection_note(&path).unwrap().contains("does not exist"));
        std::fs::write(&path, "#!/bin/sh\nexec /opt/app/app\n").unwrap();
        assert!(protection_note(&path).unwrap().contains("is a script"));
        std::fs::write(&path, "\x7fELF").unwrap();
        assert_eq!(protection_note(&path), None);
    }
}
