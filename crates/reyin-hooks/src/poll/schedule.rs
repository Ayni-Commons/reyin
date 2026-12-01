//! When a poll runs: the configuration ranges (HK-P1, HK-P7, HK-P8), the coalescing of hints
//! (HK-E24) and the handle a hint uses.
//!
//! A hint carries **nothing**: [`HintHandle::mark`] takes no argument, so no part of a hint body
//! can reach a fetch or a flow (HK-E25). It only sets a dirty flag; the poller makes at most one
//! fetch per coalescing interval however many hints arrive, and the independent floor timer is
//! never moved by a hint (HK-P8).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;

use super::error::PollConfigError;
use crate::types::{ConnectionId, Topic, TriggerName};

/// Default poll interval of a polling trigger.
pub const DEFAULT_POLL_SECS: u32 = 900;
/// Default floor of a connection that accepts hints.
pub const DEFAULT_FLOOR_SECS: u32 = 300;
/// Default coalescing interval of hints.
pub const DEFAULT_COALESCE_SECS: u32 = 15;
/// Allowed poll interval and floor, in seconds.
pub const POLL_SECS: std::ops::RangeInclusive<u32> = 60..=86_400;
/// Allowed `reconcile_secs`.
pub const RECONCILE_SECS: std::ops::RangeInclusive<u32> = 300..=86_400;
/// Allowed coalescing interval, in seconds.
pub const COALESCE_SECS: std::ops::RangeInclusive<u32> = 5..=300;
/// The most hint handles a router keeps.
pub const MAX_HINT_HANDLES: usize = 1024;

/// Which kind of poll a configuration describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PollRole {
    /// A polling trigger (`every_secs`).
    Trigger,
    /// The reconcile poll of a webhook trigger (`reconcile_secs`).
    Reconcile,
    /// The floor of a connection that accepts hints.
    HintFloor,
}

/// The configuration of one poller.
#[derive(Clone, Debug)]
pub struct PollConfig {
    pub(crate) connection: ConnectionId,
    pub(crate) trigger: TriggerName,
    pub(crate) topic: Topic,
    pub(crate) role: PollRole,
    pub(crate) period: Duration,
    pub(crate) coalesce: Option<Duration>,
    pub(crate) overlap: Duration,
    pub(crate) max_pages: u32,
    pub(crate) max_items: u32,
    pub(crate) page_size: u32,
    pub(crate) dedupe_ttl: Duration,
    pub(crate) max_pending: u64,
    pub(crate) initial_lookback: Duration,
}

fn base(
    connection: ConnectionId,
    trigger: TriggerName,
    topic: Topic,
    role: PollRole,
    secs: u32,
) -> PollConfig {
    PollConfig {
        connection,
        trigger,
        topic,
        role,
        period: Duration::from_secs(u64::from(secs)),
        coalesce: None,
        overlap: Duration::from_secs(300),
        max_pages: 20,
        max_items: 5000,
        page_size: 50,
        dedupe_ttl: Duration::from_secs(7 * 24 * 3600),
        max_pending: 10_000,
        initial_lookback: Duration::ZERO,
    }
}

impl PollConfig {
    /// A polling trigger every `every_secs` (60 to 86,400). `topic` is the resource the flow
    /// names.
    ///
    /// # Errors
    ///
    /// [`PollConfigError::Interval`].
    pub fn poll(
        connection: ConnectionId,
        trigger: TriggerName,
        topic: Topic,
        every_secs: u32,
    ) -> Result<Self, PollConfigError> {
        if !POLL_SECS.contains(&every_secs) {
            return Err(PollConfigError::Interval);
        }
        Ok(base(
            connection,
            trigger,
            topic,
            PollRole::Trigger,
            every_secs,
        ))
    }

