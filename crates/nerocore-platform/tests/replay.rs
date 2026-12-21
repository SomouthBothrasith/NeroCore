#![forbid(unsafe_code)]
mod support;

use nerocore_engine::metrics::{Metric, Sample, Unavailable};
use nerocore_engine::snapshot::{PressureSignal, ProcessIdentity, ProcessMetrics, SystemMetrics};
use nerocore_platform::{Capabilities, Capability, PressureEvents, ProcessScanner, SystemSampler};
use std::time::Duration;
use support::{Action, ActionRecorder, Frame, ManualClock, replay};

const WORKER: ProcessIdentity = ProcessIdentity {
    pid: 42,
    start_ticks: 123,
};

fn normal(rows: &[ProcessMetrics]) -> Frame<'_> {
    Frame {
        delay: Duration::from_secs(2),
        system: Ok(SystemMetrics {
            physical_total_bytes: Metric::Value(8 << 30),
            available_bytes: Metric::Value(5 << 30),
            pressure: Metric::Value(PressureSignal::Normal),
            ..SystemMetrics::default()
        }),
        processes: Ok(rows),
        event: Ok(None),
        supported: &[Capability::Pause, Capability::GracefulClose],
        eligible: &[(WORKER, Capability::Pause)],
    }
}

fn worker() -> ProcessMetrics {
    let mut row = ProcessMetrics::new(WORKER.pid);
    row.start_ticks = Metric::Value(WORKER.start_ticks);
    row.resident_bytes = Metric::Value(1024);
    row
}

#[test]
fn normal_trace_repeats_with_identical_samples_and_identities() {
    let rows = [worker()];
    let script = [normal(&rows); 3];
    let run = || {
        replay(&script)
            .map(|mut platform| {
                let system = platform.sample_system().unwrap();
                let mut processes = Vec::new();
                platform
                    .scan_processes(&mut |row| processes.push(row))
                    .unwrap();
                assert_eq!(platform.poll_pressure(), Ok(None));
                (system, processes)
            })
            .collect::<Vec<_>>()
    };

    let results = run();
    assert_eq!(results, run());
    assert_eq!(results.len(), 3);
    for (i, (system, rows)) in results.iter().enumerate() {
        assert_eq!(system.collected_at, Duration::from_secs(2 * (i as u64 + 1)));
        assert_eq!(system.data.available_bytes, Metric::Value(5 << 30));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].collected_at, system.collected_at);
        assert_eq!(rows[0].data.identity(), Ok(WORKER));
    }
}

#[test]
fn clock_advances_by_exact_scripted_durations() {
    let mut clock = ManualClock::default();
    assert_eq!(clock.now(), Duration::ZERO);
    clock.advance(Duration::from_secs(86_400));
    clock.advance(Duration::from_millis(250));
    assert_eq!(clock.now(), Duration::from_millis(86_400_250));
}

#[test]
fn scan_failures_timeouts_and_exits_have_distinct_outcomes() {
    let rows = [worker()];
    let script = [
        normal(&rows),
        Frame {
            system: Err(Unavailable::Io),
            processes: Err(Unavailable::TimedOut),
            event: Ok(Some(PressureSignal::Critical)),
            ..normal(&rows)
        },
        normal(&[]),
    ];
    let mut frames = replay(&script);
    let live = frames.next().unwrap();
    assert!(live.supports(Capability::GracefulClose));
    assert_eq!(live.eligible(WORKER, Capability::GracefulClose), Ok(false));
    assert_eq!(live.eligible(WORKER, Capability::Pause), Ok(true));

    let mut failed = frames.next().unwrap();
    assert_eq!(failed.sample_system(), Err(Unavailable::Io));
    assert_eq!(
        failed.scan_processes(&mut |_| panic!("unexpected row")),
        Err(Unavailable::TimedOut)
    );
    assert_eq!(
        failed.eligible(WORKER, Capability::Pause),
        Err(Unavailable::TimedOut)
    );
    assert_eq!(
        failed.poll_pressure(),
        Ok(Some(Sample {
            collected_at: Duration::from_secs(4),
            data: PressureSignal::Critical
        }))
    );
    assert_eq!(failed.poll_pressure(), Ok(None));

    let mut exited = frames.next().unwrap();
    assert_eq!(
        exited.scan_processes(&mut |_| panic!("unexpected row")),
        Ok(())
    );
    assert_eq!(
        exited.eligible(WORKER, Capability::Pause),
        Err(Unavailable::ProcessExited)
    );
    assert!(frames.next().is_none());
}

#[test]
fn simulated_bytes_are_scalars_and_actions_only_fill_fixed_slots() {
    // Model an impossible physical size using the same storage as a normal sample.
    let script = [Frame {
        system: Ok(SystemMetrics {
            physical_total_bytes: Metric::Value(u64::MAX),
            used_bytes: Metric::Value(u64::MAX),
            available_bytes: Metric::Value(0),
            ..SystemMetrics::default()
        }),
        ..normal(&[])
    }];
    let mut platform = replay(&script).next().unwrap();
    let before = platform.sample_system().unwrap();
    assert_eq!(before.data.used_bytes, Metric::Value(u64::MAX));
    assert!(!std::mem::needs_drop::<SystemMetrics>());

    let mut recorder = ActionRecorder::<3>::new();
    let attempts = [Action::Pause, Action::RequestClose, Action::Terminate].map(|action| Sample {
        collected_at: before.collected_at,
        data: (WORKER, action),
    });
    for attempt in attempts {
        recorder.record(attempt).unwrap();
    }
    assert_eq!(recorder.record(attempts[0]), Err(attempts[0]));
    assert_eq!(recorder.entries, attempts.map(Some));
    assert_eq!(platform.sample_system(), Ok(before));
}

#[path = "support/scenarios.rs"]
mod simulation;
