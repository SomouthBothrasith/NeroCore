//! The text that people copy into a public bug report. `nerocore doctor
//! --report` and "Copy diagnostics" in the desktop app both show it.
//!
//! It must not name a person, computer, app, file or folder. Removing names
//! from a text is not safe, because they can be anywhere, also in an error
//! message. So no text from outside is ever copied: [`Text`] takes only words
//! of this program and numbers. Everything else, such as a path or an error, is
//! compared with fixed lists, and the report has the entry of the list.
use crate::{
    config::{Config, GpuDrivers},
    killers::Killer,
    metrics::{Metric, Unavailable},
    pressure::{Assessment, Confidence, Level},
    snapshot::SystemMetrics,
};
use std::{path::Path, time::Duration};
use text::Text;

mod text {
    /// Keep it this way: a method that takes a `String` or a `&str` of any
    /// lifetime and copies it would let private data into the report.
    #[derive(Default)]
    pub struct Text(String);

    impl Text {
        pub fn say(&mut self, words: &'static str) -> &mut Self {
            self.0.push_str(words);
            self
        }
        pub fn number(&mut self, n: impl Into<u64>) -> &mut Self {
            self.0.push_str(&n.into().to_string());
            self
        }
        pub fn tenths(&mut self, n: f64) -> &mut Self {
            self.0.push_str(&format!("{n:.1}"));
            self
        }
        /// The digits and dots at the start of a version, such as `6.8.0` of
        /// `6.8.0-45-generic`. The rest of it can be anything.
        pub fn version(&mut self, version: &str) -> &mut Self {
            let digits = version
                .bytes()
                .take_while(|b| b.is_ascii_digit() || *b == b'.');
            self.0.extend(digits.take(16).map(char::from));
            self
        }
        pub fn list(&mut self, words: impl IntoIterator<Item = &'static str>) -> &mut Self {
            for (i, word) in words.into_iter().enumerate() {
                self.say(if i > 0 { ", " } else { "" }).say(word);
            }
            self
        }
        pub fn finish(self) -> String {
            self.0
        }
    }
}

/// What a client found on this computer, as it was read. Nothing in here is
/// copied into the report.
pub struct Local {
    /// The text of `/etc/os-release`.
    pub os_release: Option<String>,
    pub kernel: Option<String>,
    /// `XDG_CURRENT_DESKTOP` and `XDG_SESSION_TYPE`.
    pub desktop: Option<String>,
    pub session: Option<String>,
    pub home: String,
    /// The path of the running program.
    pub program: String,
    /// The folder variables that are set, such as `XDG_CONFIG_HOME`.
    pub folders: Vec<(String, String)>,
    /// Installed copies besides this one.
    pub copies: usize,
    /// Whether the daemon runs as the systemd service.
    pub service: Option<bool>,
    /// Why the daemon would be started without the service.
    pub direct_reason: Option<String>,
    pub settings_file: bool,
    /// The settings, or why the file cannot be used.
    pub settings: Result<Config, String>,
    /// Incident records on disk, if the folder can be read.
    pub records: Option<usize>,
}

/// What the daemon says. It has more texts with names in them, which have no
/// place here.
pub struct Daemon<'a> {
    pub uptime: Duration,
    pub metrics: Option<&'a SystemMetrics>,
    pub pressure: Option<&'a Assessment>,
    pub interval_ms: u64,
    pub sample_age: Option<Duration>,
    pub collection_error: Option<Unavailable>,
    pub processes: usize,
    pub process_age: Option<Duration>,
    pub scan_error: Option<Unavailable>,
    pub truncated: bool,
    pub pressure_events: bool,
    pub safe_defaults: bool,
    pub guard_unavailable: Option<&'a str>,
    pub guard_stopped: Option<&'a str>,
    pub guard_lock_warning: Option<&'a str>,
    pub killers: &'a Metric<Vec<Killer>>,
    pub kernel_kills: Metric<u64>,
}

/// Why there is no answer.
pub enum NoDaemon {
    NotRunning,
    /// It speaks another version of the protocol.
    OtherVersion(u16),
    Failed,
}

/// Part of a message, and what the report says instead of it.
type Reasons = [(&'static str, &'static str)];