    /// The reconcile poll of a webhook trigger every `reconcile_secs` (300 to 86,400); `topic`
    /// is the webhook topic of the flow, so a polled item reaches the same flow as a delivery.
    ///
    /// # Errors
    ///
    /// [`PollConfigError::Reconcile`].
    pub fn reconcile(
        connection: ConnectionId,
        trigger: TriggerName,
        topic: Topic,
        reconcile_secs: u32,
    ) -> Result<Self, PollConfigError> {
        if !RECONCILE_SECS.contains(&reconcile_secs) {
            return Err(PollConfigError::Reconcile);
        }
        Ok(base(
            connection,
            trigger,
            topic,
            PollRole::Reconcile,
            reconcile_secs,
        ))
    }

    /// The poll of a connection that accepts hints: a floor every `floor_secs` (60 to 86,400)
    /// whatever the hints do, and at most one fetch per `coalesce_secs` (5 to 300) after hints.
    ///
    /// # Errors
    ///
    /// [`PollConfigError::Floor`], [`PollConfigError::Coalesce`].
    pub fn hint_floor(
        connection: ConnectionId,
        trigger: TriggerName,
        topic: Topic,
        floor_secs: u32,
        coalesce_secs: u32,
    ) -> Result<Self, PollConfigError> {
        if !POLL_SECS.contains(&floor_secs) {
            return Err(PollConfigError::Floor);
        }
        if !COALESCE_SECS.contains(&coalesce_secs) {
            return Err(PollConfigError::Coalesce);
        }
        let mut c = base(connection, trigger, topic, PollRole::HintFloor, floor_secs);
        c.coalesce = Some(Duration::from_secs(u64::from(coalesce_secs)));
        Ok(c)
    }

    /// The overlap window (at most 24 hours; default 5 minutes).
    ///
    /// # Errors
    ///
    /// [`PollConfigError::Limit`].
    pub fn with_overlap(mut self, overlap: Duration) -> Result<Self, PollConfigError> {
        if overlap > Duration::from_secs(86_400) {
            return Err(PollConfigError::Limit);
        }
        self.overlap = overlap;
        Ok(self)
    }

    /// The caps of one run: pages 1 to 100 (default 20), items 1 to 20,000 (default 5000).
    ///
    /// # Errors
    ///
    /// [`PollConfigError::Limit`].
    pub fn with_caps(mut self, max_pages: u32, max_items: u32) -> Result<Self, PollConfigError> {
        if !(1..=100).contains(&max_pages) || !(1..=20_000).contains(&max_items) {
            return Err(PollConfigError::Limit);
        }
        self.max_pages = max_pages;
        self.max_items = max_items;
        Ok(self)
    }

    /// The page size asked for (the source clamps it to the preset's maximum).
    #[must_use]
    pub fn with_page_size(mut self, n: u32) -> Self {
        self.page_size = n.clamp(1, 1000);
        self
    }

    /// How far back the first run starts when there is no cursor (at most 7 days; default none:
    /// the first run starts now).
    ///
    /// # Errors
    ///
    /// [`PollConfigError::Limit`].
    pub fn with_initial_lookback(mut self, d: Duration) -> Result<Self, PollConfigError> {
        if d > Duration::from_secs(7 * 24 * 3600) {
            return Err(PollConfigError::Limit);
        }
        self.initial_lookback = d;
        Ok(self)
    }

    /// The dedupe lifetime and the pending ceiling passed to the delivery store.
    #[must_use]
    pub fn with_store_limits(mut self, dedupe_ttl: Duration, max_pending: u64) -> Self {
        self.dedupe_ttl = dedupe_ttl;
        self.max_pending = max_pending.max(1);
        self
    }

    /// The period (interval, reconcile or floor).
    #[must_use]
    pub const fn period(&self) -> Duration {
        self.period
    }

    /// The role.
    #[must_use]
    pub const fn role(&self) -> PollRole {
        self.role
    }

    /// The connection.
    #[must_use]
    pub const fn connection(&self) -> &ConnectionId {
        &self.connection
    }
}

