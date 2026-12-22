//! Read-only contracts exercised on the OS running the test binary.
use nerocore_engine::{metrics::Metric, snapshot::Protection};
use nerocore_platform::{
    PressureEvents, ProcessScanner, SystemSampler,
    control::Backend,
    native::{Control, Processes, System, Trigger, now},
};

#[test]
fn physical_memory_is_consistent_and_optional_counters_stay_distinct() {
    let at = now();
    let sample = System::new().sample_system().unwrap();
    assert!(at <= sample.collected_at && sample.collected_at <= now());
    let m = sample.data;
    let (Metric::Value(total), Metric::Value(available), Metric::Value(used)) =
        (m.physical_total_bytes, m.available_bytes, m.used_bytes)
    else {
        panic!("missing RAM counters")
    };
    assert!(total > 0);
    assert_eq!(used.checked_add(available), Some(total));
    assert!(matches!(m.utilization_bps, Metric::Value(0..=10000)));
    if let (Metric::Value(total), Metric::Value(used)) = (m.swap_total_bytes, m.swap_used_bytes) {
        assert!(used <= total);
    }
    #[cfg(windows)]
    {
        assert!(matches!(m.commit_limit_bytes, Metric::Value(1..)));
        assert!(matches!(m.committed_bytes, Metric::Value(_)));
        assert_eq!(m.commit_limit_enforced, Metric::Value(true));
        assert!(matches!(m.compressed_bytes, Metric::Missing(_)));
    }
    #[cfg(target_os = "macos")]
    {
        assert!(matches!(m.compressed_bytes, Metric::Value(_)));
        assert!(matches!(m.commit_limit_bytes, Metric::Missing(_)));
        assert!(matches!(m.committed_bytes, Metric::Missing(_)));
    }
    if let Ok(mut trigger) = Trigger::open() {
        trigger.poll_pressure().unwrap();
    }
}

#[test]
fn scanner_and_control_agree_on_own_identity_and_reject_reuse() {
    let tmp = tempfile::tempdir().unwrap();
    let mut control = Control {
        runtime: tmp.path().to_owned(),
    };
    let mut current = None;
    Processes::default()
        .scan_processes(&mut |row| {
            if row.data.pid == std::process::id() {
                current = Some(row.data);
            }
        })
        .unwrap();
    let row = current.unwrap();
    let mut id = row.identity().unwrap();
    assert!(matches!(row.resident_bytes, Metric::Value(1..)));
    assert!(matches!(row.executable,Metric::Value(ref path) if path.is_absolute()));
    assert_eq!(row.owner_id, Metric::Value(control.owner()));
    assert_eq!(row.protection, Metric::Value(Protection::NeroCore));
    let check = control.inspect(id).unwrap();
    assert_eq!(check.row.identity(), Ok(id));
    assert!(check.supported.is_empty());
    #[cfg(not(target_os = "linux"))]
    {
        let report = control.budget(id, None);
        assert_eq!(report.mode, nerocore_engine::budget::Mode::Advisory);
        assert!(!report.reason.is_empty());
    }
    id.start_ticks ^= 1;
    assert!(control.inspect(id).is_err());
}

#[test]
fn inspection_rejects_a_process_after_it_exits() {
    use std::{
        io::Read,
        process::{Command, Stdio},
    };
    // Run only this test in a child. Closing its stdin lets it finish normally.
    const CHILD: &str = "NEROCORE_NATIVE_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let _ = std::io::stdin().read(&mut [0]);
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "inspection_rejects_a_process_after_it_exits"])
        .env(CHILD, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut identity = None;
    let scan = Processes::default().scan_processes(&mut |row| {
        if row.data.pid == child.id() {
            identity = row.data.identity().ok();
        }
    });
    // wait closes the child's input handle before waiting.
    assert!(child.wait().unwrap().success());
    scan.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut control = Control {
        runtime: tmp.path().to_owned(),
    };
    assert!(control.inspect(identity.unwrap()).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn memory_groups_add_up_to_all_ram() {
    use nerocore_engine::breakdown::{Kind, MAX_FOLDERS};
    let report = nerocore_platform::native::memory_report().unwrap();
    let m = &report.memory;
    let text = std::fs::read_to_string("/proc/meminfo").unwrap();
    let total = text.split_ascii_whitespace().nth(1).unwrap();
    assert_eq!(m.total_bytes, total.parse::<u64>().unwrap() * 1024);
    let sizes = m.groups.map(|g| match g.bytes {
        Metric::Value(n) => n,
        Metric::Missing(reason) => panic!("{:?} is missing: {reason:?}", g.kind),
    });
    assert_eq!(sizes.iter().sum::<u64>(), m.total_bytes);
    assert!(matches!(m.get(Kind::Apps), Metric::Value(1..)));
    // Read moments apart, so other programs can change it a little.
    let available = text.lines().find_map(|l| l.strip_prefix("MemAvailable:"));
    let available = available.unwrap().trim().trim_end_matches(" kB");
    let available = available.parse::<u64>().unwrap() * 1024;
    assert!(m.available_bytes.abs_diff(available) < m.total_bytes / 20);
    let Metric::Value(folders) = report.folders else {
        panic!("mounts unreadable")
    };
    assert!(folders.largest.len() <= MAX_FOLDERS);
    assert!(folders.largest.is_sorted_by(|a, b| a.bytes >= b.bytes));
}

#[cfg(not(target_os = "linux"))]
#[test]
fn memory_groups_are_not_available_here() {
    use nerocore_engine::metrics::Unavailable;
    assert_eq!(
        nerocore_platform::native::memory_report(),
        Err(Unavailable::Unsupported)
    );
}