/// The messages of `nerocore-platform` about the service. The first match
/// counts.
const DIRECT: &Reasons = &[
    (
        "in the systemd user manager, ",
        "systemd uses other folders than this session",
    ),
    (
        "the systemd user manager is not available",
        "the systemd user manager is not available",
    ),
    (
        "the systemd user manager has a different",
        "systemd has another home folder or session bus than this session",
    ),
    (
        "XDG_RUNTIME_DIR is not",
        "the runtime folder is not the usual one",
    ),
    ("HOME is not set", "HOME is not set"),
    (
        "is not the default",
        "an XDG folder is not at its usual place",
    ),
    (
        " does not run ",
        "the service belongs to another copy of NeroCore",
    ),
    (".service is not-found", "the service is not installed"),
    (".service is masked", "the service is blocked (masked)"),
    ("this platform has no", "this system has no service"),
];
const GUARD: &Reasons = &[
    (
        "needs the unified cgroup v2",
        "this system has no cgroup v2",
    ),
    (
        "No open app runs in its own systemd scope",
        "no open app runs in its own systemd scope",
    ),
    (
        "The process list is unreadable",
        "the process list cannot be read",
    ),
    ("available on Linux only", "it is for Linux only"),
];
const STOPPED: &Reasons = &[
    ("reached its limit of", "it reached its action limit"),
    (
        "found no application it may end",
        "it found no app that it may end",
    ),
    (
        "NeroCore may not end it",
        "a program that it may not end took the freed memory",
    ),
    ("is still running", "the last app did not end"),
    (
        "did not rise enough",
        "its last action did not free enough memory",
    ),
];
const LOCK: &Reasons = &[
    (
        "The memory lock limit is",
        "the memory lock limit is too low",
    ),
    ("Locking the freeze guard's code", "locking its code failed"),
];
const SETTINGS: &Reasons = &[
    (
        "unknown field",
        "it has a setting that this version does not know",
    ),
    (
        "unsupported configuration version",
        "it has an unknown version number",
    ),
    ("exceeds 64 KiB", "it is too large"),
    ("ermission denied", "reading it is not permitted"),
    ("TOML parse error", "it has a typing error or a wrong value"),
];
/// `ID` in `/etc/os-release`.
const SYSTEMS: [&str; 30] = [
    "almalinux",
    "alpine",
    "arch",
    "bazzite",
    "cachyos",
    "centos",
    "debian",
    "elementary",
    "endeavouros",
    "fedora",
    "garuda",
    "gentoo",
    "kali",
    "linuxmint",
    "manjaro",
    "neon",
    "nixos",
    "nobara",
    "opensuse-leap",
    "opensuse-tumbleweed",
    "pop",
    "raspbian",
    "rhel",
    "rocky",
    "slackware",
    "solus",
    "suse",
    "ubuntu",
    "void",
    "zorin",
];
const DESKTOPS: [&str; 20] = [
    "Budgie",
    "COSMIC",
    "Deepin",
    "GNOME",
    "Hyprland",
    "KDE",
    "LXDE",
    "LXQt",
    "MATE",
    "Pantheon",
    "Unity",
    "X-Cinnamon",
    "XFCE",
    "i3",
    "labwc",
    "niri",
    "river",
    "sway",
    "ubuntu",
    "wayfire",
];
const SESSIONS: [&str; 3] = ["wayland", "x11", "tty"];
/// The folder variables and where they point without them.
const FOLDERS: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", ".config"),
    ("XDG_STATE_HOME", ".local/state"),
    ("XDG_CACHE_HOME", ".cache"),
    ("XDG_DATA_HOME", ".local/share"),
];
pub const RUNTIME: &str = "XDG_RUNTIME_DIR";

/// The variables that [`Local::folders`] is made from.
pub fn folder_variables() -> impl Iterator<Item = &'static str> {
    FOLDERS.iter().map(|f| f.0).chain([RUNTIME])
}

/// The fixed words for a message, never the message itself.
fn reason(message: &str, known: &Reasons) -> &'static str {
    known
        .iter()
        .find(|(part, _)| message.contains(part))
        .map_or(
            "of another reason ('nerocore doctor' shows it)",
            |(_, words)| words,
        )
}

