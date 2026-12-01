//! The trigger-then-fetch limiter (HK-E20, MD-20).
//!
//! A delivery from a platform without a verifiable body signature is only a hint; the flow
//! then fetches the authoritative object through the authenticated API. This limiter bounds
//! those fetches per connection:
//!
//! * at most `per_minute` fetches in any 60 s (default 30, configurable 1 to 120);
//! * at most one in flight per object id;
//! * no second fetch of the same object id within 5 minutes.
//!
//! A denied request waits (the delivery stays `pending`) and is retried; it is never fetched
//! ahead of the limit. A refusal does not use up the rate budget, so a flood of repeated ids
//! cannot starve other objects. State is bounded: a full table refuses (fails closed).
//!
//! A grant is a lease: [`FetchGate::lease`] returns a [`FetchLease`] that ends the grant when
//! it is dropped, so a fetch that is cancelled, fails or panics never stays in flight. As a
//! second line, a grant that is somehow never closed (the guard was leaked) is reclaimed
//! after [`MAX_LEASE`], so a stuck grant cannot fill the table.
//!
//! Time is injected as a monotonic [`Duration`] from any fixed origin.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::types::ConnectionId;

/// The default fetches per minute.
pub const DEFAULT_PER_MINUTE: u32 = 30;
/// The configurable range of fetches per minute.
pub const PER_MINUTE_RANGE: std::ops::RangeInclusive<u32> = 1..=120;
/// The wait before the same object id may be fetched again.
pub const OBJECT_COOLDOWN: Duration = Duration::from_secs(300);
/// The longest object id.
pub const MAX_OBJECT_ID_BYTES: usize = 256;
/// The most object ids remembered per connection; beyond it requests are refused.
pub const MAX_TRACKED_OBJECTS: usize = 10_000;
/// The most connections tracked.
pub const MAX_CONNECTIONS: usize = 256;

/// The longest a grant may stay in flight; after it the grant is reclaimed.
pub const MAX_LEASE: Duration = Duration::from_secs(600);

const WINDOW: Duration = Duration::from_secs(60);

/// Why a fetch must wait. The delivery stays `pending`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FetchDenied {
    /// The per-minute budget of the connection is used.
    #[error("fetch rate limit reached")]
    RateLimited {
        /// When the next slot opens.
        retry_after: Duration,
    },
    /// The same object id is being fetched.
    #[error("object fetch already in flight")]
    InFlight,
    /// The same object id was fetched less than 5 minutes ago.
    #[error("object fetched recently")]
    Cooldown {
        /// When the object may be fetched again.
        retry_after: Duration,
    },
    /// The object id is empty, over 256 bytes or not printable ASCII.
    #[error("invalid object id")]
    InvalidObject,
    /// The tracking table is full.
    #[error("fetch tracking table full")]
    TableFull,
}

/// Counters for `hooks.status`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FetchCounters {
    /// Fetches granted.
    pub granted: u64,
    /// Requests refused by the per-minute budget (`fetch_rate_limited`).
    pub fetch_rate_limited: u64,
    /// Requests refused for another reason.
    pub other_denied: u64,
}

#[derive(Default)]
struct ConnState {
    starts: VecDeque<Duration>,
    /// Object id to (start of the grant, its generation).
    in_flight: HashMap<String, (Duration, u64)>,
    last_fetch: HashMap<String, Duration>,
}

/// The limiter. Wrap it in a mutex to share it.
pub struct FetchLimiter {
    per_minute: u32,
    connections: HashMap<ConnectionId, ConnState>,
    counters: FetchCounters,
    next_generation: u64,
}

impl FetchLimiter {
    /// A limiter with `per_minute` fetches per connection, clamped to 1 to 120.
    #[must_use]
    pub fn new(per_minute: u32) -> Self {
        Self {
            per_minute: per_minute.clamp(*PER_MINUTE_RANGE.start(), *PER_MINUTE_RANGE.end()),
            connections: HashMap::new(),
            counters: FetchCounters::default(),
            next_generation: 0,
        }
    }

    /// The counters.
    #[must_use]
    pub const fn counters(&self) -> FetchCounters {
        self.counters
    }

