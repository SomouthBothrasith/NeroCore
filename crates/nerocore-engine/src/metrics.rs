//! Measurements use a monotonic clock relative to one monitoring session.
use std::time::Duration;

/// A failed or skipped measurement must never be substituted with a numeric zero.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    NotCollected,
    Unsupported,
    PermissionDenied,
    ProcessExited,
    TimedOut,
    InvalidData,
    Io,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric<T> {
    Value(T),
    Missing(Unavailable),
}

impl<T> Default for Metric<T> {
    fn default() -> Self {
        Self::Missing(Unavailable::NotCollected)
    }
}

impl<T> Metric<T> {
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Metric<U> {
        match self {
            Self::Value(v) => Metric::Value(f(v)),
            Self::Missing(reason) => Metric::Missing(reason),
        }
    }
}

/// Collection time belongs to the whole observation. Never retimestamp cached values.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample<T> {
    pub collected_at: Duration,
    pub data: T,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeError {
    Future,
    Stale,
}

impl<T> Sample<T> {
    /// A sample exactly at the age limit remains valid. Reject clock regressions.
    pub fn current(&self, now: Duration, max_age: Duration) -> Result<&T, TimeError> {
        let age = now
            .checked_sub(self.collected_at)
            .ok_or(TimeError::Future)?;
        if age > max_age {
            return Err(TimeError::Stale);
        }
        Ok(&self.data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_missing_and_stale_are_distinct() {
        let at = Duration::from_secs(3);
        let ttl = Duration::from_secs(1);
        let zero = Sample {
            collected_at: at,
            data: Metric::Value(0_u64),
        };
        let missing = Sample {
            collected_at: at,
            data: Metric::<u64>::Missing(Unavailable::PermissionDenied),
        };
        assert_eq!(zero.current(at + ttl, ttl), Ok(&Metric::Value(0)));
        assert_eq!(
            missing.current(at, ttl),
            Ok(&Metric::Missing(Unavailable::PermissionDenied))
        );
        assert_eq!(
            zero.current(at + ttl + Duration::from_nanos(1), ttl),
            Err(TimeError::Stale)
        );
        assert_eq!(zero.current(Duration::ZERO, ttl), Err(TimeError::Future));
    }
}
