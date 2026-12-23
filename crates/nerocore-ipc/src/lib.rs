//! One versioned request per connection. Subscriptions receive successive status frames.
#[cfg(unix)]
pub mod local;
#[cfg(windows)]
#[path = "windows.rs"]
pub mod local;

use nerocore_engine::{
    breakdown,
    diagnostics::{Daemon, NoDaemon},
    metrics::{Metric, Unavailable},
    snapshot::{ProcessSnapshot, SystemSnapshot},
};
use serde::{
    Deserialize, Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use std::{
    io::{self, Read, Write},
    time::{Duration, Instant},
};

pub const VERSION: u16 = 9;
/// The versions of 0.1.0 to 0.2.0, whose clients can only read answers in their
/// own version. All later clients recognize a daemon of another version, see
/// [`OtherVersion`], so this range never grows.
const FIRST_CLIENTS: std::ops::RangeInclusive<u16> = 7..=8;
pub const MAX_REQUEST: usize = 65536;
pub const MAX_RESPONSE: usize = 8 * 1024 * 1024;

use nerocore_engine::{
    budget::Report,
    config::Automation,
    recovery::Decision,
    rules::{Action, Policy, Rule},
    snapshot::ProcessIdentity,
};
use std::path::PathBuf;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub identity: ProcessIdentity,
    pub executable: PathBuf,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Settings,
    List,
    Add {
        rule: Rule,
        confirmed: bool,
    },
    Protect {
        path: PathBuf,
        protected: bool,
        confirmed: bool,
    },
    Pause {
        paused: bool,
        confirmed: bool,
    },
    Preview,
    Recover {
        target: Target,
        action: Option<Action>,
        preview: bool,
        confirmed: bool,
    },
    Budget {
        target: Target,
    },
    Audit,
    /// Replace all settings. `base` is the [`Config::fingerprint`] the edit
    /// started from. Changes listed by [`Config::loosened`] need confirmation.
    ///
    /// [`Config::fingerprint`]: nerocore_engine::config::Config::fingerprint
    /// [`Config::loosened`]: nerocore_engine::config::Config::loosened
    Update {
        config: Box<nerocore_engine::config::Config>,
        base: u64,
        confirmed: bool,
    },
    /// Run one pass of the configured policy now, with every automatic check.
    Run,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Control(Box<Operation>),
    Status,
    Processes,
    Subscribe,
    History,
    /// Where all RAM is. Measured on demand in the client's thread.
    Memory,
    Stop,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub pressure: Option<nerocore_engine::pressure::Assessment>,
    pub forecast: nerocore_engine::prediction::Forecast,
    pub contributors: Vec<nerocore_engine::prediction::Contributor>,
    pub largest: Vec<nerocore_engine::prediction::Contributor>,
    pub pid: u32,
    pub sequence: u64,
    pub uptime: Duration,
    pub latest: Option<SystemSnapshot>,
    pub sample_age: Option<Duration>,
    pub collection_error: Option<Unavailable>,
    pub config_fallback: bool,
    pub native_pressure_events: bool,
    pub process_count: usize,
    pub process_age: Option<Duration>,
    pub scan_error: Option<Unavailable>,
    pub truncated: bool,
    pub interval_ms: u64,
    pub scan_interval_ms: u64,
    pub guard: GuardStatus,
    pub killers: KillerStatus,
}

/// The part of an answer that belongs in a [diagnostics report]. The texts
/// with names, such as the largest apps, are left out here.
///
/// [diagnostics report]: nerocore_engine::diagnostics
pub fn diagnostics(answer: &io::Result<Box<Status>>) -> Result<Daemon<'_>, NoDaemon> {
    let s = answer
        .as_ref()
        .map_err(|e| match (other_version(e), e.kind()) {
            (Some(OtherVersion(version)), _) => NoDaemon::OtherVersion(version),
            (_, io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => NoDaemon::NotRunning,
            _ => NoDaemon::Failed,
        })?;
    Ok(Daemon {
        uptime: s.uptime,
        metrics: s.latest.as_ref().map(|sample| &sample.data),
        pressure: s.pressure.as_ref(),
        interval_ms: s.interval_ms,
        sample_age: s.sample_age,
        collection_error: s.collection_error,
        processes: s.process_count,
        process_age: s.process_age,
        scan_error: s.scan_error,
        truncated: s.truncated,
        pressure_events: s.native_pressure_events,
        safe_defaults: s.config_fallback,
        guard_unavailable: s.guard.unavailable.as_deref(),
        guard_stopped: s.guard.stopped.as_deref(),
        guard_lock_warning: s.guard.lock_warning.as_deref(),
        killers: &s.killers.tools,
        kernel_kills: s.killers.kernel_kills,
    })
}