/// The share of the period added at random to a wait: up to 10 percent (HK-P1).
pub trait Jitter: Send + Sync {
    /// A value from 0 to 100, in permille of the period.
    fn permille(&self) -> u32;
}

/// Jitter from the operating system's random source.
#[derive(Clone, Copy, Debug, Default)]
pub struct RandomJitter;

impl Jitter for RandomJitter {
    fn permille(&self) -> u32 {
        let mut b = [0u8; 2];
        if getrandom::fill(&mut b).is_err() {
            return 0;
        }
        u32::from(u16::from_le_bytes(b)) % 101
    }
}

/// The wait of a period with jitter applied (never more than 10 percent longer).
#[must_use]
pub fn with_jitter(period: Duration, j: &dyn Jitter) -> Duration {
    let p = u128::from(j.permille().min(100));
    let extra = period.as_millis() * p / 1000;
    period + Duration::from_millis(u64::try_from(extra).unwrap_or(0))
}

/// The coalescing rule of hints (HK-E24), pure and driven by an injected monotonic time.
#[derive(Clone, Debug)]
pub struct Coalescer {
    interval: Duration,
    last_fetch: Option<Duration>,
}

impl Coalescer {
    /// A coalescer with `interval_secs` clamped to 5 to 300.
    #[must_use]
    pub fn new(interval_secs: u32) -> Self {
        Self {
            interval: Duration::from_secs(u64::from(
                interval_secs.clamp(*COALESCE_SECS.start(), *COALESCE_SECS.end()),
            )),
            last_fetch: None,
        }
    }

    /// How long until a dirty connection may fetch; `Duration::ZERO` when it may now.
    #[must_use]
    pub fn wait(&self, now: Duration) -> Duration {
        self.last_fetch.map_or(Duration::ZERO, |t| {
            self.interval.saturating_sub(now.saturating_sub(t))
        })
    }

    /// Records a fetch at `now` (a hint fetch or a floor fetch: either way the interval starts).
    pub fn fetched(&mut self, now: Duration) {
        self.last_fetch = Some(now);
    }
}

#[derive(Default)]
struct HintState {
    dirty: AtomicBool,
    notify: Notify,
}

/// The side of a poller a hint touches. Cloning shares the flag.
#[derive(Clone, Default)]
pub struct HintHandle {
    state: Arc<HintState>,
}

impl std::fmt::Debug for HintHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HintHandle")
    }
}

impl HintHandle {
    /// A new handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the connection dirty. Takes no data on purpose (HK-E25, HK-S12).
    pub fn mark(&self) {
        self.state.dirty.store(true, Ordering::SeqCst);
        self.state.notify.notify_one();
    }

    /// Whether a hint is waiting.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.state.dirty.load(Ordering::SeqCst)
    }

    pub(crate) fn take(&self) -> bool {
        self.state.dirty.swap(false, Ordering::SeqCst)
    }

    pub(crate) async fn wait_for_hint(&self) {
        self.state.notify.notified().await;
    }
}

/// Routes the hints of a connection to the handles of its pollers. Bounded.
#[derive(Default)]
pub struct HintRouter {
    handles: Mutex<HashMap<ConnectionId, Vec<HintHandle>>>,
}

impl std::fmt::Debug for HintRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HintRouter")
    }
}

impl HintRouter {
    /// An empty router.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a handle for `connection`.
    ///
    /// # Errors
    ///
    /// [`PollConfigError::TooMany`] past 1024 handles.
    pub fn register(
        &self,
        connection: &ConnectionId,
        handle: HintHandle,
    ) -> Result<(), PollConfigError> {
        let mut m = self.handles.lock().unwrap_or_else(PoisonError::into_inner);
        if m.values().map(Vec::len).sum::<usize>() >= MAX_HINT_HANDLES {
            return Err(PollConfigError::TooMany);
        }
        m.entry(connection.clone()).or_default().push(handle);
        Ok(())
    }