    /// Asks to fetch `object_id` now. A grant must be closed with [`FetchLimiter::finish`].
    ///
    /// # Errors
    ///
    /// [`FetchDenied`] with the reason; nothing is recorded then.
    pub fn try_acquire(
        &mut self,
        connection: &ConnectionId,
        object_id: &str,
        now: Duration,
    ) -> Result<(), FetchDenied> {
        self.try_acquire_generation(connection, object_id, now)
            .map(|_| ())
    }

    /// As [`FetchLimiter::try_acquire`], and returns the number of the grant, so that
    /// [`FetchLimiter::finish_generation`] ends only this grant.
    ///
    /// # Errors
    ///
    /// [`FetchDenied`] with the reason; nothing is recorded then.
    pub fn try_acquire_generation(
        &mut self,
        connection: &ConnectionId,
        object_id: &str,
        now: Duration,
    ) -> Result<u64, FetchDenied> {
        let r = self.acquire(connection, object_id, now);
        match r {
            Ok(_) => self.counters.granted += 1,
            Err(FetchDenied::RateLimited { .. }) => self.counters.fetch_rate_limited += 1,
            Err(_) => self.counters.other_denied += 1,
        }
        r
    }

    fn acquire(
        &mut self,
        connection: &ConnectionId,
        object_id: &str,
        now: Duration,
    ) -> Result<u64, FetchDenied> {
        if object_id.is_empty()
            || object_id.len() > MAX_OBJECT_ID_BYTES
            || !object_id.bytes().all(|b| (0x21..=0x7e).contains(&b))
        {
            return Err(FetchDenied::InvalidObject);
        }
        if !self.connections.contains_key(connection) && self.connections.len() >= MAX_CONNECTIONS {
            return Err(FetchDenied::TableFull);
        }
        let per_minute = self.per_minute as usize;
        let st = self.connections.entry(connection.clone()).or_default();
        while st
            .starts
            .front()
            .is_some_and(|t| now.saturating_sub(*t) >= WINDOW)
        {
            st.starts.pop_front();
        }
        st.last_fetch
            .retain(|_, t| now.saturating_sub(*t) < OBJECT_COOLDOWN);
        st.in_flight
            .retain(|_, (t, _)| now.saturating_sub(*t) < MAX_LEASE);

        if st.in_flight.contains_key(object_id) {
            return Err(FetchDenied::InFlight);
        }
        if let Some(t) = st.last_fetch.get(object_id) {
            return Err(FetchDenied::Cooldown {
                retry_after: OBJECT_COOLDOWN.saturating_sub(now.saturating_sub(*t)),
            });
        }
        if st.starts.len() >= per_minute {
            let oldest = st.starts.front().copied().unwrap_or(now);
            return Err(FetchDenied::RateLimited {
                retry_after: WINDOW.saturating_sub(now.saturating_sub(oldest)),
            });
        }
        // Each object counts once, whether it is in flight, in its cooldown, or both.
        let tracked = st.in_flight.len()
            + st.last_fetch
                .keys()
                .filter(|k| !st.in_flight.contains_key(*k))
                .count();
        if tracked >= MAX_TRACKED_OBJECTS {
            return Err(FetchDenied::TableFull);
        }
        self.next_generation += 1;
        let generation = self.next_generation;
        st.starts.push_back(now);
        st.in_flight.insert(object_id.to_owned(), (now, generation));
        st.last_fetch.insert(object_id.to_owned(), now);
        Ok(generation)
    }

    /// Ends the grant of one generation only: a grant that was reclaimed after
    /// [`MAX_LEASE`] and replaced by a newer one is not ended by the old guard.
    pub fn finish_generation(
        &mut self,
        connection: &ConnectionId,
        object_id: &str,
        generation: u64,
    ) {
        if let Some(st) = self.connections.get_mut(connection)
            && st
                .in_flight
                .get(object_id)
                .is_some_and(|(_, g)| *g == generation)
        {
            st.in_flight.remove(object_id);
        }
    }

    /// Ends a granted fetch (success or failure); the 5 minute wait still applies.
    pub fn finish(&mut self, connection: &ConnectionId, object_id: &str) {
        if let Some(st) = self.connections.get_mut(connection) {
            st.in_flight.remove(object_id);
        }
    }
}

