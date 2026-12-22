use nerocore_engine::metrics::Metric;
use nerocore_ipc::{Event, GuardStatus, ProcessList, Status};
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

/// The freeze guard's state, thresholds, support and last action.
pub fn guard(g: &GuardStatus, out: &mut impl Write) -> io::Result<()> {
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
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            write!(
                out,
                "  Last action  {}s ago · PID {pid} · {step} · {outcome:?}",
                now.saturating_sub(r.unix_seconds)
            )?;
            if let (Some(before), Some(after)) = (r.before_bytes, r.available_bytes) {
                write!(out, " · available {} to {}", mib(before), mib(after))?;
            }
            writeln!(out)
        }
        None => writeln!(out, "  Last action  none"),
    }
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

pub fn history(page: nerocore_ipc::HistoryPage, as_json: bool) -> io::Result<()> {
    use nerocore_ipc::Event;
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
        let description = match r.event {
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
            Event::WarningQueued => "Warning queued".into(),
            Event::WarningDelivered => "Warning accepted by desktop service".into(),
            Event::WarningFailed => "Warning delivery failed".into(),
            Event::FollowUp => "Follow-up observation".into(),
        };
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
