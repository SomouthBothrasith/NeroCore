//! Identity-scoped RSS trends. A high score is evidence for investigation only.
use crate::{
    config::Growth,
    metrics::Metric,
    snapshot::{ProcessIdentity, ProcessSnapshot},
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

const MIB: u64 = 1 << 20;
const MAX_IDENTITIES: usize = 4096;
const MAX_POINTS: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrowthFinding {
    pub identity: ProcessIdentity,
    pub score: u8,
    pub from_bytes: u64,
    pub to_bytes: u64,
    pub elapsed_ms: u64,
    pub explanation: String,
}

#[derive(Clone, Copy)]
struct Point {
    ms: u64,
    rss: u64,
}

#[derive(Default)]
struct Series {
    points: VecDeque<Point>,
    seen: bool,
}

impl Series {
    fn push(&mut self, p: Point) {
        if self.points.back().is_some_and(|last| last.ms >= p.ms) {
            self.points.clear();
        }
        while self
            .points
            .front()
            .is_some_and(|first| p.ms - first.ms > 3_600_000)
        {
            self.points.pop_front();
        }
        // Retain one older observation per minute, and one per five seconds
        // for the most recent minute. The newest reading is always retained.
        let mut last_bucket = None;
        self.points.retain(|x| {
            let bucket = if p.ms - x.ms > 60_000 {
                (0, x.ms / 60000)
            } else {
                (1, x.ms / 5000)
            };
            if Some(bucket) == last_bucket {
                return false;
            }
            last_bucket = Some(bucket);
            true
        });
        if self.points.len() == MAX_POINTS {
            self.points.pop_front();
        }
        self.points.push_back(p);
    }

    fn evaluate(&self, id: ProcessIdentity, cfg: &Growth) -> Option<GrowthFinding> {
        let last = *self.points.back()?;
        let min = cfg.minimum_growth_mib * MIB;
        let mut best = None;
        let mut best_score = 0;
        for minutes in &cfg.windows_minutes {
            let mut it = self
                .points
                .iter()
                .skip_while(|x| last.ms - x.ms > minutes * 60_000);
            let Some(&first) = it.next() else { continue };
            let elapsed = last.ms - first.ms;
            let delta = last.rss.saturating_sub(first.rss);
            if elapsed == 0 || delta < min {
                continue;
            }
            let mut prev = first;
            let (mut rises, mut steps, mut largest, mut final_step) = (0, 0, 0, 0);
            let mut baseline = 0u128;
            for &point in it {
                baseline += u128::from(prev.rss);
                steps += 1;
                final_step = point.rss.saturating_sub(prev.rss);
                largest = largest.max(final_step);
                rises += u32::from(final_step > 0);
                prev = point;
            }
            let spike = final_step >= min && final_step > delta / 2;
            let sustained =
                steps >= 3 && elapsed >= 30_000 && rises * 4 >= steps * 3 && largest <= delta / 2;
            let rapid = delta as f64 * 1000.0 / elapsed as f64 >= 8.0 * MIB as f64;
            let deviation = u128::from(last.rss) * u128::from(steps) * 2 >= baseline * 3;
            let growing = final_step > 0;
            let score = if !growing {
                0
            } else {
                45 * u8::from(sustained)
                    + 30 * u8::from(spike)
                    + 15 * u8::from(rapid)
                    + 15 * u8::from(deviation)
                    + 20 * u8::from(sustained && rises == steps)
            };
            if score <= best_score {
                continue;
            }
            best_score = score;
            best = Some((
                first,
                elapsed,
                sustained,
                spike,
                rapid,
                deviation,
                rises == steps,
            ));
        }
        let (first, elapsed, sustained, spike, rapid, deviation, continuous) = best?;
        let mut reasons = Vec::new();
        if sustained {
            reasons.push(if continuous {
                "continuous growth without a plateau"
            } else {
                "sustained growth"
            });
        }
        if spike {
            reasons.push("sudden spike");
        }
        if rapid {
            reasons.push("rapid allocation");
        }
        if deviation {
            reasons.push("at least 50% above the prior mean");
        }
        Some(GrowthFinding {
            identity: id,
            score: best_score,
            from_bytes: first.rss,
            to_bytes: last.rss,
            elapsed_ms: elapsed,
            explanation: format!(
                "RSS rose from {:.1} to {:.1} MiB in {:.1} s. {}. A leak is unconfirmed.",
                first.rss as f64 / MIB as f64,
                last.rss as f64 / MIB as f64,
                elapsed as f64 / 1000.0,
                reasons.join(", ")
            ),
        })
    }
}

#[derive(Default)]
pub struct GrowthTracker {
    series: HashMap<ProcessIdentity, Series>,
}

impl GrowthTracker {
    /// Partial scans do not prove exit. Never merge rows without creation time.
    pub fn scan(
        &mut self,
        rows: &mut [ProcessSnapshot],
        complete: bool,
        cfg: &Growth,
    ) -> Vec<GrowthFinding> {
        for series in self.series.values_mut() {
            series.seen = false;
        }
        let mut findings = Vec::new();
        for row in rows {
            row.data.growth_bytes_per_second = Metric::default();
            let Ok(id) = row.data.identity() else {
                continue;
            };
            if self.series.len() >= MAX_IDENTITIES && !self.series.contains_key(&id) {
                continue;
            }
            let series = self.series.entry(id).or_default();
            series.seen = true;
            let Metric::Value(rss) = row.data.resident_bytes else {
                continue;
            };
            let ms = row.collected_at.as_millis() as u64;
            if let Some(prev) = series.points.back()
                && ms > prev.ms
                && ms - prev.ms <= 300_000
            {
                let rate =
                    (i128::from(rss) - i128::from(prev.rss)) * 1000 / i128::from(ms - prev.ms);
                if let Ok(value) = i64::try_from(rate) {
                    row.data.growth_bytes_per_second = Metric::Value(value);
                }
            }
            series.push(Point { ms, rss });
            if let Some(finding) = series.evaluate(id, cfg)
                && finding.score >= 30
            {
                findings.push(finding);
            }
        }
        if complete {
            self.series.retain(|_, s| s.seen);
        }
        findings.sort_unstable_by_key(|f| std::cmp::Reverse((f.score, f.to_bytes - f.from_bytes)));
        findings.truncate(10);
        findings
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{metrics::Sample, snapshot::ProcessMetrics};
    use std::time::Duration;
    fn row(t: u64, rss: u64, start: u64) -> ProcessSnapshot {
        let mut data = ProcessMetrics::new(7);
        data.start_ticks = Metric::Value(start);
        data.resident_bytes = Metric::Value(rss * MIB);
        Sample {
            collected_at: Duration::from_secs(t),
            data,
        }
    }
    fn replay(values: &[u64]) -> Vec<GrowthFinding> {
        let mut tracker = GrowthTracker::default();
        let mut findings = vec![];
        for (i, &n) in values.iter().enumerate() {
            findings = tracker.scan(&mut [row(i as u64 * 15, n, 1)], true, &Growth::default());
        }
        findings
    }
    #[test]
    fn distinguishes_steady_spike_plateau_and_fluctuations() {
        let steady = replay(&[100, 125, 150, 175, 200]);
        let spike = replay(&[100, 100, 100, 100, 200]);
        assert!(steady[0].score > spike[0].score);
        assert!(steady[0].explanation.contains("without a plateau"));
        assert!(steady[0].explanation.contains("60.0 s"));
        assert!(spike[0].explanation.contains("spike"));
        assert!(replay(&[100, 150, 200, 200, 200]).is_empty());
        assert!(replay(&[100, 180, 90, 175, 110]).is_empty());
    }
    #[test]
    fn exits_reuse_and_incomplete_scans() {
        let cfg = Growth::default();
        let mut g = GrowthTracker::default();
        g.scan(&mut [row(0, 10, 1)], true, &cfg);
        g.scan(&mut [], false, &cfg);
        assert_eq!(g.series.len(), 1);
        assert!(g.scan(&mut [row(15, 500, 2)], true, &cfg).is_empty());
        assert_eq!(g.series.len(), 1);
        g.scan(&mut [], true, &cfg);
        assert!(g.series.is_empty());
    }
    #[test]
    fn retains_an_hour_with_bounded_space() {
        let mut series = Series::default();
        for ms in (0..=7_200_000).step_by(1000) {
            series.push(Point { ms, rss: ms * 1024 });
        }
        assert!(series.points.len() <= MAX_POINTS);
        for minutes in [1, 5, 15, 30, 60] {
            let cfg = Growth {
                windows_minutes: vec![minutes],
                ..Default::default()
            };
            let f = series
                .evaluate(
                    ProcessIdentity {
                        pid: 1,
                        start_ticks: 2,
                    },
                    &cfg,
                )
                .unwrap();
            assert_eq!(f.elapsed_ms, minutes * 60_000);
        }
    }
}
