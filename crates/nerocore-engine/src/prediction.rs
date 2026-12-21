//! Least squares on elapsed time, using independent RAM and commit series.
use crate::{
    metrics::Metric,
    snapshot::{ProcessIdentity, ProcessSnapshot, SystemMetrics, SystemSnapshot},
};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, time::Duration};

const MIB: u64 = 1 << 20;

pub fn critical_reserve(total: u64, percent: u8) -> u64 {
    ((u128::from(total) * u128::from(100u8.saturating_sub(percent)) / 100) as u64)
        .clamp(256 * MIB, 2048 * MIB)
        .min(total / 2)
}

pub fn commit_remaining(m: &SystemMetrics) -> Option<u64> {
    match (
        m.commit_limit_enforced,
        m.commit_limit_bytes,
        m.committed_bytes,
    ) {
        (Metric::Value(true), Metric::Value(limit), Metric::Value(used)) if limit > 0 => {
            Some(limit.saturating_sub(used))
        }
        _ => None,
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Estimate {
    pub seconds: u64,
    pub growth_bytes_per_second: u64,
    pub confidence_percent: u8,
}

#[derive(Default, Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Forecast {
    pub ram: Option<Estimate>,
    pub commit: Option<Estimate>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Contributor {
    pub identity: ProcessIdentity,
    pub name: Option<String>,
    pub resident_bytes: u64,
    pub growth_bytes_per_second: Option<i64>,
}

/// Compute the short lists on the process worker, outside the sampler.
pub fn leaders(rows: &[ProcessSnapshot], by_growth: bool) -> Vec<Contributor> {
    let mut selected: Vec<_> = rows
        .iter()
        .filter_map(|s| {
            let row = &s.data;
            let Metric::Value(rss) = row.resident_bytes else {
                return None;
            };
            let rate = match row.growth_bytes_per_second {
                Metric::Value(n) => Some(n),
                _ => None,
            };
            let key = if by_growth {
                u64::try_from(rate.filter(|r| *r > 0)?).ok()?
            } else {
                rss
            };
            Some((key, row.identity().ok()?, row, rss, rate))
        })
        .collect();
    selected.sort_unstable_by_key(|(key, id, ..)| (std::cmp::Reverse(*key), id.pid));
    selected
        .into_iter()
        .take(3)
        .map(
            |(_, identity, row, resident_bytes, growth_bytes_per_second)| Contributor {
                identity,
                resident_bytes,
                growth_bytes_per_second,
                name: match &row.name {
                    Metric::Value(n) => Some(n.clone()),
                    _ => None,
                },
            },
        )
        .collect()
}

#[derive(Default)]
struct Trend {
    points: VecDeque<(Duration, u64)>,
    limit: Option<u64>,
}

impl Trend {
    fn update(
        &mut self,
        at: Duration,
        input: Option<(u64, u64)>,
        target: u64,
    ) -> (Option<i64>, Option<Estimate>) {
        let Some((value, limit)) = input else {
            self.points.clear();
            return (None, None);
        };
        if self.limit != Some(limit)
            || self
                .points
                .back()
                .is_some_and(|(t, _)| at <= *t || at - *t > Duration::from_secs(10))
        {
            self.points.clear();
        }
        self.limit = Some(limit);
        while self.points.len() >= 301
            || self
                .points
                .front()
                .is_some_and(|(t, _)| at - *t > Duration::from_secs(30))
        {
            self.points.pop_front();
        }
        self.points.push_back((at, value));
        let n = self.points.len();
        let (start, initial) = self.points[0];
        if n < 5 || at - start < Duration::from_secs(8) {
            return (None, None);
        }
        let (mut sx, mut sy, mut xx, mut yy, mut xy) = (0., 0., 0., 0., 0.);
        for &(t, bytes) in &self.points {
            let x = (t - start).as_secs_f64();
            let y = initial as f64 - bytes as f64;
            sx += x;
            sy += y;
            xx += x * x;
            yy += y * y;
            xy += x * y;
        }
        let count = n as f64;
        let variance = xx - sx * sx / count;
        let covariance = xy - sx * sy / count;
        let slope = covariance / variance;
        let rate = Some(slope.round() as i64);
        let fit = covariance.powi(2) / (variance * (yy - sy * sy / count));
        // Avoid extrapolating an old slope after a plateau or reversal.
        let recent = self.points[n - 3].1;
        if !fit.is_finite() || fit < 0.85 || slope < 262144.0 || recent <= value || value <= target
        {
            return (rate, None);
        }
        let seconds = ((value - target) as f64 / slope).ceil() as u64;
        if seconds > 3600 {
            return (rate, None);
        }
        (
            rate,
            Some(Estimate {
                seconds,
                growth_bytes_per_second: slope.round() as u64,
                confidence_percent: (fit * 100.).round().min(100.) as u8,
            }),
        )
    }
}

#[derive(Default)]
pub struct Predictor {
    ram: Trend,
    commit: Trend,
}

impl Predictor {
    pub fn observe(&mut self, s: &mut SystemSnapshot, critical_percent: u8) -> Forecast {
        let m = &mut s.data;
        let input = match (m.available_bytes, m.physical_total_bytes) {
            (Metric::Value(a), Metric::Value(t)) if a <= t && t > 0 => Some((a, t)),
            _ => None,
        };
        let (growth, ram) = self.ram.update(
            s.collected_at,
            input,
            input.map_or(0, |(_, t)| critical_reserve(t, critical_percent)),
        );
        m.growth_bytes_per_second = growth.map_or_else(Metric::default, Metric::Value);
        let headroom = match m.commit_limit_bytes {
            Metric::Value(limit) => commit_remaining(m).map(|n| (n, limit)),
            _ => None,
        };
        let (_, commit) = self.commit.update(s.collected_at, headroom, 0);
        Forecast { ram, commit }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{metrics::Sample, snapshot::ProcessMetrics};
    #[test]
    fn irregular_crossings_with_independent_commit() {
        let mut predictor = Predictor::default();
        let total = 8 * 1024 * MIB;
        let mut f = Forecast::default();
        for t in [0, 1, 3, 6, 10] {
            let mut s = Sample {
                collected_at: Duration::from_secs(t),
                data: SystemMetrics {
                    physical_total_bytes: Metric::Value(total),
                    available_bytes: Metric::Value(critical_reserve(total, 92) + (110 - t) * MIB),
                    committed_bytes: Metric::Value(t * 2 * MIB),
                    commit_limit_bytes: Metric::Value(120 * MIB),
                    commit_limit_enforced: Metric::Value(true),
                    ..Default::default()
                },
            };
            f = predictor.observe(&mut s, 92);
            if t < 10 {
                assert_eq!(f, Forecast::default());
            }
        }
        let ram = f.ram.unwrap();
        assert!(ram.seconds.abs_diff(100) <= 1);
        assert_eq!(ram.growth_bytes_per_second, MIB);
        assert_eq!(ram.confidence_percent, 100);
        assert!(f.commit.unwrap().seconds.abs_diff(50) <= 1);
    }
    #[test]
    fn suppresses_bad_fits_reversals_stale_data_and_unenforced_commit() {
        for values in [
            [50, 50, 50, 50, 50],
            [1, 2, 3, 4, 5],
            [90, 10, 80, 20, 55],
            [100, 80, 60, 60, 60],
        ] {
            let mut trend = Trend::default();
            for (i, value) in values.into_iter().enumerate() {
                assert!(
                    trend
                        .update(
                            Duration::from_secs(2 * i as u64),
                            Some((value * MIB, 100 * MIB)),
                            0
                        )
                        .1
                        .is_none()
                );
            }
        }
        let mut trend = Trend::default();
        for t in [0, 2, 4, 6, 30, 32] {
            assert!(
                trend
                    .update(
                        Duration::from_secs(t),
                        Some(((100 - t) * MIB, 100 * MIB)),
                        0
                    )
                    .1
                    .is_none()
            );
        }
        assert_eq!(commit_remaining(&SystemMetrics::default()), None);
        assert_eq!(
            commit_remaining(&SystemMetrics {
                committed_bytes: Metric::Value(120),
                commit_limit_bytes: Metric::Value(100),
                commit_limit_enforced: Metric::Value(false),
                ..Default::default()
            }),
            None
        );
    }
    #[test]
    fn fastest_contributors_exclude_shrinking_rows() {
        let rows = [-1, 0, 10, 50, 20, 40].map(|n| {
            let mut data = ProcessMetrics::new((n + 2) as u32);
            data.start_ticks = Metric::Value(1);
            data.resident_bytes = Metric::Value(100);
            data.growth_bytes_per_second = Metric::Value(n);
            Sample {
                collected_at: Duration::ZERO,
                data,
            }
        });
        let leaders = leaders(&rows, true);
        assert_eq!(
            leaders
                .iter()
                .map(|c| c.growth_bytes_per_second.unwrap())
                .collect::<Vec<_>>(),
            [50, 40, 20]
        );
    }
}