    /// A hint for `connection`: marks every handle of it. Returns how many were marked; a
    /// connection without a poller marks none (the hint is then only logged by the host).
    pub fn notify(&self, connection: &ConnectionId) -> usize {
        let m = self.handles.lock().unwrap_or_else(PoisonError::into_inner);
        m.get(connection).map_or(0, |v| {
            for h in v {
                h.mark();
            }
            v.len()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> (ConnectionId, TriggerName, Topic) {
        (
            ConnectionId::parse("shop").unwrap(),
            TriggerName::parse("orders").unwrap(),
            Topic::parse("orders/paid").unwrap(),
        )
    }

    #[test]
    fn interval_ranges() {
        let (c, t, p) = ids();
        for ok in [60, 900, 86_400] {
            assert!(PollConfig::poll(c.clone(), t.clone(), p.clone(), ok).is_ok());
        }
        for bad in [0, 59, 86_401] {
            assert_eq!(
                PollConfig::poll(c.clone(), t.clone(), p.clone(), bad).unwrap_err(),
                PollConfigError::Interval
            );
        }
        for ok in [300, 86_400] {
            assert!(PollConfig::reconcile(c.clone(), t.clone(), p.clone(), ok).is_ok());
        }
        for bad in [0, 299, 86_401] {
            assert_eq!(
                PollConfig::reconcile(c.clone(), t.clone(), p.clone(), bad).unwrap_err(),
                PollConfigError::Reconcile
            );
        }
        assert!(PollConfig::hint_floor(c.clone(), t.clone(), p.clone(), 60, 5).is_ok());
        assert_eq!(
            PollConfig::hint_floor(c.clone(), t.clone(), p.clone(), 59, 15).unwrap_err(),
            PollConfigError::Floor
        );
        assert_eq!(
            PollConfig::hint_floor(c.clone(), t.clone(), p.clone(), 300, 4).unwrap_err(),
            PollConfigError::Coalesce
        );
        assert_eq!(
            PollConfig::hint_floor(c, t, p, 300, 301).unwrap_err(),
            PollConfigError::Coalesce
        );
    }

    struct Fixed(u32);
    impl Jitter for Fixed {
        fn permille(&self) -> u32 {
            self.0
        }
    }

    #[test]
    fn jitter_is_at_most_ten_percent() {
        let p = Duration::from_secs(1000);
        assert_eq!(with_jitter(p, &Fixed(0)), p);
        assert_eq!(with_jitter(p, &Fixed(100)), Duration::from_secs(1100));
        assert_eq!(with_jitter(p, &Fixed(5000)), Duration::from_secs(1100));
        for _ in 0..200 {
            let w = with_jitter(p, &RandomJitter);
            assert!(w >= p && w <= Duration::from_secs(1100));
        }
    }

    #[test]
    fn coalescer_waits_one_interval() {
        let mut c = Coalescer::new(15);
        assert_eq!(c.wait(Duration::from_secs(3)), Duration::ZERO);
        c.fetched(Duration::from_secs(10));
        assert_eq!(c.wait(Duration::from_secs(12)), Duration::from_secs(13));
        assert_eq!(c.wait(Duration::from_secs(25)), Duration::ZERO);
        assert_eq!(Coalescer::new(1).wait(Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn router_is_bounded() {
        let r = HintRouter::new();
        let c = ConnectionId::parse("shop").unwrap();
        for _ in 0..MAX_HINT_HANDLES {
            r.register(&c, HintHandle::new()).unwrap();
        }
        assert_eq!(
            r.register(&c, HintHandle::new()),
            Err(PollConfigError::TooMany)
        );
        assert_eq!(r.notify(&c), MAX_HINT_HANDLES);
        assert_eq!(r.notify(&ConnectionId::parse("other").unwrap()), 0);
    }
}
