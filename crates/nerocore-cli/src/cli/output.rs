use nerocore_engine::{
    apps::App,
    breakdown::{Kind, Report},
    config::Config,
    killers,
    metrics::{Metric, Unavailable},
};
use nerocore_ipc::{Event, GuardStatus, ProcessList, Status};
use nerocore_platform::reach::{How, Reach};
use std::{
    cmp::Reverse,
    io::{self, Write},
    time::Duration,
};

pub fn json(data: &impl serde::Serialize) -> io::Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, data)
        .map_err(|e| io::Error::new(e.io_error_kind().unwrap_or(io::ErrorKind::InvalidData), e))?;
    writeln!(out)
}

fn bytes(value: Metric<u64>) -> String {
    match value {
        Metric::Value(n) => format!("{:.1} MiB", n as f64 / 1048576.0),
        Metric::Missing(reason) => format!("— ({reason:?})"),
    }
}

fn estimate(value: Option<nerocore_engine::prediction::Estimate>) -> String {
    match value {
        Some(e) => format!(
            "~{}s ({:.1} MiB/s, {}% fit)",
            e.seconds,
            e.growth_bytes_per_second as f64 / 1048576.0,
            e.confidence_percent
        ),
        None => "unavailable".into(),
    }
}

/// One word for the status line.
fn guard_state(g: &GuardStatus) -> &'static str {
    match g {
        GuardStatus { enabled: false, .. } => "off",
        GuardStatus { paused: true, .. } => "paused",
        GuardStatus {
            unavailable: Some(_),
            ..
        } => "unavailable",
        GuardStatus { dry_run: true, .. } => "dry run",
        _ => "on",
    }
}

fn mib(n: u64) -> String {
    format!("{} MiB", n >> 20)
}

/// What a freeze guard record did, naming the whole application when it
/// ended more than one process.
fn guard_step(kill: bool, processes: u32) -> String {
    match (kill, processes) {
        (true, 0 | 1) => "kill".into(),
        (false, 0 | 1) => "close request".into(),
        (true, n) => format!("kill of its application, {n} processes"),
        (false, n) => format!("close request to its application, {n} processes"),
    }
}

/// Whether systemd looks after the daemon. `direct_reason` says why a new
/// start would not use the service.
pub fn service(service: Option<bool>, direct_reason: Option<&str>) -> Option<String> {
    Some(match (service?, direct_reason) {
        (true, _) => "Service  yes. systemd restarts the daemon after a crash.".into(),
        (false, Some(reason)) => {
            format!("Service  no. Nothing restarts the daemon after a crash ({reason}).")
        }
        (false, None) => {
            "Service  no. Run 'nerocore daemon restart' to run the daemon as a service.".into()
        }
    })
}

/// Which open apps the freeze guard could end, as this program sees them now.
/// `None` where there is no guard, or without its settings.
pub fn reach(config: Option<&Config>) -> Option<Reach> {
    #[cfg(target_os = "linux")]
    return nerocore_platform::linux::reach::reach(&config?.policy).ok();
    #[cfg(not(target_os = "linux"))]
    {
        let _ = config;
        None
    }
}

/// Counts for programs. The names are only in the text.
pub fn reach_json(reach: Option<&Reach>) -> serde_json::Value {
    let Some(reach) = reach else {
        return serde_json::Value::Null;
    };
    let count = |how| reach.names(how).len();
    serde_json::json!({
        "open_apps": reach.apps.len(),
        "can_end": count(How::CanEnd),
        "protected": count(How::Protected),
        "out_of_reach": count(How::OutOfReach),
    })
}

