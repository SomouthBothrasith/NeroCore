use nerocore_engine::metrics::{Metric, Sample, Unavailable};
use nerocore_engine::snapshot::{ProcessMetrics, ProcessSnapshot};
use nerocore_platform::ProcessScanner;
use std::time::Duration;

struct RestrictedScan(u64);

impl ProcessScanner for RestrictedScan {
    fn scan_processes(
        &mut self,
        visit: &mut dyn FnMut(ProcessSnapshot),
    ) -> Result<(), Unavailable> {
        let mut row = ProcessMetrics::new(42);
        row.start_ticks = Metric::Value(self.0);
        row.resident_bytes = Metric::Value(4096);
        row.executable = Metric::Missing(Unavailable::PermissionDenied);
        visit(Sample {
            collected_at: Duration::from_secs(1),
            data: row,
        });
        Ok(())
    }
}

#[test]
fn restricted_field_preserves_memory_and_pid_reuse_starts_a_new_series() {
    let mut rows = Vec::new();
    for start in [100, 101] {
        RestrictedScan(start)
            .scan_processes(&mut |row| rows.push(row.data))
            .unwrap();
    }
    assert_eq!(
        rows[0].executable,
        Metric::Missing(Unavailable::PermissionDenied)
    );
    assert_eq!(rows[0].resident_bytes, Metric::Value(4096));
    assert_eq!(rows[0].pid, rows[1].pid);
    let first = rows[0].identity().unwrap();
    let second = rows[1].identity().unwrap();
    assert_ne!(first, second);
}

#[test]
fn inaccessible_start_time_cannot_fall_back_to_pid_only() {
    let mut row = ProcessMetrics::new(42);
    row.start_ticks = Metric::Missing(Unavailable::PermissionDenied);
    assert_eq!(row.identity(), Err(Unavailable::PermissionDenied));
}