fn one_of(word: &str, known: &[&'static str]) -> Option<&'static str> {
    known.iter().find(|k| k.eq_ignore_ascii_case(word)).copied()
}

/// A value of `/etc/os-release`.
fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines().find_map(|l| {
        let value = l.strip_prefix(name)?.strip_prefix('=')?;
        Some(value.trim().trim_matches(['"', '\'']))
    })
}

fn missing(why: Unavailable) -> &'static str {
    match why {
        Unavailable::NotCollected => "not read yet",
        Unavailable::Unsupported => "not supported here",
        Unavailable::PermissionDenied => "permission denied",
        Unavailable::ProcessExited => "the process ended",
        Unavailable::TimedOut => "timed out",
        Unavailable::InvalidData => "invalid data",
        Unavailable::Io => "read error",
    }
}

fn size(t: &mut Text, value: Metric<u64>) -> &mut Text {
    match value {
        Metric::Value(n) => t.tenths(n as f64 / (1u64 << 30) as f64).say(" GiB"),
        Metric::Missing(why) => t.say("unknown (").say(missing(why)).say(")"),
    }
}

fn age(t: &mut Text, age: Option<Duration>) -> &mut Text {
    match age {
        Some(age) => t.tenths(age.as_secs_f64()).say(" seconds ago"),
        None => t.say("none yet"),
    }
}

fn on(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

/// Where the program is, without the path.
fn place(program: &str, home: &str) -> &'static str {
    let folder = Path::new(program).parent();
    let is = |path: &Path| folder == Some(path);
    let mut parts = folder.iter().flat_map(|f| f.iter().rev());
    if is(Path::new("/usr/bin")) {
        "/usr/bin, as from a package"
    } else if is(Path::new("/usr/local/bin")) {
        "/usr/local/bin"
    } else if !home.is_empty() && is(&Path::new(home).join(".local/bin")) {
        ".local/bin in the home folder"
    } else if parts.next().is_some_and(|p| p == "debug" || p == "release")
        && parts.next().is_some_and(|p| p == "target")
    {
        "a build from source"
    } else {
        "another folder"
    }
}

/// The folder variables that point somewhere unusual.
fn moved(local: &Local) -> Vec<&'static str> {
    let changed = |name: &str, usual: &dyn Fn(&Path) -> bool| {
        let value = local.folders.iter().find(|(n, _)| n == name);
        value.is_some_and(|(_, v)| v.starts_with('/') && !usual(Path::new(v)))
    };
    let mut names: Vec<_> = FOLDERS
        .iter()
        .filter(|(name, usual)| changed(name, &|p| p == Path::new(&local.home).join(usual)))
        .map(|f| f.0)
        .collect();
    let user = |p: &Path| {
        let id = p.strip_prefix("/run/user").ok().and_then(Path::to_str);
        id.is_some_and(|id| id.parse::<u32>().is_ok())
    };
    if changed(RUNTIME, &user) {
        names.push(RUNTIME);
    }
    names
}

fn system(t: &mut Text, local: &Local) {
    t.say("NeroCore: version ")
        .say(env!("CARGO_PKG_VERSION"))
        .say("\nSystem: ")
        .say(std::env::consts::OS)
        .say(" ")
        .say(std::env::consts::ARCH);
    if let Some(text) = &local.os_release {
        t.say(", ");
        match field(text, "ID").and_then(|id| one_of(id, &SYSTEMS)) {
            Some(id) => t.say(id),
            None => t.say("another distribution"),
        };
        let like = field(text, "ID_LIKE").unwrap_or_default();
        let like: Vec<_> = like
            .split_whitespace()
            .filter_map(|id| one_of(id, &SYSTEMS))
            .collect();
        if !like.is_empty() {
            t.say(" (like ").list(like).say(")");
        }
        if let Some(version) = field(text, "VERSION_ID") {
            t.say(" ").version(version);
        }
    }
    if let Some(kernel) = &local.kernel {
        t.say(", kernel ").version(kernel);
    }
    if local.desktop.is_some() || local.session.is_some() {
        t.say("\nDesktop: ");
        let desktops = local.desktop.as_deref().unwrap_or_default();
        let known: Vec<_> = desktops
            .split(':')
            .filter_map(|d| one_of(d, &DESKTOPS))
            .collect();
        if known.is_empty() {
            t.say("another or none");
        }
        let session = local.session.as_deref().unwrap_or_default();
        t.list(known)
            .say(", session type ")
            .say(one_of(session, &SESSIONS).unwrap_or("unknown"));
    }
    t.say("\nInstalled in: ")
        .say(place(&local.program, &local.home))
        .say("\nOther installed copies: ")
        .number(local.copies as u64)
        .say("\nChanged folder variables: ");
    let moved = moved(local);
    if moved.is_empty() {
        t.say("none");
    }
    t.list(moved);
}