/// The freeze guard's state, thresholds, support, reach and last action.
pub fn guard(g: &GuardStatus, reach: Option<&Reach>, out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "Freeze guard  {}", guard_state(g))?;
    let swap = if g.swap_percent >= 100 {
        "regardless of swap".to_string()
    } else {
        format!("when free swap is at or below {}%", g.swap_percent)
    };
    match (g.term_bytes, g.kill_bytes) {
        (Some(term), Some(kill)) => {
            let (close, kill_verb) = if guard_state(g) == "on" {
                ("Closes", "kills")
            } else {
                ("Would close", "kill")
            };
            writeln!(
                out,
                "  {close} the largest eligible application below {} available, and {kill_verb} it below {}, {swap}",
                mib(term),
                mib(kill)
            )?
        }
        _ => writeln!(out, "  Thresholds unknown until total memory is read")?,
    }
    if g.enabled && g.dry_run {
        writeln!(out, "  Dry run: records what it would do and ends nothing")?;
    }
    if g.enabled && g.paused {
        writeln!(
            out,
            "  Paused with automation. Resume with 'nerocore automation resume'"
        )?;
    }
    if let Some(why) = &g.unavailable {
        writeln!(out, "  Unavailable: {why}")?;
    }
    for line in reach.into_iter().flat_map(Reach::lines) {
        writeln!(out, "  {line}")?;
    }
    if let Some(why) = &g.stopped {
        writeln!(out, "  Holding back: {why}")?;
    }
    if let Some(bytes) = g.locked_bytes {
        writeln!(
            out,
            "  Kept in memory: {:.1} MiB of its code and buffers",
            bytes as f64 / (1 << 20) as f64
        )?;
    }
    if let Some(why) = &g.lock_warning {
        writeln!(out, "  Warning: {why}")?;
    }
    match g.last {
        Some(r) => {
            let (pid, step, outcome) = match r.event {
                Event::Guard {
                    target,
                    kill,
                    outcome,
                    processes,
                } => (target.pid, guard_step(kill, processes), outcome),
                _ => return Ok(()),
            };
            write!(
                out,
                "  Last action  {}s ago · PID {pid} · {step} · {outcome:?}",
                seconds_since(r.unix_seconds)
            )?;
            if let (Some(before), Some(after)) = (r.before_bytes, r.available_bytes) {
                write!(out, " · available {} to {}", mib(before), mib(after))?;
            }
            writeln!(out)
        }
        None => writeln!(out, "  Last action  none"),
    }
}

/// Other tools and the kernel, which can end programs without NeroCore. This
/// is information, never a fault.
pub fn killers(s: &Status, out: &mut impl Write) -> io::Result<()> {
    let k = &s.killers;
    let total = s
        .latest
        .map_or(Metric::default(), |m| m.data.oom_kills_total);
    let kernel = killers::kernel_text(total, k.kernel_kills);
    if k.tools == Metric::Missing(Unavailable::Unsupported) && kernel.is_none() {
        return Ok(());
    }
    writeln!(out, "Other out-of-memory killers")?;
    writeln!(out, "  {}", killers::tools_text(&k.tools))?;
    match kernel {
        Some(text) => writeln!(out, "  {text}")?,
        None => writeln!(out, "  It is not known whether Linux ended any process.")?,
    }
    if let Some(at) = k.last_kernel_kill {
        writeln!(out, "  Last seen  {}s ago", seconds_since(at))?;
    }
    Ok(())
}

fn seconds_since(unix_seconds: u64) -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        .saturating_sub(unix_seconds)
}

pub fn stale(s: &Status) -> bool {
    s.sample_age
        .is_none_or(|age| age > Duration::from_millis(s.interval_ms.saturating_mul(2)))
        || s.process_age
            .is_none_or(|age| age > Duration::from_millis(s.scan_interval_ms.saturating_mul(2)))
}

pub fn status(s: &Status, as_json: bool) -> io::Result<()> {
    if as_json {
        return json(s);
    }
    let mut out = io::stdout().lock();
    write!(out, "Daemon {}  #{}  ", s.pid, s.sequence)?;
    if let Some(p) = &s.pressure {
        write!(out, "{:?}  ", p.level)?;
    }
    if let Some(sample) = s.latest {
        let m = sample.data;
        write!(
            out,
            "RAM {} / {}  available {}  {} {} / {}  processes {}",
            bytes(m.used_bytes),
            bytes(m.physical_total_bytes),
            bytes(m.available_bytes),
            if cfg!(windows) { "pagefile" } else { "swap" },
            bytes(m.swap_used_bytes),
            bytes(m.swap_total_bytes),
            s.process_age
                .map_or_else(|| "pending".into(), |_| s.process_count.to_string())
        )?;
    } else {
        write!(out, "waiting for memory sample")?;
    }
    write!(
        out,
        "  critical RAM {}  commit exhaustion {}",
        estimate(s.forecast.ram),
        estimate(s.forecast.commit)
    )?;
    if stale(s) {
        write!(out, "  [missing or stale data]")?;
    }
    if s.config_fallback {
        write!(out, "  [using safe defaults]")?;
    }
    if let Some(e) = s.collection_error {
        write!(out, "  [sampler: {e:?}]")?;
    }
    if let Some(e) = s.scan_error {
        write!(out, "  [scan: {e:?}]")?;
    }
    if s.truncated {
        write!(out, "  [process list truncated]")?;
    }
    writeln!(out, "  guard {}", guard_state(&s.guard))
}

