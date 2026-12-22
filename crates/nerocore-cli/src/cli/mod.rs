mod control;
mod lifecycle;
mod output;

use clap::{Parser, Subcommand};
use nerocore_engine::metrics::{Metric, Unavailable};
use nerocore_ipc::{
    Request, Response, Status,
    local::{connect, query},
    read_response,
};
use nerocore_platform::storage::{Paths, load};
use serde_json::json;
use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    name = "nerocore",
    version,
    about = "Inspect the local NeroCore monitoring daemon"
)]
struct Args {
    /// Print JSON. Monitor emits one object per line.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Control(control::Command),
    /// Show current memory and sampler health.
    Status,
    /// Explain the current pressure level and exhaustion estimates.
    Pressure,
    /// Show recent observations, warnings and growth events.
    History,
    /// Explain where all RAM is, including memory that no process shows.
    Memory,
    /// Stream snapshots until interrupted or disconnected.
    Monitor,
    /// List the latest process scan.
    Processes,
    /// Rank processes by resident memory.
    Top {
        #[arg(long,default_value_t=10,value_parser=clap::value_parser!(u32).range(1..=4096))]
        limit: u32,
    },
    /// Show how much RAM each application really uses.
    Apps {
        #[arg(long,default_value_t=10,value_parser=clap::value_parser!(u32).range(1..=512))]
        limit: u32,
    },
    /// Manage the per-user daemon.
    #[command(subcommand)]
    Daemon(Lifecycle),
    /// Inspect the local configuration file.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Manage the records of memory shortages, which contain app names.
    #[command(subcommand)]
    Incidents(Incidents),
    /// Diagnose configuration, IPC and collection health.
    Doctor,
}

