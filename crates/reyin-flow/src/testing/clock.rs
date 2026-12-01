use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use super::lock;
use crate::ports::{BoxFuture, Clock, Rng, Timestamp};

struct Slot {
    done: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

struct State {
    now_ms: i64,
    mono: Duration,
    next: u64,
    sleepers: BTreeMap<(Duration, u64), Arc<Slot>>,
}

/// A clock that moves only when a test says so. `sleep` registers the sleeper at the
/// call; [`ManualClock::advance`] wakes the sleepers whose time has come, in the order
/// of their deadlines (ties in the order they were registered). Sleeps are not capped:
/// this is a test clock.
#[derive(Clone)]
pub struct ManualClock {
    inner: Arc<Mutex<State>>,
}

impl std::fmt::Debug for ManualClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = lock(&self.inner);
        f.debug_struct("ManualClock")
            .field("now_ms", &s.now_ms)
            .field("sleepers", &s.sleepers.len())
            .finish()
    }
}

impl ManualClock {
    /// A clock that starts at `start`.
    #[must_use]
    pub fn new(start: Timestamp) -> Self {
        Self {
            inner: Arc::new(Mutex::new(State {
                now_ms: start.as_millis(),
                mono: Duration::ZERO,
                next: 0,
                sleepers: BTreeMap::new(),
            })),
        }
    }

    /// Sets the wall-clock reading only (the monotonic reading and the sleepers do not
    /// move): an NTP step, forwards or backwards.
    pub fn set_wall(&self, t: Timestamp) {
        lock(&self.inner).now_ms = t.as_millis();
    }

    /// Moves time forward and wakes the sleepers that are due, in deadline order.
    /// Returns how many woke.
    pub fn advance(&self, d: Duration) -> usize {
        let due: Vec<Arc<Slot>> = {
            let mut s = lock(&self.inner);
            s.now_ms = s
                .now_ms
                .saturating_add(i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
            s.mono = s.mono.saturating_add(d);
            let mono = s.mono;
            let keys: Vec<_> = s
                .sleepers
                .range(..=(mono, u64::MAX))
                .map(|(k, _)| *k)
                .collect();
            keys.iter().filter_map(|k| s.sleepers.remove(k)).collect()
        };
        let n = due.len();
        for slot in due {
            slot.done.store(true, Ordering::SeqCst);
            if let Some(w) = lock(&slot.waker).take() {
                w.wake();
            }
        }
        n
    }

    /// Advances the clock exactly to the earliest sleeper's deadline and wakes it (and any
    /// other sleeper due then). Returns `false`, changing nothing, when nobody sleeps.
    /// This is what a deterministic driver calls when every task is waiting for time.
    pub fn advance_to_next(&self) -> bool {
        let step = {
            let s = lock(&self.inner);
            s.sleepers
                .keys()
                .next()
                .map(|(at, _)| at.saturating_sub(s.mono))
        };
        match step {
            Some(d) => {
                self.advance(d);
                true
            }
            None => false,
        }
    }

    /// The monotonic time, for tests that measure virtual elapsed time.
    #[must_use]
    pub fn monotonic_for_test(&self) -> Duration {
        lock(&self.inner).mono
    }

    /// How many sleepers wait.
    #[must_use]
    pub fn sleepers(&self) -> usize {
        lock(&self.inner).sleepers.len()
    }
}

struct Sleep {
    clock: Arc<Mutex<State>>,
    key: Option<(Duration, u64)>,
    slot: Arc<Slot>,
}

impl Future for Sleep {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.slot.done.load(Ordering::SeqCst) || self.key.is_none() {
            return Poll::Ready(());
        }
        *lock(&self.slot.waker) = Some(cx.waker().clone());
        // `advance` may have run between the first check and the waker being stored.
        if self.slot.done.load(Ordering::SeqCst) {
            return Poll::Ready(());
        }
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if let Some(k) = self.key {
            lock(&self.clock).sleepers.remove(&k);
        }
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_millis(lock(&self.inner).now_ms)
    }

    fn sleep(&self, d: Duration) -> BoxFuture<'_, ()> {
        let slot = Arc::new(Slot {
            done: AtomicBool::new(false),
            waker: Mutex::new(None),
        });
        let key = if d.is_zero() {
            None
        } else {
            let mut s = lock(&self.inner);
            s.next += 1;
            let k = (s.mono.saturating_add(d), s.next);
            s.sleepers.insert(k, Arc::clone(&slot));
            Some(k)
        };
        Box::pin(Sleep {
            clock: Arc::clone(&self.inner),
            key,
            slot,
        })
    }

    fn monotonic(&self) -> Duration {
        lock(&self.inner).mono
    }
}

/// A seeded generator (SplitMix64): the same seed gives the same numbers. Safe to share
/// between threads; the order of numbers then depends on the order of the calls.
#[derive(Debug)]
pub struct SeededRng(AtomicU64);

impl SeededRng {
    /// A generator from a seed.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(AtomicU64::new(seed))
    }
}

impl Rng for SeededRng {
    fn next_u64(&self) -> u64 {
        let mut z = self
            .0
            .fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
            .wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}
