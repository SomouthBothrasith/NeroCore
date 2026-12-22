//! Explains incident records. They are read from their files, not through the
//! daemon, so this also works after a freeze, before monitoring starts again.
use super::{control, output};
use clap::Subcommand;
use nerocore_engine::{
    incident_report::{ABOUT, IncidentReport},
    local_time::{date_time, offset},
};
use nerocore_platform::{
    storage::{self, Paths},
    utc_offset,
};
use serde::Serialize;
use serde_json::json;
use std::io::{self, Write};

#[derive(Subcommand)]
pub enum Command {
    /// Explain one record. The text contains app names.
    Show {
        /// The number in the first column of 'nerocore incidents'.
        id: u64,
        /// Replace app names with numbers, for a public bug report.
        #[arg(long)]
        hide_names: bool,
    },
    /// Delete all records, also without a running daemon. Requires
    /// confirmation. Recording stays on or off.
    Delete {
        #[arg(long)]
        yes: bool,
    },
}

const HOW: &str = "To turn it on, open Settings in the desktop app, or set 'enabled = true' under [incidents] in the configuration file and restart the daemon.";

#[derive(Serialize)]
struct Shown<'a> {
    summary: String,
    notes: Vec<String>,
    names_hidden: bool,
    #[serde(flatten)]
    report: &'a IncidentReport,
}

impl<'a> Shown<'a> {
    fn new(report: &'a IncidentReport, names_hidden: bool) -> Self {
        Self {
            summary: report.summary(&utc_offset),
            notes: report.notes(&utc_offset),
            names_hidden,
            report,
        }
    }
}

pub fn run(paths: &Paths, command: Option<Command>, as_json: bool) -> io::Result<()> {
    let dir = &paths.incidents;
    let runs = || nerocore_ipc::daemon_runs(&paths.runtime);
    match command {
        None => {
            // A damaged configuration means that the daemon uses the defaults.
            let recording = storage::load(&paths.config).is_ok_and(|c| c.incidents.enabled);
            let runs = runs();
            let mut unreadable = 0;
            let mut reports = Vec::new();
            for file in storage::newest_incidents(dir)? {
                match storage::incident_report(&file, runs) {
                    Ok(Some(mut report)) => {
                        report.chart.clear();
                        reports.push(report);
                    }
                    _ => unreadable += 1,
                }
            }
            if as_json {
                let shown: Vec<_> = reports.iter().map(|r| Shown::new(r, false)).collect();
                return output::json(
                    &json!({"recording":recording,"unreadable":unreadable,"incidents":shown}),
                );
            }
            list(&reports, unreadable, recording, &mut io::stdout().lock())
        }
        Some(Command::Show { id, hide_names }) => {
            let missing = || {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("there is no record {id}. 'nerocore incidents' lists them"),
                )
            };
            let files = storage::incidents(dir)?;
            let file = files.iter().find(|f| f.id == id).ok_or_else(missing)?;
            let mut report = storage::incident_report(file, runs())?.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "the record cannot be read")
            })?;
            if hide_names {
                report.hide_names();
            }
            if as_json {
                return output::json(&Shown::new(&report, hide_names));
            }
            write!(io::stdout(), "{}", report.text(&utc_offset, hide_names))
        }
        Some(Command::Delete { yes }) => {
            control::confirm("This deletes all incident records.", yes)?;
            let deleted = storage::delete_incidents(dir)?;
            if as_json {
                output::json(&json!({"deleted":deleted}))
            } else {
                writeln!(io::stdout(), "Deleted {deleted} incident record(s)")
            }
        }
    }
}

fn list(
    reports: &[IncidentReport],
    unreadable: usize,
    recording: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    if reports.is_empty() && recording {
        writeln!(
            out,
            "Recording is on. No memory shortage has been recorded yet."
        )?;
    } else if reports.is_empty() {
        writeln!(
            out,
            "Recording is off, and there are no records.\n{ABOUT}\n{HOW}"
        )?;
    } else {
        for r in reports {
            writeln!(
                out,
                "{}  {} {}  {}\n  {}\n",
                r.id,
                date_time(r.started, &utc_offset),
                offset(r.started, &utc_offset),
                r.title(),
                r.summary(&utc_offset)
            )?;
        }
        writeln!(
            out,
            "Growth shows a likely cause, not proof. For details: nerocore incidents show {}",
            reports[0].id
        )?;
        if !recording {
            writeln!(out, "Recording is off. {HOW}")?;
        }
    }
    if unreadable > 0 {
        writeln!(out, "Records that could not be read: {unreadable}")?;
    }
    Ok(())
}