fn monitoring(t: &mut Text, local: &Local, daemon: &Result<Daemon, NoDaemon>) {
    t.say("\n\nMonitoring: ");
    let d = match daemon {
        Ok(d) => d,
        Err(NoDaemon::NotRunning) => {
            t.say("not running");
            return;
        }
        Err(NoDaemon::OtherVersion(n)) => {
            t.say("running, but from another version of NeroCore (protocol ")
                .number(*n)
                .say(")");
            return;
        }
        Err(NoDaemon::Failed) => {
            t.say("unknown, because the connection failed ('nerocore doctor' shows why)");
            return;
        }
    };
    t.say("running for ")
        .number(d.uptime.as_secs() / 60)
        .say(" minutes\nStarted as a service: ");
    match (local.service, &local.direct_reason) {
        (Some(true), _) => t.say("yes"),
        (Some(false), Some(why)) => t.say("no, because ").say(reason(why, DIRECT)),
        (Some(false), None) => t.say("no"),
        (None, _) => t.say("unknown"),
    };
    t.say("\nLast memory reading: ");
    age(t, d.sample_age)
        .say(", every ")
        .number(d.interval_ms)
        .say(" ms");
    if let Some(why) = d.collection_error {
        t.say(", failed: ").say(missing(why));
    }
    t.say("\nLast process scan: ");
    age(t, d.process_age)
        .say(", ")
        .number(d.processes as u64)
        .say(" processes");
    if d.truncated {
        t.say(", list too long");
    }
    if let Some(why) = d.scan_error {
        t.say(", failed: ").say(missing(why));
    }
    t.say("\nPressure events from the system: ")
        .say(if d.pressure_events { "yes" } else { "no" });
    t.say("\nMemory pressure: ");
    match d.pressure {
        Some(p) => t
            .say(match p.level {
                Level::Normal => "Normal",
                Level::Elevated => "Elevated",
                Level::High => "High",
                Level::Critical => "Critical",
                Level::Emergency => "Emergency",
            })
            .say(match p.confidence {
                Confidence::Low => ", low confidence",
                Confidence::Moderate => ", moderate confidence",
                Confidence::High => ", high confidence",
            }),
        None => t.say("unknown"),
    };
    let none = SystemMetrics::default();
    let m = d.metrics.unwrap_or(&none);
    t.say("\nRAM: ");
    size(t, m.physical_total_bytes).say(" total, ");
    size(t, m.used_bytes).say(" in use, ");
    size(t, m.available_bytes).say(" available\nSwap: ");
    size(t, m.swap_total_bytes).say(" total, ");
    size(t, m.swap_used_bytes).say(" in use");
    t.say("\nProcesses that Linux ended: ");
    match (m.oom_kills_total, d.kernel_kills) {
        (Metric::Value(all), Metric::Value(seen)) => t
            .number(all)
            .say(" since the computer started, ")
            .number(seen)
            .say(" of them while monitoring"),
        (Metric::Missing(why), _) | (_, Metric::Missing(why)) => {
            t.say("unknown (").say(missing(why)).say(")")
        }
    };
    t.say("\nOther tools that close apps: ");
    match d.killers {
        Metric::Value(tools) if tools.is_empty() => t.say("none found"),
        Metric::Value(tools) => t.list(tools.iter().map(|k| k.name())),
        Metric::Missing(why) => t.say("unknown (").say(missing(*why)).say(")"),
    };
    t.say("\nFreeze guard can work here: ");
    match d.guard_unavailable {
        Some(why) => t.say("no, because ").say(reason(why, GUARD)),
        None => t.say("yes"),
    };
    if let Some(why) = d.guard_stopped {
        t.say("\nFreeze guard waits, because ")
            .say(reason(why, STOPPED));
    }
    if let Some(why) = d.guard_lock_warning {
        t.say("\nFreeze guard is not kept in RAM, because ")
            .say(reason(why, LOCK));
    }
    if d.safe_defaults {
        t.say("\nMonitoring uses safe defaults, because it could not use the settings file.");
    }
}