#[derive(Subcommand)]
enum Lifecycle {
    Start,
    /// Stop monitoring. Requires confirmation.
    Stop {
        #[arg(long)]
        yes: bool,
    },
    /// Stop and relaunch the daemon. Requires confirmation.
    Restart {
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum Incidents {
    /// Delete all records, also without a running daemon. Requires
    /// confirmation. Recording stays on or off.
    Delete {
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    Show,
    Validate,
}

fn status(dir: &Path) -> io::Result<Box<Status>> {
    let Response::Status(s) = query(dir, Request::Status)? else {
        return Err(io::Error::other("invalid status response"));
    };
    Ok(s)
}

fn live_error(e: io::Error) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        format!("daemon unavailable ({e}). Check 'nerocore doctor' or run 'nerocore daemon start'"),
    )
}

fn run(args: Args) -> io::Result<()> {
    let paths = Paths::discover()?;
    let dir = &paths.runtime;
    let json = args.json;
    match args.command {
        Command::Control(cmd) => control::run(dir, cmd, json),
        Command::History => {
            let Response::History(page) = query(dir, Request::History).map_err(live_error)? else {
                return Err(io::Error::other("invalid history response"));
            };
            output::history(page, json)
        }
        Command::Memory => {
            let Response::Memory(report) = query(dir, Request::Memory).map_err(live_error)? else {
                return Err(io::Error::other("invalid memory response"));
            };
            match report {
                Metric::Value(report) if json => output::json(&report),
                Metric::Value(report) => output::memory(&report, &mut io::stdout().lock()),
                Metric::Missing(Unavailable::Unsupported) => Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "the memory breakdown is not available on this system",
                )),
                Metric::Missing(reason) => Err(io::Error::other(format!(
                    "memory figures could not be read ({reason:?})"
                ))),
            }
        }
        Command::Pressure => output::pressure(status(dir).map_err(live_error)?.as_ref(), json),
        Command::Status => output::status(status(dir).map_err(live_error)?.as_ref(), json),
        Command::Monitor => {
            let mut stream = connect(dir, Request::Subscribe).map_err(live_error)?;
            loop {
                let response = read_response(&mut stream).map_err(|e| {
                    let message = format!("monitor disconnected ({e}). Run 'nerocore monitor' again after restarting the daemon.");
                    io::Error::new(io::ErrorKind::NotConnected, message)
                })?;
                match response {
                    Response::Status(s) => output::status(&s, json)?,
                    Response::Error(reason) => return Err(io::Error::other(reason)),
                    _ => return Err(io::Error::other("unexpected subscription response")),
                }
            }
        }
        Command::Processes | Command::Top { .. } => {
            let Response::Processes(list) = query(dir, Request::Processes).map_err(live_error)?
            else {
                return Err(io::Error::other("invalid scan response"));
            };
            let limit = match args.command {
                Command::Top { limit } => Some(limit as usize),
                _ => None,
            };
            output::processes(list, limit, json)
        }
        Command::Apps { limit } => {
            let Response::Processes(list) = query(dir, Request::Processes).map_err(live_error)?
            else {
                return Err(io::Error::other("invalid scan response"));
            };
            let apps = output::Apps::new(list, limit as usize);
            if json {
                output::json(&apps)
            } else {
                output::apps(&apps, &mut io::stdout().lock())
            }
        }
        Command::Config(mode) => {
            let config = load(&paths.config).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {e}", paths.config.display()),
                )
            })?;
            match mode {
                ConfigCommand::Show if json => output::json(&config),
                ConfigCommand::Show => write!(
                    io::stdout(),
                    "{}",
                    config.encode().map_err(io::Error::other)?
                ),
                ConfigCommand::Validate => {
                    let source = if paths.config.exists() {
                        "file"
                    } else {
                        "defaults"
                    };
                    if json {
                        output::json(&json!({"valid":true,"source":source,"path":paths.config}))
                    } else {
                        writeln!(
                            io::stdout(),
                            "Valid configuration ({source}) · {}",
                            paths.config.display()
                        )
                    }
                }
            }
        }
        Command::Incidents(Incidents::Delete { yes }) => {
            control::confirm("This deletes all incident records.", yes)?;
            let deleted = nerocore_platform::storage::delete_incidents(&paths.incidents)?;
            if json {
                output::json(&json!({"deleted":deleted}))
            } else {
                writeln!(io::stdout(), "Deleted {deleted} incident record(s)")
            }
        }
        Command::Daemon(action) => lifecycle::manage(dir, action, json),
        Command::Doctor => {
            let settings = load(&paths.config);
            let daemon = status(dir);
            let healthy = settings.is_ok()
                && daemon.as_ref().is_ok_and(|s| {
                    !s.config_fallback
                        && s.collection_error.is_none()
                        && s.scan_error.is_none()
                        && !output::stale(s)
                        && !(s.guard.enabled && s.guard.unavailable.is_some())
                });
            // Not part of the health check: a direct start is a normal setup.
            let service = daemon
                .as_ref()
                .ok()
                .and_then(|s| nerocore_platform::daemon::is_service(s.pid));
            let direct_reason = (service == Some(false))
                .then(nerocore_platform::daemon::direct_reason)
                .flatten();
            if json {
                output::json(&json!({
                    "healthy":healthy,"config":paths.config,"logs":paths.logs,"history":paths.history,
                    "socket":nerocore_ipc::local::path(dir),"config_error":settings.err().map(|e|e.to_string()),
                    "daemon":daemon.as_ref().ok(),"daemon_error":daemon.as_ref().err().map(|e|e.to_string()),
                    "service":service,"direct_start_reason":direct_reason,
                }))?;
            } else {
                let mut out = io::stdout();
                writeln!(
                    out,
                    "Config  {}\nEndpoint  {}",
                    paths.config.display(),
                    nerocore_ipc::local::path(dir).display()
                )?;
                if let Err(e) = settings {
                    writeln!(out, "Invalid configuration: {e}")?;
                }
                match &daemon {
                    Ok(s) => {
                        output::status(s, false)?;
                        if let Some(line) = output::service(service, direct_reason.as_deref()) {
                            writeln!(out, "{line}")?;
                        }
                        writeln!(
                            out,
                            "Native pressure events  {} · Process scan  {:?} · Error  {:?}",
                            s.native_pressure_events, s.process_age, s.scan_error
                        )?;
                        output::guard(&s.guard, &mut out)?;
                        output::killers(s, &mut out)?;
                    }
                    Err(e) => writeln!(
                        out,
                        "Daemon unavailable ({e}). Try 'nerocore daemon start'."
                    )?,
                }
            }
            if healthy {
                Ok(())
            } else {
                Err(io::Error::other("health check failed"))
            }
        }
    }
}

pub fn main() -> ExitCode {
    let args = match Args::try_parse() {
        Ok(args) => args,
        Err(e) if e.use_stderr() && std::env::args_os().any(|a| a == "--json") => {
            eprintln!("{}", json!({"error":e.to_string()}));
            return ExitCode::from(2);
        }
        Err(e) => e.exit(),
    };
    let json = args.json;
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            if json {
                eprintln!("{}", json!({"error":e.to_string()}));
            } else {
                eprintln!("nerocore: {e}");
            }
            ExitCode::from(match e.kind() {
                io::ErrorKind::NotConnected => 3,
                io::ErrorKind::Interrupted => 4,
                _ => 1,
            })
        }
    }
}
