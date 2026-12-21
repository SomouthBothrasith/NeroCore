//! The desktop agent: a separate, windowless process for the tray icon and the
//! emergency hotkey. It never creates a GPU context, so closing the dashboard
//! releases all rendering resources while the tray stays available.
//!
//! Every control here is an ordinary daemon request. Recovery from the tray or
//! hotkey uses `Operation::Run`, which applies the same checks as automatic
//! recovery, including pause, global disable and dry run.
use super::*;
use nerocore_engine::config::Automation;
use nerocore_ipc::{Request, local::query};
/// One reader per agent. Only the newest sample survives until the display
/// timer fires. Neither a slow host nor low-resource mode builds up a queue.
struct Feed(Arc<std::sync::Mutex<Option<Arc<Status>>>>);

impl Feed {
    fn start(dir: &Path) -> Self {
        let feed = Self(Arc::default());
        let slot = Arc::downgrade(&feed.0);
        let dir = dir.to_owned();
        std::thread::spawn(move || {
            while slot.strong_count() > 0 {
                if let Ok(mut stream) = nerocore_ipc::local::connect(&dir, Request::Subscribe) {
                    while let Ok(Response::Status(status)) =
                        nerocore_ipc::read_response(&mut stream)
                    {
                        let Some(shared) = slot.upgrade() else {
                            return;
                        };
                        *shared.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::from(status));
                    }
                }
                let Some(shared) = slot.upgrade() else {
                    return;
                };
                *shared.lock().unwrap_or_else(|e| e.into_inner()) = None;
                drop(shared);
                std::thread::sleep(Duration::from_secs(1));
            }
        });
        feed
    }

    fn latest(&self) -> Option<Arc<Status>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Round once, so a change invisible in the tooltip cannot move the gauge.
fn utilization(s: Option<&Status>) -> Option<f32> {
    let bps = val(s?.latest?.data.utilization_bps)?;
    Some((bps as f32 / 10.).round() / 10.)
}

/// A pressure gauge: the seal's ring filled to the RAM utilization in the
/// level colour, around the seal's star. The star grows at Critical and above.
pub fn icon(level: Option<Level>, utilization: Option<f32>, size: i32) -> Vec<u8> {
    use super::seal::{hex, in_star, raster};
    let color = match level {
        None => 0x8a909a,
        Some(Level::Normal) => 0x42d392,
        Some(Level::Elevated | Level::High) => 0xf5b942,
        Some(_) => 0xff626c,
    };
    let fill = utilization.unwrap_or(0.).clamp(0., 100.) / 100.;
    // Leave half a pixel at the edge so the ring is not clipped.
    let outer = 1. - 1. / size as f32;
    let inner = outer * 0.7;
    let star = if level >= Some(Level::Critical) {
        (0.56, 0.2)
    } else {
        (0.48, 0.17)
    };
    raster(size, |(x, y)| {
        if in_star((x, y), star.0, star.1) {
            return hex(color, 1.);
        }
        let d = x.hypot(y);
        if !(inner..=outer).contains(&d) {
            return [0.; 4];
        }
        // Clockwise from 12 o'clock, 0..1.
        let angle = (x.atan2(-y) / std::f32::consts::TAU).rem_euclid(1.);
        if level.is_some() && angle <= fill {
            hex(color, 1.)
        } else {
            hex(0x9aa0aa, 0.43)
        }
    })
}

/// Tooltip lines from the latest status.
pub fn summary(status: Option<&Status>, a: &Automation) -> Vec<String> {
    let Some(s) = status else {
        return vec!["Monitoring daemon not running".into()];
    };
    let m = s.latest.map(|x| x.data).unwrap_or_default();
    let mut out = vec![
        format!(
            "RAM {} used of {} ({})",
            size(val(m.used_bytes)),
            size(val(m.physical_total_bytes)),
            utilization(status).map_or("—".into(), |n| format!("{n:.1}%"))
        ),
        format!("Available {}", size(val(m.available_bytes))),
        format!(
            "{} {} of {}",
            if cfg!(windows) { "Pagefile" } else { "Swap" },
            size(val(m.swap_used_bytes)),
            size(val(m.swap_total_bytes))
        ),
        match &s.pressure {
            Some(p) => format!("Pressure {:?} ({:?} confidence)", p.level, p.confidence),
            None => "Pressure unknown (stale sample)".into(),
        },
    ];
    if let Some(e) = s.forecast.ram {
        out.push(format!(
            "Reserve reached in ~{} min at current growth",
            e.seconds / 60
        ));
    }
    out.push(
        if a.paused {
            "Automation paused"
        } else if !a.enabled {
            "Monitor only"
        } else if a.dry_run {
            "Automation in dry run"
        } else {
            "Automation active"
        }
        .into(),
    );
    let g = &s.guard;
    if g.enabled {
        out.push(
            if g.paused {
                "Freeze guard paused"
            } else if g.unavailable.is_some() {
                "Freeze guard unavailable"
            } else if g.dry_run {
                "Freeze guard in dry run"
            } else {
                "Freeze guard on"
            }
            .into(),
        );
    }
    out
}