/// Rules, protected apps and the hotkey are only counted or named as set.
fn settings(t: &mut Text, local: &Local) {
    t.say("\n\nSettings file: ");
    let c = match &local.settings {
        Ok(c) => c,
        Err(e) => {
            t.say("cannot be used, because ").say(reason(e, SETTINGS));
            // `TOML parse error at line 3, column 1`
            if let Some((_, line)) = e.split_once("TOML parse error at line ") {
                t.say(" (line ").version(line).say(")");
            }
            return;
        }
    };
    let state = |enabled, dry_run, paused| match (enabled, dry_run, paused) {
        (false, ..) => "off",
        (_, _, true) => "paused",
        (_, true, _) => "dry run",
        _ => "on",
    };
    let (a, g) = (&c.automation, &c.guard);
    t.say(if local.settings_file {
        "in use"
    } else {
        "none, defaults apply"
    })
    .say("\nAutomatic recovery: ")
    .say(state(a.enabled, a.dry_run, a.paused))
    .say("\nFreeze guard: ")
    .say(state(g.enabled, g.dry_run, a.paused))
    .say(", asks at ")
    .number(g.term_percent)
    .say("%, ends at ")
    .number(g.kill_percent)
    .say("%, free swap at most ")
    .number(g.swap_percent)
    .say("%\nRules: ")
    .number(c.policy.rules.len() as u64)
    .say(", protected apps: ")
    .number(c.policy.protected.len() as u64)
    .say("\nDesktop warnings: ")
    .say(on(c.notifications.enabled))
    .say("\nHistory: ")
    .say(on(c.history.enabled))
    .say(", ")
    .number(c.history.retention_days)
    .say(" days, ")
    .number(c.history.max_storage_mb)
    .say(" MB\nIncident recording: ")
    .say(on(c.incidents.enabled))
    .say(", ");
    match local.records {
        Some(n) => t.number(n as u64).say(" records"),
        None => t.say("records cannot be read"),
    };
    let (m, p) = (&c.monitor, &c.pressure);
    t.say("\nPressure levels:");
    for n in [
        p.elevated_percent,
        p.high_percent,
        p.critical_percent,
        p.emergency_percent,
    ] {
        t.say(" ").number(n).say("%");
    }
    t.say("\nReading intervals:");
    for n in [
        m.normal_interval_ms,
        m.elevated_interval_ms,
        m.high_interval_ms,
        m.critical_interval_ms,
        m.emergency_interval_ms,
    ] {
        t.say(" ").number(n);
    }
    t.say(" ms, process scan ")
        .number(m.process_interval_ms)
        .say(" ms\nTray icon: ")
        .say(on(c.ui.tray))
        .say(", start at login: ")
        .say(on(c.ui.launch_at_login))
        .say(", hotkey: ")
        .say(if c.ui.hotkey.is_empty() {
            "not set"
        } else {
            "set"
        })
        .say(", low-resource mode: ")
        .say(on(c.ui.low_resource))
        .say("\nGraphics drivers: ")
        .say(match c.ui.gpu_drivers {
            GpuDrivers::Display => "only for the display",
            GpuDrivers::All => "all",
        });
}

/// The whole report.
pub fn report(local: &Local, daemon: &Result<Daemon, NoDaemon>) -> String {
    let mut t = Text::default();
    system(&mut t, local);
    monitoring(&mut t, local, daemon);
    settings(&mut t, local);
    t.say("\n\nThis text leaves out names of people, computers, apps, files and folders.\n");
    t.finish()
}

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod tests;