/// What else ends programs when memory runs low. The kernel's total since the
/// computer started is `oom_kills_total` in the latest sample.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct KillerStatus {
    /// Tools that ran as system services during the last process scan.
    pub tools: Metric<Vec<nerocore_engine::killers::Killer>>,
    /// Processes the kernel ended since the daemon started. Missing until the
    /// counter was read.
    pub kernel_kills: Metric<u64>,
    /// When the daemon last saw that count rise.
    pub last_kernel_kill: Option<u64>,
}

/// The freeze guard's settings in effect, whether it can act here and what it
/// did last.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct GuardStatus {
    pub enabled: bool,
    pub dry_run: bool,
    /// The global pause also stops the guard.
    pub paused: bool,
    /// Why the guard cannot act now. `None` when it can, or before the first
    /// check.
    pub unavailable: Option<String>,
    /// Only because no app runs that it could end. The system has what the
    /// guard needs.
    pub idle: bool,
    /// Available memory below which it asks the target to close, and below
    /// which it kills it. Unknown until total memory has been read.
    pub term_bytes: Option<u64>,
    pub kill_bytes: Option<u64>,
    /// It acts only when free swap is at or below this share of swap. 100
    /// ignores swap.
    pub swap_percent: u8,
    /// Why the guard is holding back during the current shortage.
    pub stopped: Option<String>,
    pub last: Option<Record>,
    /// Bytes of the guard's code, stack and buffers kept in RAM while it is
    /// armed.
    pub locked_bytes: Option<u64>,
    /// Why they could not be kept in RAM. The guard still works.
    pub lock_warning: Option<String>,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProcessList {
    pub budgets: Vec<nerocore_engine::budget::Usage>,
    pub findings: Vec<nerocore_engine::growth::GrowthFinding>,
    pub rows: Vec<ProcessSnapshot>,
    /// The applications the rows belong to.
    pub apps: nerocore_engine::apps::AppList,
    pub age: Option<Duration>,
    pub truncated: bool,
    pub error: Option<Unavailable>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Settings(Box<nerocore_engine::config::Config>),
    Rules {
        policy: Policy,
        automation: Automation,
    },
    Decisions(Vec<Decision>),
    Budget(Report),
    Status(Box<Status>),
    Processes(ProcessList),
    Stopping,
    History(HistoryPage),
    /// `Missing(Unsupported)` where the system cannot provide it.
    Memory(Metric<Box<breakdown::Report>>),
    Error(String),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    version: u16,
    message: T,
}

fn invalid(s: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s.to_string())
}

/// The other side of the connection is from another version of NeroCore, as
/// after an update while the daemon runs. The daemon always answers in its own
/// version. Only `stop` is understood between versions, see [`stop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OtherVersion(pub u16);

impl std::fmt::Display for OtherVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(if self.0 < VERSION {
            "NeroCore was updated. Restart monitoring to finish."
        } else {
            "This program is older than the running NeroCore. Open it again, or restart monitoring."
        })
    }
}
impl std::error::Error for OtherVersion {}

/// Whether a request failed only because the daemon has another version.
pub fn other_version(e: &io::Error) -> Option<OtherVersion> {
    e.get_ref()?.downcast_ref().copied()
}

fn read_frame(mut reader: impl Read, max: usize) -> io::Result<Vec<u8>> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let size = u32::from_be_bytes(header) as usize;
    if !(1..=max).contains(&size) {
        return Err(invalid("invalid frame length"));
    }
    let mut data = vec![0; size];
    reader.read_exact(&mut data)?;
    Ok(data)
}