/// A [`FetchLimiter`] that can be shared, and that hands out leases.
#[derive(Clone)]
pub struct FetchGate {
    inner: Arc<Mutex<FetchLimiter>>,
}

impl FetchGate {
    /// A gate with `per_minute` fetches per connection (clamped to 1 to 120).
    #[must_use]
    pub fn new(per_minute: u32) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FetchLimiter::new(per_minute))),
        }
    }

    /// Asks to fetch `object_id` now. The grant ends when the lease is dropped.
    ///
    /// # Errors
    ///
    /// [`FetchDenied`]; nothing is recorded then.
    pub fn lease(
        &self,
        connection: &ConnectionId,
        object_id: &str,
        now: Duration,
    ) -> Result<FetchLease, FetchDenied> {
        let generation = lock(&self.inner).try_acquire_generation(connection, object_id, now)?;
        Ok(FetchLease {
            gate: Arc::clone(&self.inner),
            connection: connection.clone(),
            object_id: object_id.to_owned(),
            generation,
        })
    }

    /// The counters.
    #[must_use]
    pub fn counters(&self) -> FetchCounters {
        lock(&self.inner).counters()
    }
}

fn lock(m: &Mutex<FetchLimiter>) -> std::sync::MutexGuard<'_, FetchLimiter> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One granted fetch. Dropping it (the fetch finished, failed, was cancelled or panicked)
/// ends the grant; the 5 minute wait for the object still applies.
pub struct FetchLease {
    gate: Arc<Mutex<FetchLimiter>>,
    connection: ConnectionId,
    object_id: String,
    generation: u64,
}

impl std::fmt::Debug for FetchLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FetchLease")
    }
}

