//! Simulation mode runs only in this test binary. The production analyzer and
//! planner see mock readings. The sole sink for allowed actions is a recorder.
use super::*;
use nerocore_engine::{
    config::Config,
    growth::GrowthTracker,
    prediction::{Forecast, Predictor, critical_reserve},
    pressure::{Assessment, Classifier, Confidence, Level},
    recovery::{Candidate, Evidence, Intent, Planner},
    rules::{Action as Step, Target},
    snapshot::Protection,
};

const MIB: u64 = 1 << 20;
const PERIOD: Duration = Duration::from_secs(2);
fn ram(total: u64, available: u64) -> SystemMetrics {
    SystemMetrics {
        physical_total_bytes: Metric::Value(total * MIB),
        available_bytes: Metric::Value(available * MIB),
        used_bytes: Metric::Value((total - available) * MIB),
        ..Default::default()
    }
}

struct Trace {
    observations: Vec<(Assessment, Forecast)>,
    attempts: ActionRecorder<4>,
}
impl Trace {
    fn last(&self) -> &Assessment {
        &self.observations.last().unwrap().0
    }
    fn count(&self) -> usize {
        self.attempts.entries.iter().flatten().count()
    }
}

fn simulate(samples: impl IntoIterator<Item = SystemMetrics>) -> Trace {
    let path = if cfg!(windows) {
        "C:/sim/worker.exe"
    } else {
        "/sim/worker"
    };
    let config = Config::parse(&format!(
        r#"version=1
[automation]
enabled=true
dry_run=false
grace_seconds=2
[[policy.rules]]
name='worker'
executables=['{path}']
actions=['close','terminate']
disposable=true
"#
    ))
    .unwrap();
    let mut row = worker();
    row.executable = Metric::Value(path.into());
    row.owner_id = Metric::Value("test".into());
    row.protection = Metric::Value(Protection::Unprotected);
    let rows = [row];
    let script: Vec<_> = samples
        .into_iter()
        .map(|mut m| {
            let event = match std::mem::take(&mut m.pressure) {
                Metric::Value(signal) => Ok(Some(signal)),
                Metric::Missing(reason) => Err(reason),
            };
            Frame {
                system: Ok(m),
                event,
                eligible: &[(WORKER, Capability::GracefulClose)],
                ..normal(&rows)
            }
        })
        .collect();
    let mut classifier = Classifier::default();
    let mut predictor = Predictor::default();
    let mut planner = Planner::default();
    let mut trace = Trace {
        observations: vec![],
        attempts: ActionRecorder::new(),
    };
    let mut warning = None;
    for mut host in replay(&script) {
        let mut s = host.sample_system().unwrap();
        if let Ok(Some(signal)) = host.poll_pressure() {
            s.data.pressure = Metric::Value(signal.data);
        }
        let t = s.collected_at;
        let forecast = predictor.observe(&mut s, config.pressure.critical_percent);
        let assessment = classifier.observe(&s, t, PERIOD * 2, &config.pressure, forecast);
        if assessment.warrants_warning() {
            warning.get_or_insert(t);
        } else {
            warning = None;
        }
        let evidence = Evidence {
            now: t,
            sampled: t,
            level: assessment.level,
            confidence: assessment.confidence,
            available: match s.data.available_bytes {
                Metric::Value(n) => Some(n),
                _ => None,
            },
            reserve: match s.data.physical_total_bytes {
                Metric::Value(n) => critical_reserve(n, config.pressure.critical_percent),
                _ => 0,
            },
            fresh: true,
            warned: warning
                .is_some_and(|at| t - at >= Duration::from_secs(config.automation.grace_seconds)),
        };
        planner.observe(evidence);
        let mut scan = None;
        host.scan_processes(&mut |p| scan = Some(p.data)).unwrap();
        let process = scan.unwrap();
        let target = Target {
            identity: process.identity().unwrap(),
            row: &process,
            parents: &[],
            complete: true,
        };
        let matched = config.policy.resolve(&target, "test", 0);
        let supported = if host.eligible(target.identity, Capability::GracefulClose) == Ok(true) {
            &[Step::Close][..]
        } else {
            &[]
        };
        let decision = planner.plan(
            &config.automation,
            evidence,
            Candidate {
                id: target.identity,
                matched,
                rss: match process.resident_bytes {
                    Metric::Value(n) => Some(n),
                    _ => None,
                },
                supported,
            },
            Intent {
                preview: false,
                paused: false,
                requested: None,
            },
        );
        if decision.eligible && !decision.dry_run {
            assert_eq!(decision.action, Some(Step::Close));
            trace
                .attempts
                .record(Sample {
                    collected_at: t,
                    data: (decision.target, Action::RequestClose),
                })
                .unwrap();
            // A mock close request gets no acknowledgement. Advance the same
            // simulated timeline to its deadline, then await a new sample.
            planner.attempted(
                &config.automation,
                &decision,
                t + Duration::from_millis(300),
                false,
            );
            assert!(!planner.rechecked(t));
        }
        trace.observations.push((assessment, forecast));
    }
    trace
}