pub fn processes(mut list: ProcessList, limit: Option<usize>, as_json: bool) -> io::Result<()> {
    if let Some(limit) = limit {
        list.rows.sort_by_key(|s| {
            Reverse(match s.data.resident_bytes {
                Metric::Value(n) => Some(n),
                Metric::Missing(_) => None,
            })
        });
        list.rows.truncate(limit);
        list.findings.retain(|f| {
            list.rows
                .iter()
                .any(|s| s.data.identity() == Ok(f.identity))
        });
    }
    if as_json {
        return json(&list);
    }
    let mut out = io::stdout().lock();
    if let Some(age) = list.age {
        writeln!(out, "Scan age {:.1}s", age.as_secs_f64())?;
    } else {
        writeln!(out, "Waiting for the first process scan")?;
    }
    if let Some(e) = list.error {
        writeln!(out, "Scan incomplete: {e:?}")?;
    }
    if list.truncated {
        writeln!(out, "Scan truncated at the daemon limit")?;
    }
    writeln!(
        out,
        "{:>8}  {:>14}  {:>8}  APPLICATION",
        "PID", "RSS", "CPU"
    )?;
    for b in list.budgets {
        writeln!(
            out,
            "Budget {} · {} members · {} MiB RSS · {}",
            b.rule,
            b.members,
            b.rss_bytes >> 20,
            if b.exceeded {
                "reached"
            } else {
                "below threshold"
            }
        )?;
    }
    for f in list.findings {
        writeln!(
            out,
            "PID {}  growth score {}/100  {}",
            f.identity.pid, f.score, f.explanation
        )?;
    }
    for s in list.rows {
        let p = s.data;
        let name = match p.name {
            Metric::Value(n) => n.chars().flat_map(char::escape_debug).collect(),
            Metric::Missing(e) => format!("— ({e:?})"),
        };
        let cpu = match p.cpu_bps {
            Metric::Value(n) => format!("{:.1}%", n as f64 / 100.0),
            _ => "—".into(),
        };
        writeln!(
            out,
            "{:>8}  {:>14}  {:>8}  {}",
            p.pid,
            bytes(p.resident_bytes),
            cpu,
            name
        )?;
    }
    Ok(())
}

/// The largest applications of one scan, without its process rows.
#[derive(serde::Serialize)]
pub struct Apps {
    apps: Vec<App>,
    /// Applications in the scan, before the limit.
    found: usize,
    /// The daemon's own limit was reached, so `found` is too low.
    truncated: bool,
    /// Why every total is an estimate, if this system reports no units.
    units_unavailable: Option<Unavailable>,
    age: Option<Duration>,
    scan_truncated: bool,
    scan_error: Option<Unavailable>,
}

impl Apps {
    pub fn new(list: ProcessList, limit: usize) -> Self {
        let mut apps = list.apps.apps;
        let found = apps.len();
        apps.sort_by_key(|a| {
            Reverse(match a.app_bytes {
                Metric::Value(n) => Some(n),
                Metric::Missing(_) => None,
            })
        });
        apps.truncate(limit);
        Self {
            apps,
            found,
            truncated: list.apps.truncated,
            units_unavailable: list.apps.unavailable,
            age: list.age,
            scan_truncated: list.truncated,
            scan_error: list.error,
        }
    }
}

