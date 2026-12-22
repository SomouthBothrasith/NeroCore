//! Evidence for observation and warnings. Nothing here authorizes recovery.
use crate::{
    config::Pressure,
    metrics::Metric,
    prediction::{Forecast, commit_remaining, critical_reserve},
    snapshot::{PressureSignal, SystemSnapshot},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const MIB: u64 = 1 << 20;

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[repr(usize)]
pub enum Level {
    #[default]
    Normal,
    Elevated,
    High,
    Critical,
    Emergency,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Confidence {
    Low,
    Moderate,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Assessment {
    pub level: Level,
    pub confidence: Confidence,
    pub reason: String,
    pub changed: bool,
    pub suggestion: String,
}

impl Assessment {
    /// Warnings and the start of an incident share the same confidence gate.
    pub fn warrants_warning(&self) -> bool {
        self.level >= Level::High && self.confidence != Confidence::Low
    }
}

impl Level {
    pub fn suggestion(self) -> &'static str {
        match self {
            Self::Normal => "No intervention suggested.",
            Self::Elevated => "Check memory trends before starting more work.",
            Self::High => "Save work and review growing applications.",
            Self::Critical | Self::Emergency => {
                "Save work now. Pause new workloads and close unneeded applications after saving."
            }
        }
    }
}

fn band(cfg: &Pressure, bps: u16, current: Level) -> Level {
    use Level::*;
    let levels = [
        (Elevated, cfg.elevated_percent),
        (High, cfg.high_percent),
        (Critical, cfg.critical_percent),
        (Emergency, cfg.emergency_percent),
    ];
    levels
        .into_iter()
        .rev()
        .find(|&(level, threshold)| {
            let release = if current >= level {
                cfg.hysteresis_percent
            } else {
                0
            };
            bps >= u16::from(threshold.saturating_sub(release)) * 100
        })
        .map_or(Normal, |(level, _)| level)
}

fn rate(old: Metric<u64>, new: Metric<u64>, seconds: f64) -> Option<f64> {
    match (old, new) {
        (Metric::Value(a), Metric::Value(b)) if seconds > 0. => {
            Some(b.checked_sub(a)? as f64 / seconds)
        }
        _ => None,
    }
}

#[derive(Default)]
pub struct Classifier {
    level: Level,
    previous: Option<SystemSnapshot>,
    pending: Option<(Level, Duration)>,
}

impl Classifier {
    pub fn level(&self) -> Level {
        self.level
    }

    pub fn missing(&mut self) -> Assessment {
        self.previous = None;
        self.pending = None;
        Assessment {
            level: self.level,
            confidence: Confidence::Low,
            changed: false,
            reason: "No fresh pressure evidence. Holding the last level.".into(),
            suggestion: "Check sampler health with nerocore doctor.".into(),
        }
    }

    pub fn observe(
        &mut self,
        s: &SystemSnapshot,
        now: Duration,
        max_age: Duration,
        cfg: &Pressure,
        forecast: Forecast,
    ) -> Assessment {
        use Level::*;
        let Ok(m) = s.current(now, max_age) else {
            return self.missing();
        };
        if let Some(prev) = self.previous {
            let Some(gap) = s.collected_at.checked_sub(prev.collected_at) else {
                return self.missing();
            };
            if gap.is_zero() {
                return self.missing();
            }
            if gap > max_age {
                self.previous = None;
                self.pending = None;
            }
        }
        let mut swapping = false;
        let mut faults = false;
        let mut stalled = false;
        let mut severe = false;
        let mut reliable_rates = false;
        if let Some(prev) = self.previous {
            let dt = (s.collected_at - prev.collected_at).as_secs_f64();
            let p = prev.data;
            let input = rate(p.swap_in_bytes_total, m.swap_in_bytes_total, dt);
            let output = rate(p.swap_out_bytes_total, m.swap_out_bytes_total, dt);
            swapping = input.unwrap_or_default() + output.unwrap_or_default() >= 4.0 * MIB as f64;
            let major = rate(p.major_faults_total, m.major_faults_total, dt);
            faults = major.is_some_and(|n| n >= 100.);
            let some = rate(p.psi_some_us_total, m.psi_some_us_total, dt);
            let full = rate(p.psi_full_us_total, m.psi_full_us_total, dt);
            stalled = some.is_some_and(|n| n >= 100_000.) || full.is_some_and(|n| n >= 20_000.);
            severe = full.is_some_and(|n| n >= 100_000.);
            reliable_rates =
                full.is_some() && major.is_some() && input.is_some() && output.is_some();
        }
        self.previous = Some(*s);
        let native = matches!(
            m.pressure,
            Metric::Value(PressureSignal::Warning | PressureSignal::Critical)
        );
        let urgent = m.pressure == Metric::Value(PressureSignal::Critical);
        let thrash = swapping && faults;
        let ram = match (m.physical_total_bytes, m.available_bytes) {
            (Metric::Value(t), Metric::Value(a)) if a <= t && t > 0 => Some((t, a)),
            _ => None,
        };
        let commit = commit_remaining(m);
        if ram.is_none() && !native && !thrash && !stalled && commit.is_none() {
            self.pending = None;
            return self.held();
        }
        let mut target = Normal;
        let mut why = "No sustained shortage or paging stress";
        let mut very_low = false;
        // Plenty of RAM is left: below the Elevated band and well above the
        // reserve. Stalls then come from swap or file reads, not a shortage.
        let mut ample = false;
        if let Some((total, available)) = ram {
            let bps = match m.utilization_bps {
                Metric::Value(n) if n <= 10000 => n,
                _ => ((total - available) as u128 * 10000 / total as u128) as u16,
            };
            let raw = band(cfg, bps, self.level);
            let reserve = critical_reserve(total, cfg.critical_percent);
            let exit_margin = if self.level >= Critical {
                reserve / 2
            } else {
                0
            };
            let low = available <= reserve + exit_margin;
            ample = bps < u16::from(cfg.elevated_percent) * 100 && available > reserve * 2;
            very_low = available <= reserve / 2 && (raw == Emergency || available <= 128 * MIB);
            if low {
                target = Critical;
                why = "Available RAM is within the critical reserve";
            } else if raw >= High && available <= reserve * 2 {
                target = High;
                why = "High utilization with limited RAM headroom";
            } else if raw >= Elevated {
                target = Elevated;
                why = "Elevated utilization with remaining RAM headroom";
            }
        }
        let tight_commit = commit.is_some_and(|n| n <= 256 * MIB);
        let soon = [forecast.ram, forecast.commit]
            .into_iter()
            .flatten()
            .map(|e| e.seconds)
            .min();
        let fast = matches!(m.growth_bytes_per_second,Metric::Value(n) if n>=64*MIB as i64);
        let mut raise = |level, reason| {
            if level >= target {
                target = level;
                why = reason
            }
        };
        if fast || swapping || faults {
            raise(Elevated, "Rapid memory growth, swapping or major faults");
        }
        if tight_commit {
            raise(Critical, "Enforced commit headroom is at most 256 MiB");
        }
        if soon.is_some_and(|s| s <= 120) {
            raise(High, "Projected shortage within two minutes");
        }
        if soon.is_some_and(|s| s <= 30) {
            raise(Critical, "Projected shortage within 30 seconds");
        }
        // On Linux the native event is itself a stall. Elsewhere the system
        // judges its own headroom.
        let native_stall = native && !urgent && matches!(m.psi_full_us_total, Metric::Value(_));
        if ample && (stalled || thrash || native_stall) {
            raise(
                Elevated,
                "Programs wait for memory, but plenty of RAM is available",
            );
        }
        if stalled && !ample {
            raise(High, "Memory pressure stalls are sustained");
        }
        if thrash && !ample {
            raise(High, "Swap traffic and major faults indicate thrashing");
        }
        if native && !(native_stall && ample) {
            raise(High, "Native memory pressure warning");
        }
        if severe && !ample || urgent {
            raise(Critical, "Severe full stalls or critical native pressure");
        }
        if (very_low || commit == Some(0)) && (stalled || thrash || native || fast) {
            raise(Emergency, "Exhausted headroom with corroborating pressure");
        }
        if ram.is_none() && target < self.level {
            self.pending = None;
            return self.held();
        }
        let confidence = if ram.is_none() {
            Confidence::Low
        } else if reliable_rates || native {
            Confidence::High
        } else {
            Confidence::Moderate
        };
        let prior = self.level;
        if target == prior {
            self.pending = None;
        } else {
            let since = match self.pending {
                Some((candidate, t)) if candidate == target => t,
                _ => s.collected_at,
            };
            self.pending = Some((target, since));
            let delay = if target < prior {
                Duration::from_secs(cfg.recovery_seconds)
            } else {
                Duration::from_millis(cfg.sustain_ms)
            };
            if s.collected_at - since >= delay || target > prior && (native || target == Emergency)
            {
                self.level = target;
                self.pending = None;
            }
        }
        let reason = if self.level != prior {
            format!("{prior:?} to {target:?}. {why}.")
        } else if self.pending.is_some() {
            format!("Holding {prior:?} while checking {target:?}. {why}.")
        } else {
            format!("{why}.")
        };
        Assessment {
            level: self.level,
            reason,
            confidence,
            changed: prior != self.level,
            suggestion: self.level.suggestion().into(),
        }
    }

    fn held(&self) -> Assessment {
        Assessment {
            level: self.level,
            confidence: Confidence::Low,
            changed: false,
            reason: "RAM headroom unavailable. Holding the last level.".into(),
            suggestion: "Check sampler health with nerocore doctor.".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{metrics::Sample, snapshot::SystemMetrics};
    fn sample(t: u64, total_mib: u64, free_mib: u64) -> SystemSnapshot {
        Sample {
            collected_at: Duration::from_secs(t),
            data: SystemMetrics {
                physical_total_bytes: Metric::Value(total_mib * MIB),
                available_bytes: Metric::Value(free_mib * MIB),
                ..Default::default()
            },
        }
    }
    fn step(c: &mut Classifier, s: SystemSnapshot) -> Assessment {
        c.observe(
            &s,
            s.collected_at,
            Duration::from_secs(4),
            &Pressure::default(),
            Forecast::default(),
        )
    }
    #[test]
    fn inclusive_boundaries_and_release_margin() {
        use Level::*;
        for (bps, below, level) in [
            (7500, Normal, Elevated),
            (8500, Elevated, High),
            (9200, High, Critical),
            (9700, Critical, Emergency),
        ] {
            let b = |n, l| band(&Pressure::default(), n, l);
            assert_eq!(b(bps - 1, Normal), below);
            assert_eq!(b(bps, Normal), level);
            assert_eq!(b(bps + 1, Normal), level);
            assert_eq!(b(bps - 500, level), level);
            assert_eq!(b(bps - 501, level), below);
        }
    }
    #[test]
    fn capacity_and_high_utilization_are_not_emergency_evidence() {
        for gb in [4, 8, 16, 32, 64, 128] {
            let mut c = Classifier::default();
            let total = gb * 1024;
            step(&mut c, sample(0, total, total / 40));
            let a = step(&mut c, sample(2, total, total / 40));
            assert_ne!(a.level, Level::Emergency);
            if gb == 128 {
                assert!(a.level < Level::Critical);
            }
            if gb == 4 {
                assert_eq!(a.level, Level::Critical);
            }
        }
    }
    #[test]
    fn debounces_oscillation_and_waits_for_sustained_recovery() {
        let mut c = Classifier::default();
        for (t, free) in [2490, 2510, 2490, 2510].into_iter().enumerate() {
            assert_eq!(
                step(&mut c, sample(t as u64, 10000, free)).level,
                Level::Normal
            );
        }
        step(&mut c, sample(4, 10000, 2400));
        let up = step(&mut c, sample(6, 10000, 2400));
        assert!(up.changed && up.reason.contains("Elevated"));
        assert_eq!(step(&mut c, sample(7, 10000, 2510)).level, Level::Elevated);
        for t in 8..13 {
            assert_eq!(step(&mut c, sample(t, 10000, 4500)).level, Level::Elevated);
        }
        assert_eq!(step(&mut c, sample(13, 10000, 4500)).level, Level::Normal);
    }
    #[test]
    fn urgent_pressure_and_stale_or_absent_measurements() {
        let mut c = Classifier::default();
        let mut s = sample(1, 8000, 100);
        s.data.pressure = Metric::Value(PressureSignal::Critical);
        assert_eq!(step(&mut c, s).level, Level::Emergency);
        let a = c.observe(
            &s,
            Duration::from_secs(99),
            Duration::from_secs(3),
            &Pressure::default(),
            Forecast::default(),
        );
        assert_eq!(a.confidence, Confidence::Low);
        assert_eq!(a.level, Level::Emergency);
        s.data = Default::default();
        assert_eq!(step(&mut c, s).confidence, Confidence::Low);
    }
    #[test]
    fn sustained_stalls_and_enforced_commit_are_independent_signals() {
        for strict in [true, false] {
            let mut c = Classifier::default();
            for t in 0..=3 {
                let mut s = sample(t, 16000, 8000);
                s.data.committed_bytes = Metric::Value(3990 * MIB);
                s.data.commit_limit_bytes = Metric::Value(4000 * MIB);
                s.data.commit_limit_enforced = Metric::Value(strict);
                step(&mut c, s);
            }
            assert_eq!(
                c.level(),
                if strict {
                    Level::Critical
                } else {
                    Level::Normal
                }
            );
        }
        let mut c = Classifier::default();
        for t in 0..=3 {
            let mut s = sample(t, 16000, 3900);
            s.data.psi_full_us_total = Metric::Value(t * 110_000);
            step(&mut c, s);
        }
        assert_eq!(c.level(), Level::Critical);
    }

    #[test]
    fn stalls_with_plenty_of_ram_never_warn() {
        // Severe stalls and thrashing at once. 4000 MiB is a quarter of RAM,
        // where the Elevated band starts.
        let run = |free: u64, event: Option<PressureSignal>| {
            let mut c = Classifier::default();
            let mut last = None;
            for t in 0..=9 {
                let mut s = sample(t, 16000, free);
                s.data.psi_full_us_total = Metric::Value(t * 300_000);
                s.data.psi_some_us_total = Metric::Value(t * 500_000);
                s.data.swap_in_bytes_total = Metric::Value(t * 64 * MIB);
                s.data.swap_out_bytes_total = Metric::Value(0);
                s.data.major_faults_total = Metric::Value(t * 5000);
                if let Some(event) = event {
                    s.data.pressure = Metric::Value(event);
                }
                let a = step(&mut c, s);
                let quiet = free > 4000 && event != Some(PressureSignal::Critical);
                assert!(!quiet || !a.warrants_warning(), "{a:?}");
                last = Some(a);
            }
            last.unwrap()
        };
        for event in [None, Some(PressureSignal::Warning)] {
            let a = run(9000, event);
            assert_eq!(a.level, Level::Elevated);
            assert!(a.reason.contains("plenty of RAM"), "{}", a.reason);
            assert_eq!(run(4001, event).level, Level::Elevated);
            assert_eq!(run(4000, event).level, Level::Critical);
        }
        // The system's own critical event always counts.
        assert_eq!(
            run(9000, Some(PressureSignal::Critical)).level,
            Level::Critical
        );
        // Without PSI, a native warning is not a stall. Trust it at once.
        let mut s = sample(1, 16000, 9000);
        s.data.pressure = Metric::Value(PressureSignal::Warning);
        assert_eq!(step(&mut Classifier::default(), s).level, Level::High);
        // Stalls count as soon as headroom shrinks.
        s = sample(1, 16000, 3900);
        s.data.pressure = Metric::Value(PressureSignal::Warning);
        s.data.psi_full_us_total = Metric::Value(0);
        assert_eq!(step(&mut Classifier::default(), s).level, Level::High);
    }

    #[test]
    fn rates_require_consecutive_observations() {
        let mut c = Classifier::default();
        for t in 0..=4 {
            let mut s = sample(t, 16000, 3900);
            s.data.swap_out_bytes_total = Metric::Value(t * 8 * MIB);
            s.data.major_faults_total = Metric::Value(t * 500);
            let a = step(&mut c, s);
            if t >= 3 {
                assert_eq!(a.level, Level::High);
                assert!(a.reason.contains("thrashing"));
            }
        }
    }
}