impl Drop for FetchLease {
    fn drop(&mut self) {
        lock(&self.gate).finish_generation(&self.connection, &self.object_id, self.generation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c() -> ConnectionId {
        ConnectionId::parse("woo").unwrap()
    }
    const fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn trigger_fetch_rate_limited() {
        let mut l = FetchLimiter::new(30);
        for i in 0..30 {
            l.try_acquire(&c(), &format!("o{i}"), s(0)).unwrap();
        }
        let e = l.try_acquire(&c(), "o99", s(10)).unwrap_err();
        assert_eq!(e, FetchDenied::RateLimited { retry_after: s(50) });
        assert_eq!(l.counters().fetch_rate_limited, 1);
        // The next window opens.
        l.try_acquire(&c(), "o99", s(60)).unwrap();
    }

    #[test]
    fn trigger_fetch_one_in_flight_and_cooldown() {
        let mut l = FetchLimiter::new(30);
        l.try_acquire(&c(), "o1", s(0)).unwrap();
        assert_eq!(l.try_acquire(&c(), "o1", s(1)), Err(FetchDenied::InFlight));
        l.finish(&c(), "o1");
        assert!(matches!(
            l.try_acquire(&c(), "o1", s(299)),
            Err(FetchDenied::Cooldown { .. })
        ));
        l.try_acquire(&c(), "o1", s(300)).unwrap();
    }

    #[test]
    fn spoofed_flood_bounded_fetches() {
        let mut l = FetchLimiter::new(30);
        let granted = (0..10_000)
            .filter(|i| l.try_acquire(&c(), &format!("spoof{i}"), s(5)).is_ok())
            .count();
        assert_eq!(granted, 30);
    }

    #[test]
    fn refusals_do_not_use_budget_and_other_connections_are_independent() {
        let mut l = FetchLimiter::new(2);
        l.try_acquire(&c(), "a", s(0)).unwrap();
        for _ in 0..100 {
            assert!(l.try_acquire(&c(), "a", s(1)).is_err());
        }
        l.try_acquire(&c(), "b", s(1)).unwrap();
        l.try_acquire(&ConnectionId::parse("other").unwrap(), "a", s(1))
            .unwrap();
    }

    #[test]
    fn bad_ids_and_range() {
        let mut l = FetchLimiter::new(0);
        assert_eq!(
            l.try_acquire(&c(), "", s(0)),
            Err(FetchDenied::InvalidObject)
        );
        assert_eq!(
            l.try_acquire(&c(), "a b", s(0)),
            Err(FetchDenied::InvalidObject)
        );
        assert_eq!(
            l.try_acquire(&c(), &"x".repeat(257), s(0)),
            Err(FetchDenied::InvalidObject)
        );
        // 0 is clamped to 1 per minute.
        l.try_acquire(&c(), "a", s(0)).unwrap();
        assert!(l.try_acquire(&c(), "b", s(0)).is_err());
    }

    #[test]
    fn stale_grants_are_reclaimed_after_the_lease_limit() {
        let mut l = FetchLimiter::new(30);
        l.try_acquire(&c(), "stuck", s(0)).unwrap();
        // Never finished: in flight, then (after the cooldown too) reclaimed.
        assert_eq!(
            l.try_acquire(&c(), "stuck", s(60)),
            Err(FetchDenied::InFlight)
        );
        l.try_acquire(&c(), "stuck", MAX_LEASE).unwrap();
    }

    #[test]
    fn lease_ends_the_grant_on_drop_and_on_cancel() {
        let g = FetchGate::new(30);
        let lease = g.lease(&c(), "o1", s(0)).unwrap();
        assert_eq!(
            g.lease(&c(), "o1", s(1)).unwrap_err(),
            FetchDenied::InFlight
        );
        drop(lease);
        // No longer in flight; the 5 minute wait applies.
        assert!(matches!(
            g.lease(&c(), "o1", s(2)),
            Err(FetchDenied::Cooldown { .. })
        ));
        // A fetch future that is dropped before it finishes releases its slot.
        let g2 = g.clone();
        let fut = async move {
            let _lease = g2.lease(&c(), "o2", s(0)).unwrap();
            std::future::pending::<()>().await;
        };
        let mut fut = Box::pin(fut);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        assert!(std::future::Future::poll(fut.as_mut(), &mut cx).is_pending());
        assert_eq!(
            g.lease(&c(), "o2", s(1)).unwrap_err(),
            FetchDenied::InFlight
        );
        drop(fut);
        assert!(matches!(
            g.lease(&c(), "o2", s(2)),
            Err(FetchDenied::Cooldown { .. })
        ));
    }

    #[test]
    fn a_reclaimed_lease_does_not_end_a_newer_one() {
        let g = FetchGate::new(30);
        let old = g.lease(&c(), "o", s(0)).unwrap();
        // Reclaimed after the lease limit (and past the 5 minute wait), then leased again.
        let newer = g.lease(&c(), "o", MAX_LEASE).unwrap();
        drop(old);
        assert_eq!(
            g.lease(&c(), "o", MAX_LEASE + s(1)).unwrap_err(),
            FetchDenied::InFlight,
            "the late drop of the old lease must not free the newer grant"
        );
        drop(newer);
        assert!(matches!(
            g.lease(&c(), "o", MAX_LEASE + s(2)),
            Err(FetchDenied::Cooldown { .. })
        ));
    }

    #[test]
    fn lease_released_when_the_fetch_panics() {
        let g = FetchGate::new(30);
        let g2 = g.clone();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _lease = g2.lease(&c(), "o3", s(0)).unwrap();
            panic!("fetch failed");
        }));
        assert!(r.is_err());
        assert!(matches!(
            g.lease(&c(), "o3", s(1)),
            Err(FetchDenied::Cooldown { .. })
        ));
    }

    #[test]
    fn connection_cap_fails_closed() {
        let mut l = FetchLimiter::new(30);
        for i in 0..MAX_CONNECTIONS {
            let id = ConnectionId::parse(&format!("c{i}")).unwrap();
            l.try_acquire(&id, "o", s(0)).unwrap();
        }
        let extra = ConnectionId::parse("one-more").unwrap();
        assert_eq!(
            l.try_acquire(&extra, "o", s(0)),
            Err(FetchDenied::TableFull)
        );
        // A known connection still works.
        let known = ConnectionId::parse("c0").unwrap();
        l.try_acquire(&known, "p", s(1)).unwrap();
    }

    #[test]
    fn per_minute_clamps_at_both_ends() {
        let mut l = FetchLimiter::new(1000);
        let granted = (0..200)
            .filter(|i| l.try_acquire(&c(), &format!("o{i}"), s(0)).is_ok())
            .count();
        assert_eq!(granted, 120);
    }
}
