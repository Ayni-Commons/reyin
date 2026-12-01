//! Time and randomness: [`Clock`], [`Rng`] and their system implementations.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::BoxFuture;
use crate::limits;

/// A point in time: UTC, milliseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(i64);

impl Timestamp {
    /// From milliseconds since the epoch.
    #[must_use]
    pub const fn from_millis(ms: i64) -> Self {
        Self(ms)
    }

    /// Milliseconds since the epoch.
    #[must_use]
    pub const fn as_millis(self) -> i64 {
        self.0
    }

    /// Adds a duration, stopping at the largest value instead of overflowing.
    #[must_use]
    pub fn saturating_add(self, d: Duration) -> Self {
        let ms = i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
        Self(self.0.saturating_add(ms))
    }

    /// Subtracts a duration, stopping at the smallest value instead of overflowing.
    #[must_use]
    pub fn saturating_sub(self, d: Duration) -> Self {
        let ms = i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
        Self(self.0.saturating_sub(ms))
    }
}

/// The source of time. The engine reads time and waits only through this trait, never
/// through the runtime's own clock, so tests can drive it by hand.
pub trait Clock: Send + Sync {
    /// The current UTC time in milliseconds.
    fn now(&self) -> Timestamp;
    /// Completes after `d` (at most [`limits::MAX_SLEEP_SECS`]; longer is shortened).
    fn sleep(&self, d: Duration) -> BoxFuture<'_, ()>;
    /// A monotonic reading: never goes back, and has no meaning on its own.
    fn monotonic(&self) -> Duration;
}

/// The wall clock and the runtime's timer. `sleep` needs a Tokio runtime with the time
/// driver (the host's).
#[derive(Clone, Copy, Debug)]
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    /// A clock whose monotonic reading starts at zero now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        Timestamp(ms)
    }

    fn sleep(&self, d: Duration) -> BoxFuture<'_, ()> {
        let d = d.min(Duration::from_secs(limits::MAX_SLEEP_SECS));
        Box::pin(tokio::time::sleep(d))
    }

    fn monotonic(&self) -> Duration {
        self.start.elapsed()
    }
}

/// A source of random numbers for backoff jitter. Not for secrets or keys.
pub trait Rng: Send + Sync {
    /// The next number.
    fn next_u64(&self) -> u64;
}

/// Numbers seeded by the standard library's per-process random keys. Good enough to
/// spread retries; not a source of secrets, and not predictable by tests (use the
/// seeded fake there).
#[derive(Clone, Debug, Default)]
pub struct SystemRng {
    state: RandomState,
}

impl SystemRng {
    /// A new generator.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Rng for SystemRng {
    fn next_u64(&self) -> u64 {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut h = self.state.build_hasher();
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        h.finish()
    }
}