#[test]
fn normal_usage() {
    let t = simulate([ram(8192, 5120); 60]);
    assert!(
        t.observations
            .iter()
            .all(|(a, f)| a.level == Level::Normal && f.ram.is_none())
    );
    assert_eq!(t.count(), 0);
}
#[test]
fn gradual_exhaustion() {
    let t = simulate((0..=90).map(|i| ram(8192, 4200 - 40 * i)));
    let predicted = t
        .observations
        .iter()
        .position(|(_, f)| {
            f.ram.is_some_and(|v| {
                v.confidence_percent >= 95 && v.growth_bytes_per_second == 20 * MIB
            })
        })
        .unwrap();
    let warning = t
        .observations
        .iter()
        .position(|(a, _)| a.warrants_warning())
        .unwrap();
    assert!(predicted < warning);
    assert_eq!(t.observations[warning].0.level, Level::High);
}
fn spike() -> SystemMetrics {
    SystemMetrics {
        pressure: Metric::Value(PressureSignal::Critical),
        ..ram(8192, 64)
    }
}
#[test]
fn sudden_spike() {
    let t = simulate([ram(8192, 5120), spike()]);
    assert_eq!(t.last().level, Level::Emergency);
    assert!(t.last().warrants_warning());
    assert_eq!(t.count(), 0, "warning grace still applies");
}
#[test]
fn potential_leak() {
    let rows = [100, 125, 150, 175, 200].map(|n| {
        let mut row = worker();
        row.resident_bytes = Metric::Value(n * MIB);
        [row]
    });
    let script = rows.each_ref().map(|r| Frame {
        delay: Duration::from_secs(15),
        ..normal(r)
    });
    let mut growth = GrowthTracker::default();
    let mut findings = vec![];
    for mut host in replay(&script) {
        let mut scan = vec![];
        host.scan_processes(&mut |p| scan.push(p)).unwrap();
        findings = growth.scan(&mut scan, true, &Default::default());
    }
    let f = &findings[0];
    assert_eq!(
        (f.identity, f.elapsed_ms, f.to_bytes - f.from_bytes),
        (WORKER, 60_000, 100 * MIB)
    );
    assert!(f.score >= 30 && f.explanation.contains("without a plateau"));
}
#[test]
fn swap_thrashing() {
    let run = |available| {
        simulate((0..5).map(|i| SystemMetrics {
            swap_in_bytes_total: Metric::Value(i * 8 * MIB),
            swap_out_bytes_total: Metric::Value(i * 8 * MIB),
            major_faults_total: Metric::Value(i * 300),
            ..ram(8192, available)
        }))
    };
    let t = run(1900);
    assert_eq!(t.last().level, Level::High);
    assert!(t.last().reason.contains("thrashing"));
    assert_eq!(t.count(), 0);
    // The same traffic with half of RAM free is not a shortage.
    let t = run(4096);
    assert_eq!(t.last().level, Level::Elevated);
    assert!(!t.last().warrants_warning());
}
#[test]
fn healthy_high_utilization() {
    let t = simulate([ram(131072, 6144); 10]);
    assert_eq!(t.last().level, Level::Elevated);
    assert_eq!(t.count(), 0);
}
#[test]
fn recovery() {
    let t = simulate([spike(), spike()].into_iter().chain([ram(8192, 5000); 40]));
    assert_eq!(t.last().level, Level::Normal);
    assert_eq!(t.count(), 1);
    assert_eq!(t.attempts.entries[0].unwrap().collected_at, PERIOD * 2);
}
#[test]
fn fluctuating_pressure() {
    let t = simulate(
        [ram(8192, 1900); 3]
            .into_iter()
            .chain((0..40).map(|i| ram(8192, 2000 + 100 * (i % 2)))),
    );
    assert_eq!(t.last().level, Level::Elevated);
    assert_eq!(t.observations.iter().filter(|(a, _)| a.changed).count(), 1);
}
#[test]
fn low_memory() {
    assert_eq!(simulate([ram(1024, 240); 4]).last().level, Level::Critical);
    assert_eq!(simulate([ram(1024, 400); 4]).last().level, Level::Normal);
}
#[test]
fn high_memory() {
    assert_eq!(simulate([ram(8192, 640); 4]).last().level, Level::Critical);
    assert_eq!(
        simulate([ram(131072, 10240); 4]).last().level,
        Level::Elevated
    );
}
#[test]
fn missing_metrics() {
    let missing = SystemMetrics {
        available_bytes: Metric::Missing(Unavailable::PermissionDenied),
        ..Default::default()
    };
    let t = simulate([spike(), missing, missing]);
    assert_eq!(t.last().confidence, Confidence::Low);
    assert!(!t.last().warrants_warning());
    assert!(t.observations.last().unwrap().1.ram.is_none());
    assert_eq!(t.count(), 0);
}
#[test]
fn unresponsive_target() {
    let t = simulate([spike(); 70]);
    let attempts = t.attempts.entries.iter().flatten().collect::<Vec<_>>();
    assert_eq!(attempts.len(), 3);
    assert!(
        attempts
            .iter()
            .all(|a| a.data == (WORKER, Action::RequestClose))
    );
    assert!(
        attempts
            .windows(2)
            .all(|a| a[1].collected_at - a[0].collected_at >= Duration::from_millis(60_300))
    );
}