fn reply(r: std::io::Result<Response>) -> String {
    match r {
        Ok(Response::Decisions(d)) => d.first().map_or("Nothing to do".into(), |d| {
            format!(
                "PID {}: {}{}",
                d.target.pid,
                d.reason,
                if d.dry_run { " (dry run)" } else { "" }
            )
        }),
        Ok(Response::Error(e)) => e,
        Ok(Response::Stopping) => "Monitoring stopped".into(),
        Ok(Response::Rules { automation, .. }) => if automation.paused {
            "Automation paused. Monitoring and warnings continue"
        } else {
            "Automation resumed"
        }
        .into(),
        Ok(_) => "Done".into(),
        Err(e) => refusal(&e),
    }
}

/// Bring the dashboard forward, or start it as its own process.
fn open(runtime: &Path) {
    show_window(runtime, "focus", None);
}

fn open_history(runtime: &Path) {
    show_window(runtime, "page:3", Some("--history"));
}

fn show_window(runtime: &Path, cmd: &str, arg: Option<&str>) {
    if instance::send(runtime, instance::DASHBOARD, cmd).is_ok() {
        return;
    }
    if let Ok(mut cmd) = nerocore_platform::background("nerocore-gui")
        && let Ok(mut child) = cmd.args(arg).stdin(std::process::Stdio::null()).spawn()
    {
        std::thread::spawn(move || child.wait());
    }
}

fn settings(dir: &Path) -> Option<Config> {
    match query(dir, Request::Control(Box::new(Operation::Settings))) {
        Ok(Response::Settings(c)) => Some(*c),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
#[path = "tray_linux.rs"]
mod platform;
#[cfg(not(target_os = "linux"))]
#[path = "tray_native.rs"]
mod platform;
pub use platform::run;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gauge_and_tooltip_use_the_same_precision() {
        let mut s = super::super::tests::status(1, 1);
        let initial = summary(Some(&s), &Automation::default());
        s.latest.as_mut().unwrap().data.utilization_bps =
            nerocore_engine::metrics::Metric::Value(5004);
        assert_eq!(utilization(Some(&s)), Some(50.0));
        assert_eq!(summary(Some(&s), &Automation::default()), initial);
        s.latest.as_mut().unwrap().data.utilization_bps =
            nerocore_engine::metrics::Metric::Value(5005);
        assert_eq!(utilization(Some(&s)), Some(50.1));
        assert!(summary(Some(&s), &Automation::default())[0].contains("50.1%"));
    }

    #[cfg(unix)]
    #[test]
    fn feed_coalesces_samples_and_reconnects_after_daemon_exit() {
        use nerocore_ipc::{local::Endpoint, read_request, send_response};
        fn wait<T>(mut get: impl FnMut() -> Option<T>) -> T {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(value) = get() {
                    return value;
                }
                assert!(Instant::now() < deadline, "subscription timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("runtime");
        let endpoint = Endpoint::bind(&dir).unwrap();
        let feed = Feed::start(&dir);
        for pid in [10, 11] {
            let mut stream = wait(|| endpoint.accept().ok());
            assert_eq!(read_request(&mut stream).unwrap(), Request::Subscribe);
            for seq in 1..=8 {
                let status = super::super::tests::status(pid, seq);
                send_response(&mut stream, &Response::Status(Box::new(status))).unwrap();
            }
            let latest = wait(|| feed.latest().filter(|s| s.sequence == 8));
            assert_eq!(latest.pid, pid);
            drop(stream);
            wait(|| feed.latest().is_none().then_some(()));
        }
    }

    #[test]
    fn icon_shows_level_and_fill() {
        let px = |d: &[u8], n: i32, x: i32, y: i32| {
            let i = ((y * n + x) * 4) as usize;
            [d[i], d[i + 1], d[i + 2], d[i + 3]]
        };
        let n = 32;
        let half = icon(Some(Level::Normal), Some(50.), n);
        assert_eq!(half.len(), (n * n * 4) as usize);
        // Right side of the ring (25%) is filled green, left side (75%) is not.
        assert_eq!(px(&half, n, 28, 16)[1..], [0x42, 0xd3, 0x92]);
        assert_ne!(px(&half, n, 3, 16)[1..], [0x42, 0xd3, 0x92]);
        assert_eq!(px(&half, n, 0, 0)[0], 0, "corners are transparent");
        let critical = icon(Some(Level::Critical), Some(10.), n);
        assert_eq!(px(&critical, n, 16, 16), [255, 0xff, 0x62, 0x6c]);
        let offline = icon(None, None, n);
        assert_ne!(px(&offline, n, 28, 16)[1..], [0x42, 0xd3, 0x92]);
    }

    #[test]
    fn summary_reports_offline_and_automation() {
        assert_eq!(
            summary(None, &Automation::default()),
            ["Monitoring daemon not running"]
        );
        let s = super::super::tests::status(1, 1);
        let lines = summary(Some(&s), &Automation::default());
        assert!(lines[0].starts_with("RAM 8.00 GiB used of 16.00 GiB (50.0%)"));
        assert_eq!(lines.last().unwrap(), "Monitor only");
        let mut guarded = super::super::tests::status(1, 1);
        guarded.guard.enabled = true;
        let lines = summary(Some(&guarded), &Automation::default());
        assert_eq!(
            lines[lines.len() - 2..],
            ["Monitor only", "Freeze guard on"]
        );
        guarded.guard.paused = true;
        let lines = summary(Some(&guarded), &Automation::default());
        assert_eq!(lines.last().unwrap(), "Freeze guard paused");
    }
}