fn parse<T: DeserializeOwned>(data: &[u8], version: u16) -> io::Result<T> {
    let error = match serde_json::from_slice::<Envelope<T>>(data) {
        Ok(frame) if frame.version == version => return Ok(frame.message),
        Ok(frame) => return Err(io::Error::other(OtherVersion(frame.version))),
        Err(e) => e,
    };
    // A message of another version may also have a form that is unknown here.
    match serde_json::from_slice::<Envelope<IgnoredAny>>(data) {
        Ok(frame) if frame.version != version => Err(io::Error::other(OtherVersion(frame.version))),
        _ => Err(invalid(error)),
    }
}

fn decode<T: DeserializeOwned>(reader: impl Read, max: usize) -> io::Result<T> {
    parse(&read_frame(reader, max)?, VERSION)
}

struct Buffer {
    data: Vec<u8>,
    max: usize,
}
impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.max - self.data.len() {
            return Err(invalid("frame too large"));
        }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode<T: Serialize>(writer: impl Write, message: &T, max: usize) -> io::Result<()> {
    encode_as(VERSION, writer, message, max)
}

fn encode_as<T: Serialize>(
    version: u16,
    mut writer: impl Write,
    message: &T,
    max: usize,
) -> io::Result<()> {
    let mut buf = Buffer {
        data: Vec::new(),
        max,
    };
    serde_json::to_writer(&mut buf, &Envelope { version, message }).map_err(invalid)?;
    writer.write_all(&(buf.data.len() as u32).to_be_bytes())?;
    writer.write_all(&buf.data)
}
pub fn send_request(writer: impl Write, r: Request) -> io::Result<()> {
    encode(writer, &r, MAX_REQUEST)
}
pub fn read_request(reader: impl Read) -> io::Result<Request> {
    decode(reader, MAX_REQUEST)
}
pub fn send_response(writer: impl Write, r: &Response) -> io::Result<()> {
    encode(writer, r, MAX_RESPONSE)
}
pub fn read_response(reader: impl Read) -> io::Result<Response> {
    decode(reader, MAX_RESPONSE)
}

/// The one request that is the same in every version, so that an update can
/// always be finished. Never change how it and its answer are written.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stop {
    Stop,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stopped {
    Stopping,
}

/// A request as the daemon reads it, with the version to answer in.
///
/// From the first clients it takes `stop` and nothing else. That gives no new
/// right: the socket already admits only programs of the same user, who may
/// also end the daemon with a signal. Everything that reads data, changes
/// settings or acts on a process needs the same version.
pub fn receive(reader: impl Read) -> io::Result<(u16, Request)> {
    let data = read_frame(reader, MAX_REQUEST)?;
    parse(&data, VERSION).map_or_else(
        |e| match other_version(&e) {
            Some(OtherVersion(v)) if FIRST_CLIENTS.contains(&v) => match parse(&data, v) {
                Ok(Stop::Stop) => Ok((v, Request::Stop)),
                Err(_) => Err(e),
            },
            _ => Err(e),
        },
        |request| Ok((VERSION, request)),
    )
}

/// Answer a request that [`receive`] refused.
pub fn refuse(writer: impl Write, e: &io::Error) -> io::Result<()> {
    let (version, text) = match other_version(e) {
        // They show this text. Later clients have their own.
        Some(OtherVersion(v)) if FIRST_CLIENTS.contains(&v) => (
            v,
            "the running NeroCore is newer than this program. Open the new version, or run 'nerocore daemon restart' to use this one",
        ),
        _ => (VERSION, "invalid frame or unsupported IPC version"),
    };
    encode_as(version, writer, &Response::Error(text.into()), MAX_RESPONSE)
}

/// Confirm a stop in the version of its request.
pub fn confirm_stop(writer: impl Write, version: u16) -> io::Result<()> {
    encode_as(version, writer, &Stopped::Stopping, MAX_RESPONSE)
}