pub fn apps(list: &Apps, out: &mut impl Write) -> io::Result<()> {
    let Some(age) = list.age else {
        return writeln!(out, "Waiting for the first process scan");
    };
    writeln!(
        out,
        "Scan age {:.1}s · {} of {} apps",
        age.as_secs_f64(),
        list.apps.len(),
        list.found
    )?;
    if let Some(e) = list.scan_error {
        writeln!(out, "Scan incomplete: {e:?}")?;
    }
    if list.scan_truncated || list.truncated {
        writeln!(
            out,
            "Too many processes or apps. Some are missing, and process counts can be too low."
        )?;
    }
    writeln!(
        out,
        "{:>14}  {:>14}  {:>14}  {:>9}  APP",
        "APP MEMORY", "FILE CACHE", "SWAP", "PROCESSES"
    )?;
    // A dash keeps the columns readable. JSON has the reason.
    let size = |value: Metric<u64>, estimate: bool| match value {
        Metric::Value(_) if estimate => format!("~{}", bytes(value)),
        Metric::Value(_) => bytes(value),
        Metric::Missing(_) => "—".into(),
    };
    for a in &list.apps {
        write!(
            out,
            "{:>14}  {:>14}  {:>14}  {:>9}  ",
            size(a.app_bytes, a.estimate),
            size(a.cache_bytes, false),
            size(a.swap_bytes, a.estimate),
            a.processes
        )?;
        match &a.name {
            Metric::Value(n) => write!(out, "{}", printable(n))?,
            Metric::Missing(_) => write!(out, "—")?,
        }
        match &a.unit {
            Some(unit) => writeln!(out, "  ({})", printable(unit))?,
            None => writeln!(out)?,
        }
    }
    if list.apps.iter().any(|a| !a.estimate) {
        writeln!(
            out,
            "\nApp memory is what the programs need, with shared memory counted once. Linux can free file cache.\nAn app is named after its largest program. A terminal also contains everything started in it."
        )?;
    }
    if list.apps.iter().any(|a| a.estimate) {
        writeln!(
            out,
            "\n~ Estimate: the memory of all processes added up. Memory they share counts more than once."
        )?;
    }
    if list.units_unavailable.is_some() {
        writeln!(
            out,
            "This system does not measure memory for each app, so all totals are estimates."
        )?;
    }
    Ok(())
}

/// Names come from other programs. Control characters could change the
/// terminal. A backslash stays, because systemd uses it in unit names.
fn printable(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        // Quotes and backslashes escape to two characters, unprintable ones to more.
        if c.is_control() || c.escape_debug().len() > 2 {
            out.extend(c.escape_debug());
        } else {
            out.push(c);
        }
    }
    out
}

pub fn pressure(s: &Status, as_json: bool) -> io::Result<()> {
    if as_json {
        return json(&serde_json::json!({
            "pressure":s.pressure,"forecast":s.forecast,"contributors":s.contributors,"largest":s.largest,
            "sample_age":s.sample_age,"collection_error":s.collection_error,
            "growth_bytes_per_second":s.latest.map(|m|m.data.growth_bytes_per_second)
        }));
    }
    let mut out = io::stdout().lock();
    if let Some(p) = &s.pressure {
        writeln!(
            out,
            "{:?} pressure ({:?} confidence)\n{}\n{}",
            p.level, p.confidence, p.reason, p.suggestion
        )?;
    } else {
        writeln!(
            out,
            "Pressure unavailable. Check sampler health with nerocore doctor."
        )?;
    }
    writeln!(
        out,
        "Critical RAM {} · Commit exhaustion {}",
        estimate(s.forecast.ram),
        estimate(s.forecast.commit)
    )?;
    for (label, rows) in [
        ("Fastest RSS growth", &s.contributors),
        ("Largest residents", &s.largest),
    ] {
        writeln!(out, "{label}")?;
        if rows.is_empty() {
            writeln!(out, "  No current data")?;
        }
        for row in rows {
            let rate = row
                .growth_bytes_per_second
                .map(|v| format!("{:+.2} MiB/s", v as f64 / 1048576.0))
                .unwrap_or_default();
            writeln!(
                out,
                "  {}  {}  {}  {}",
                row.identity.pid,
                row.name.as_deref().unwrap_or("unknown").escape_debug(),
                bytes(Metric::Value(row.resident_bytes)),
                rate
            )?;
        }
    }
    Ok(())
}

