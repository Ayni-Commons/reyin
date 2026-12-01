//! The retry schedule (spec section 6.2), in integer arithmetic.

use std::time::Duration;

use crate::model::{Jitter, RetrySpec};
use crate::ports::Rng;

/// The longest `Retry-After` the engine honours.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);

/// The retry policy of one step, every field filled in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RetryPlan {
    /// Attempts in total, 1 to 5.
    pub max_attempts: u8,
    /// The first wait, milliseconds.
    pub initial_ms: u32,
    /// The growth per attempt, in percent (100 means constant).
    pub factor_percent: u16,
    /// The longest wait, milliseconds.
    pub max_ms: u32,
    /// The jitter.
    pub jitter: Jitter,
}

impl RetryPlan {
    /// The plan of a step: the step's own values over the defaults (`initial_ms` 500,
    /// `factor_percent` 200, `max_ms` 60 000, full jitter) and the executor's default
    /// attempt count. The attempt count is clamped to 1 to 5 whatever the source says.
    #[must_use]
    pub fn new(spec: Option<&RetrySpec>, default_attempts: u8) -> Self {
        let s = spec.cloned().unwrap_or_default();
        Self {
            max_attempts: s.max_attempts.unwrap_or(default_attempts).clamp(1, 5),
            initial_ms: s.initial_ms.unwrap_or(500),
            factor_percent: s.factor_percent.unwrap_or(200).max(100),
            max_ms: s.max_ms.unwrap_or(60_000),
            jitter: s.jitter.unwrap_or(Jitter::Full),
        }
    }

    /// The upper bound of the wait before attempt `n + 1` (`n` counts from 1):
    /// `min(max_ms, initial_ms * (factor_percent / 100)^(n - 1))`, saturating.
    #[must_use]
    pub fn base_ms(&self, n: u8) -> u64 {
        let cap = u64::from(self.max_ms);
        let mut v = u64::from(self.initial_ms).min(cap);
        for _ in 1..n {
            v = v
                .saturating_mul(u64::from(self.factor_percent))
                .checked_div(100)
                .unwrap_or(0)
                .min(cap);
        }
        v
    }

    /// The wait before attempt `n + 1`. `Jitter::None` waits the base; `Jitter::Full`
    /// waits `rng % (base + 1)` milliseconds. A `retry_after` (itself capped at
    /// [`MAX_RETRY_AFTER`]) raises the wait to at least that, but never above four times
    /// `max_ms`.
    #[must_use]
    pub fn delay(&self, n: u8, rng: &dyn Rng, retry_after: Option<Duration>) -> Duration {
        let base = self.base_ms(n);
        let mut ms = match self.jitter {
            Jitter::None => base,
            Jitter::Full => rng.next_u64() % base.saturating_add(1),
        };
        if let Some(ra) = retry_after {
            let ra = ra.min(MAX_RETRY_AFTER);
            let ra_ms = u64::try_from(ra.as_millis()).unwrap_or(u64::MAX);
            ms = ms.max(ra_ms).min(u64::from(self.max_ms).saturating_mul(4));
        }
        Duration::from_millis(ms)
    }
}
