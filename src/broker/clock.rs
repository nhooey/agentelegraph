//! Clock effect boundary for deterministic wall-clock reads in broker services and tests.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use crate::core::{DomainError, TimestampMs};
use crate::util::now_unix_ms;

/// Effect boundary providing current Unix timestamps in milliseconds.
pub trait Clock: Send + Sync + fmt::Debug {
    /// Returns the current timestamp as validated Unix milliseconds.
    fn now_ms(&self) -> Result<TimestampMs, DomainError>;
}

impl<C: Clock + ?Sized> Clock for Arc<C> {
    fn now_ms(&self) -> Result<TimestampMs, DomainError> {
        (**self).now_ms()
    }
}

/// Production [`Clock`] backed by [`crate::util::now_unix_ms`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> Result<TimestampMs, DomainError> {
        TimestampMs::new(now_unix_ms())
    }
}

/// Thread-safe manual [`Clock`] test double supporting deterministic time control
/// without wall-clock sleeps.
///
/// Cloning a `ManualClock` returns another handle sharing the same underlying atomic timestamp.
#[derive(Debug, Clone)]
pub struct ManualClock {
    now_ms: Arc<AtomicI64>,
    initial: TimestampMs,
}

impl ManualClock {
    /// Creates a manual clock initialized to `initial`.
    #[must_use]
    pub fn new(initial: TimestampMs) -> Self {
        Self {
            now_ms: Arc::new(AtomicI64::new(initial.as_i64())),
            initial,
        }
    }

    /// Creates a manual clock initialized to `ms` Unix milliseconds after validation.
    pub fn from_millis(ms: i64) -> Result<Self, DomainError> {
        TimestampMs::new(ms).map(Self::new)
    }

    /// Returns the current manual timestamp.
    #[must_use]
    pub fn current(&self) -> TimestampMs {
        TimestampMs::new(self.now_ms.load(Ordering::Acquire)).unwrap_or(self.initial)
    }

    /// Sets the clock atomically to `timestamp`.
    pub fn set(&self, timestamp: TimestampMs) {
        self.now_ms.store(timestamp.as_i64(), Ordering::Release);
    }

    /// Validates and sets the clock atomically to `ms` Unix milliseconds.
    pub fn set_millis(&self, ms: i64) -> Result<TimestampMs, DomainError> {
        let timestamp = TimestampMs::new(ms)?;
        self.set(timestamp);
        Ok(timestamp)
    }

    /// Atomically advances the clock by `delta_ms` milliseconds using saturating arithmetic
    /// and returns the resulting timestamp.
    pub fn advance_ms(&self, delta_ms: u64) -> TimestampMs {
        let delta = i64::try_from(delta_ms).unwrap_or(i64::MAX);
        let mut updated = self.initial.as_i64();
        let _ = self
            .now_ms
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                let next = current.saturating_add(delta).max(0);
                updated = next;
                Some(next)
            });
        TimestampMs::new(updated).unwrap_or(self.initial)
    }

    /// Atomically advances the clock by `delta_secs` seconds and returns the resulting timestamp.
    pub fn advance_secs(&self, delta_secs: u64) -> TimestampMs {
        self.advance_ms(delta_secs.saturating_mul(1_000))
    }

    /// Atomically advances the clock by `duration` and returns the resulting timestamp.
    pub fn advance(&self, duration: Duration) -> TimestampMs {
        let delta_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        self.advance_ms(delta_ms)
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> Result<TimestampMs, DomainError> {
        TimestampMs::new(self.now_ms.load(Ordering::Acquire))
    }
}