/// Ask the daemon to stop, also one of another version, and wait until its
/// endpoint is gone. This reaches exactly the process that answers on this
/// user's private endpoint. No process is looked up or signalled.
pub fn stop(dir: &std::path::Path, timeout: Duration) -> io::Result<()> {
    let mut version = VERSION;
    let asked = loop {
        let mut stream = local::open(dir)?;
        encode_as(version, &mut stream, &Stop::Stop, MAX_REQUEST)?;
        match parse(&read_frame(&mut stream, MAX_RESPONSE)?, version) {
            // Ask again in the version of the daemon, but only once.
            Err(e) => match other_version(&e) {
                Some(OtherVersion(v)) if version == VERSION => version = v,
                _ => break Err(e),
            },
            Ok(Stopped::Stopping) => break Ok(()),
        }
    };
    asked.map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("stop was not acknowledged ({e})"),
        )
    })?;
    let deadline = Instant::now() + timeout;
    while local::running(dir)? {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the daemon did not stop in time",
            ));
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    Ok(())
}

/// Whether a daemon runs. A socket that a crash left behind does not count. A
/// daemon that is too busy to answer does.
pub fn daemon_runs(dir: &std::path::Path) -> bool {
    !local::query(dir, Request::Status).is_err_and(|e| {
        matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
        )
    })
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Preview,
    Skipped,
    Attempt,
    Succeeded,
    Failed,
    Rechecked,
}

// Persistent events are deliberately typed. No process names, paths, arguments,
// arbitrary error strings or environment variables can enter this representation.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Recovery {
        target: nerocore_engine::snapshot::ProcessIdentity,
        action: Option<nerocore_engine::rules::Action>,
        outcome: Outcome,
    },
    BudgetWarning {
        target: nerocore_engine::snapshot::ProcessIdentity,
    },
    Observation,
    Transition {
        from: nerocore_engine::pressure::Level,
    },
    Growth {
        identity: nerocore_engine::snapshot::ProcessIdentity,
        score: u8,
        from_bytes: u64,
        to_bytes: u64,
        elapsed_ms: u64,
    },
    /// The freeze guard asked `target` to close, or killed it. The record's
    /// byte counts are available memory before the signal and afterwards.
    Guard {
        target: nerocore_engine::snapshot::ProcessIdentity,
        kill: bool,
        outcome: Outcome,
        /// Processes signalled together: more than one when the guard ended
        /// the target's whole application scope.
        #[serde(default = "one")]
        processes: u32,
    },
    /// The kernel's out-of-memory killer ended `count` processes. They can
    /// have reached the limit of one cgroup while the computer had free memory.
    /// Which processes is not known. Kills in quick succession share a record.
    KernelKills {
        count: u64,
    },
    WarningQueued,
    WarningDelivered,
    WarningFailed,
    FollowUp,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub unix_seconds: u64,
    pub event: Event,
    pub level: nerocore_engine::pressure::Level,
    pub before_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub utilization_bps: Option<u16>,
}