/// What a history or audit record says, without its measurements.
fn event_text(event: Event) -> String {
    match event {
        Event::Recovery {
            target,
            action,
            outcome,
        } => format!("PID {} · {action:?} · {outcome:?}", target.pid),
        Event::BudgetWarning { target } => format!("Budget reached by PID {}", target.pid),
        Event::Observation => "Observation".into(),
        Event::Transition { from } => format!("Transition from {from:?}"),
        Event::Growth {
            identity,
            score,
            from_bytes,
            to_bytes,
            elapsed_ms,
        } => format!(
            "PID {} · growth score {score}/100 · {} to {} MiB over {:.1}s · leak unconfirmed",
            identity.pid,
            from_bytes >> 20,
            to_bytes >> 20,
            elapsed_ms as f64 / 1000.0
        ),
        Event::Guard {
            target,
            kill,
            outcome,
            processes,
        } => format!(
            "Freeze guard · PID {} · {} · {outcome:?}",
            target.pid,
            guard_step(kill, processes)
        ),
        Event::KernelKills { count } => format!(
            "Linux ended {count} process{} because memory ran out, not NeroCore",
            if count == 1 { "" } else { "es" }
        ),
        Event::WarningQueued => "Warning queued".into(),
        Event::WarningDelivered => "Warning accepted by desktop service".into(),
        Event::WarningFailed => "Warning delivery failed".into(),
        Event::FollowUp => "Follow-up observation".into(),
    }
}

pub fn history(page: nerocore_ipc::HistoryPage, as_json: bool) -> io::Result<()> {
    if as_json {
        return json(&page);
    }
    let mut out = io::stdout().lock();
    if page.persistence_error {
        writeln!(out, "Local storage error. Some records may be unavailable.")?;
    }
    if page.dropped > 0 {
        writeln!(
            out,
            "Dropped {} records while the history queue was full.",
            page.dropped
        )?;
    }
    if !page.enabled {
        return writeln!(out, "Optional history is disabled.");
    }
    if page.events.is_empty() {
        return writeln!(out, "No observations yet.");
    }
    writeln!(out, "UNIX TIME    PRESSURE    EVENT / OBSERVED MEMORY")?;
    for r in page.events {
        let description = event_text(r.event);
        write!(out, "{}   {:?}   {description}", r.unix_seconds, r.level)?;
        if let Some(n) = r.available_bytes {
            if let Some(before) = r.before_bytes {
                write!(out, " · previously {} MiB", before >> 20)?;
            }
            write!(out, " · {} MiB available", n >> 20)?;
        }
        writeln!(out)?;
    }
    Ok(())
}

/// Every group with its size, share and explanation.
pub fn memory(r: &Report, out: &mut impl Write) -> io::Result<()> {
    let b = &r.memory;
    writeln!(out, "Total RAM  {}", bytes(Metric::Value(b.total_bytes)))?;
    let mut side = None;
    for g in &b.groups {
        if side.replace(g.kind.available()) != Some(g.kind.available()) {
            let (title, n) = if g.kind.available() {
                ("AVAILABLE", b.available_bytes)
            } else {
                ("IN USE", b.in_use_bytes)
            };
            let share = format!("{:.1}%", b.percent(n));
            let n = bytes(Metric::Value(n));
            writeln!(out, "\n{title:<32}{n:>14}{share:>8}")?;
        }
        let share = match g.bytes {
            Metric::Value(n) => format!("{:.1}%", b.percent(n)),
            Metric::Missing(_) => "—".into(),
        };
        writeln!(
            out,
            "\n{:<32}{:>14}{:>8}\n  {}",
            g.kind.label(),
            bytes(g.bytes),
            share,
            g.kind.explanation()
        )?;
        match g.kind {
            Kind::SharedMemory => ram_folders(r, out)?,
            Kind::Other => {
                for (n, what) in [
                    (b.graphics_bytes, "is reported by graphics drivers"),
                    (b.huge_pages_bytes, "is set aside as huge pages"),
                ] {
                    if matches!(n, Metric::Value(1..)) {
                        writeln!(out, "  {} of it {what}.", bytes(n))?;
                    }
                }
            }
            _ => {}
        }
    }
    if !b.missing.is_empty() {
        let names: Vec<_> = b.missing.iter().map(|m| m.name.as_str()).collect();
        writeln!(
            out,
            "\nThis system does not report {}. That memory is counted as Other.",
            names.join(", ")
        )?;
    }
    if b.excess_bytes > 0 {
        writeln!(
            out,
            "\nMemory moved while it was being measured. {} counted twice was taken off again.",
            bytes(Metric::Value(b.excess_bytes))
        )?;
    }
    Ok(())
}