#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct HistoryPage {
    #[serde(default)]
    pub timeline: std::collections::VecDeque<Record>,
    pub enabled: bool,
    pub persistence_error: bool,
    pub dropped: u64,
    pub events: std::collections::VecDeque<Record>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn framing_and_version_validation() {
        let mut data = Vec::new();
        send_request(&mut data, Request::Status).unwrap();
        assert_eq!(read_request(&data[..]).unwrap(), Request::Status);
        assert!(read_request(&data[..data.len() - 1]).is_err());
        for payload in [
            r#"{"version":8,"message":"status"}"#,
            r#"{"version":9,"message":"stop","extra":0}"#,
            r#"{"version":9,"message":"other"}"#,
            r#"{"version":9,"message":{"control":{"budget":{"target":{"identity":{"pid":3,"start_ticks":4,"other":true},"executable":"/app"}}}}}"#,
            r#"{"version":9,"message":{"control":{"pause":{"paused":false,"confirmed":false,"confirmed":true}}}}"#,
            "{",
        ] {
            let mut data = (payload.len() as u32).to_be_bytes().to_vec();
            data.extend(payload.as_bytes());
            assert!(read_request(&data[..]).is_err());
        }
        assert!(read_request(&u32::MAX.to_be_bytes()[..]).is_err());
        assert!(encode(io::sink(), &Request::Status, 2).is_err());
        let mut data = Vec::new();
        send_response(&mut data, &Response::Stopping).unwrap();
        assert_eq!(read_response(&data[..]).unwrap(), Response::Stopping);
    }

    #[test]
    fn records_of_earlier_versions_still_load() {
        for (line, event) in [
            (
                r#"{"unix_seconds":5,"event":"WarningDelivered","level":"High","before_bytes":null,"available_bytes":9,"utilization_bps":7000}"#,
                Event::WarningDelivered,
            ),
            // 0.1.0 had no process count.
            (
                r#"{"unix_seconds":5,"event":{"Guard":{"target":{"pid":4,"start_ticks":2},"kill":true,"outcome":"Succeeded"}},"level":"High","before_bytes":null,"available_bytes":9,"utilization_bps":null}"#,
                Event::Guard {
                    target: ProcessIdentity {
                        pid: 4,
                        start_ticks: 2,
                    },
                    kill: true,
                    outcome: Outcome::Succeeded,
                    processes: 1,
                },
            ),
            (
                r#"{"unix_seconds":5,"event":{"KernelKills":{"count":3}},"level":"High","before_bytes":null,"available_bytes":9,"utilization_bps":null}"#,
                Event::KernelKills { count: 3 },
            ),
        ] {
            let record: Record = serde_json::from_str(line).unwrap();
            assert_eq!(record.event, event);
        }
    }

    /// The largest rows and apps a scan can hold, with long program paths.
    #[test]
    fn a_full_process_list_fits_in_one_response() {
        use nerocore_engine::{
            apps::{App, AppList, MAX_APPS},
            growth::GrowthFinding,
            metrics::Sample,
            snapshot::{ProcessMetrics, Protection},
        };
        let big = Metric::Value(u64::MAX);
        // JSON writes a control character as six bytes. Linux names have 15.
        let name = Metric::Value("\u{1}".repeat(15));
        let mut row = ProcessMetrics::new(u32::MAX);
        row.start_ticks = big;
        row.name = name.clone();
        row.executable = Metric::Value(format!("/{}", "x".repeat(799)).into());
        row.resident_bytes = big;
        row.private_bytes = big;
        row.virtual_bytes = big;
        row.swap_bytes = big;
        row.app = Metric::Value(MAX_APPS as u32 - 1);
        row.growth_bytes_per_second = Metric::Value(i64::MIN);
        row.cpu_bps = Metric::Value(u32::MAX);
        row.parent_pid = Metric::Value(u32::MAX);
        row.owner_id = Metric::Value(u32::MAX.to_string());
        row.protection = Metric::Value(Protection::UserProtected);
        let identity = row.identity().unwrap();
        let time = Duration::new(u32::MAX.into(), 999_999_999);
        let app = App {
            name,
            // A folder name has at most 255 bytes, and systemd uses backslashes.
            unit: Some("\\".repeat(255)),
            processes: u32::MAX,
            app_bytes: big,
            cache_bytes: big,
            swap_bytes: big,
            total_bytes: big,
            estimate: false,
        };
        let finding = GrowthFinding {
            identity,
            score: 100,
            from_bytes: u64::MAX,
            to_bytes: u64::MAX,
            elapsed_ms: u64::MAX,
            explanation: "x".repeat(200),
        };
        let list = Response::Processes(ProcessList {
            budgets: vec![],
            findings: vec![finding; 4096],
            rows: vec![
                Sample {
                    collected_at: time,
                    data: row,
                };
                4096
            ],
            apps: AppList {
                apps: vec![app; MAX_APPS],
                truncated: true,
                unavailable: None,
            },
            age: Some(time),
            truncated: true,
            error: None,
        });
        let mut data = Vec::new();
        send_response(&mut data, &list).unwrap();
        assert_eq!(read_response(&data[..]).unwrap(), list);
    }
}