/// Name the largest folder when files in RAM use more than 10% of it.
fn ram_folders(r: &Report, out: &mut impl Write) -> io::Result<()> {
    let Metric::Value(shared) = r.memory.get(Kind::SharedMemory) else {
        return Ok(());
    };
    if r.memory.percent(shared) <= 10.0 {
        return Ok(());
    }
    match &r.folders {
        Metric::Value(f) => {
            match f.largest.first() {
                Some(top) => writeln!(
                    out,
                    "  The largest folder in RAM is {} with {} of files. Some may be in swap.",
                    top.path.escape_debug(),
                    bytes(Metric::Value(top.bytes))
                )?,
                None => writeln!(out, "  No folder in RAM with files was found.")?,
            }
            if f.unchecked > 0 {
                writeln!(out, "  Folders that could not be checked: {}.", f.unchecked)?;
            }
            Ok(())
        }
        Metric::Missing(reason) => {
            writeln!(out, "  The folders in RAM could not be read ({reason:?}).")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nerocore_engine::breakdown::{Figures, RamFolder, RamFolders, breakdown};

    fn shown(shmem_mib: u64, folders: Metric<RamFolders>) -> String {
        let v = |mib: u64| Metric::Value(mib << 20);
        let memory = breakdown(&Figures {
            mem_total: 1000 << 20,
            anon_pages: v(250),
            cached: v(shmem_mib + 100),
            buffers: v(0),
            shmem: v(shmem_mib),
            hugetlb: v(64),
            graphics: Metric::Missing(Unavailable::Unsupported),
            ..Default::default()
        });
        let mut out = Vec::new();
        super::memory(&Report { memory, folders }, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_guard_says_which_open_apps_it_could_end() {
        use nerocore_platform::reach::{App, How, Reach};
        let app = |name: &str, how| App {
            name: name.into(),
            how,
        };
        let reach = Reach {
            apps: vec![app("Files", How::OutOfReach), app("Maps", How::CanEnd)],
        };
        let mut out = Vec::new();
        super::guard(&Default::default(), Some(&reach), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\n  It could end 1 of your 2 open apps now.\n"));
        assert!(text.contains("\n  Out of its reach, with everything that runs in them: Files."));
        // Programs get counts, because people paste this text.
        let json = super::reach_json(Some(&reach));
        assert_eq!(json["out_of_reach"], 1);
        assert!(!json.to_string().contains("Files"));
    }

    #[test]
    fn other_killers_are_shown_with_reasons_for_gaps() {
        use nerocore_engine::killers::Killer;
        use nerocore_ipc::KillerStatus;
        let shown = |total, killers| {
            let data = nerocore_engine::snapshot::SystemMetrics {
                oom_kills_total: total,
                ..Default::default()
            };
            let status = Status {
                pressure: None,
                forecast: Default::default(),
                contributors: vec![],
                largest: vec![],
                pid: 1,
                sequence: 1,
                uptime: Duration::ZERO,
                latest: Some(nerocore_engine::metrics::Sample {
                    collected_at: Duration::ZERO,
                    data,
                }),
                sample_age: None,
                collection_error: None,
                config_fallback: false,
                native_pressure_events: false,
                process_count: 0,
                process_age: None,
                scan_error: None,
                truncated: false,
                interval_ms: 1,
                scan_interval_ms: 1,
                guard: Default::default(),
                killers,
            };
            let mut out = Vec::new();
            super::killers(&status, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        let text = shown(
            Metric::Value(3),
            KillerStatus {
                tools: Metric::Value(vec![Killer::SystemdOomd]),
                kernel_kills: Metric::Value(1),
                last_kernel_kill: Some(seconds_since(0) - 60),
            },
        );
        for want in [
            "systemd-oomd is also running",
            "ended 3 processes",
            "1 of them",
            "Last seen  6",
        ] {
            assert!(text.contains(want), "{want}: {text}");
        }
        let text = shown(Metric::default(), KillerStatus::default());
        assert!(text.contains("not been looked for yet"), "{text}");
        assert!(text.contains("not known whether Linux"), "{text}");
        let unsupported = Metric::Missing(Unavailable::Unsupported);
        let elsewhere = KillerStatus {
            tools: Metric::Missing(Unavailable::Unsupported),
            kernel_kills: unsupported,
            last_kernel_kill: None,
        };
        assert_eq!(shown(unsupported, elsewhere), "");
        assert_eq!(
            event_text(Event::KernelKills { count: 2 }),
            "Linux ended 2 processes because memory ran out, not NeroCore"
        );
    }

    #[test]
    fn apps_are_sorted_limited_and_estimates_are_marked() {
        let app = |name: &str, unit: Option<&str>, mib: Metric<u64>, estimate| App {
            name: Metric::Value(name.into()),
            unit: unit.map(Into::into),
            processes: 3,
            app_bytes: mib.map(|n| n << 20),
            cache_bytes: Metric::Missing(Unavailable::Unsupported),
            swap_bytes: Metric::Value(1 << 20),
            estimate,
            ..Default::default()
        };
        let unknown = Metric::Missing(Unavailable::Io);
        let list = |unavailable| ProcessList {
            budgets: vec![],
            findings: vec![],
            rows: vec![],
            apps: nerocore_engine::apps::AppList {
                apps: vec![
                    app("lost", Some("lost.scope"), unknown, false),
                    app("small", None, Metric::Value(5), true),
                    app(
                        "bad\u{1b}[2J",
                        Some(r"app-x\x2dy-1.scope"),
                        Metric::Value(900),
                        false,
                    ),
                ],
                truncated: false,
                unavailable,
            },
            age: Some(Duration::ZERO),
            truncated: false,
            error: None,
        };
        let shown = |limit, unavailable| {
            let mut out = Vec::new();
            super::apps(&Apps::new(list(unavailable), limit), &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        let text = shown(10, None);
        let order = [
            "bad\\u{1b}[2J  (app-x\\x2dy-1.scope)",
            "small\n",
            "lost  (lost.scope)",
        ]
        .map(|s| text.find(s).unwrap_or_else(|| panic!("{s}: {text}")));
        assert!(order.is_sorted(), "{text}");
        assert!(text.contains("     900.0 MiB               —         1.0 MiB          3  bad"));
        assert!(text.contains("~5.0 MiB"), "{text}");
        assert!(text.contains("counts more than once"), "{text}");
        let text = shown(1, None);
        assert!(
            text.contains("1 of 3 apps") && !text.contains("small"),
            "{text}"
        );
        assert!(!text.contains("Estimate"), "{text}");
        let text = shown(10, Some(Unavailable::Unsupported));
        assert!(text.contains("all totals are estimates"), "{text}");
    }

    #[test]
    fn memory_names_the_largest_folder_only_above_ten_percent() {
        let folders = Metric::Value(RamFolders {
            largest: vec![RamFolder {
                path: "/tmp\u{1b}".into(),
                bytes: 90 << 20,
            }],
            omitted: 0,
            unchecked: 2,
        });
        let text = shown(100, folders.clone());
        assert!(!text.contains("/tmp"), "{text}");
        let text = shown(101, folders);
        assert!(
            text.contains("/tmp\\u{1b} with 90.0 MiB of files"),
            "{text}"
        );
        assert!(text.contains("could not be checked: 2."), "{text}");
        assert!(text.contains("250.0 MiB   25.0%"), "{text}");
        // The titles have the totals of the groups below them.
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s}: {text}"));
        assert!(at("IN USE") < at("Apps") && at("Kept by Linux") < at("AVAILABLE"));
        assert!(at("AVAILABLE") < at("File cache, can be freed"));
        assert!(text.contains("900.0 MiB   90.0%"), "{text}");
        assert!(text.contains("100.0 MiB   10.0%"), "{text}");
        assert!(text.contains("64.0 MiB of it is set aside as huge pages."));
        assert!(!text.contains("graphics drivers."), "{text}");
        // A group without figures shows the reason, not zero.
        assert!(text.contains("— (NotCollected)"), "{text}");
        assert!(text.contains("does not report SReclaimable"), "{text}");
        let text = shown(500, Metric::Missing(Unavailable::PermissionDenied));
        assert!(
            text.contains("could not be read (PermissionDenied)"),
            "{text}"
        );
    }
}
