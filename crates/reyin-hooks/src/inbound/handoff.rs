//! The hand-off of durable deliveries to the flow engine, and the retention sweep (HK-I7,
//! HK-I10).
//!
//! The listener has already answered 2xx when a delivery gets here. The [`HandOff`] reads the
//! rows in state `pending`, offers each one to the engine's [`TriggerSink`] and moves it on:
//!
//! * the engine took it (a run, a duplicate, a stale version): `pending` to `handed_off`, and
//!   the store drops the body (the engine copied the payload into the run context);
//! * every matching flow is disabled, or none matches: `dropped(disabled)` or
//!   `dropped(no_flow)`, so a later enable does not replay it silently;
//! * the engine is busy (`FlowError::Busy`, `Draining`, a store error, or any
//!   [`DeliveryOutcome::Busy`]): the row stays `pending` and is tried again after a backoff
//!   of 1 s doubling to 60 s. `Busy` is never an HTTP status;
//! * the engine is paused (`DeliveryOutcome::Paused`): nothing was claimed, so the row keeps its
//!   body and stays `pending` until the resume offers it again (the body retention and the
//!   per-connection share of the pending set bound the wait and the space);
//! * the connection is quarantined (`DeliveryOutcome::Quarantined`): `dropped(quarantined)`,
//!   body cleared, nothing prints (FL-65).
//!
//! A restart, or a crash between the engine's claim and the move to `handed_off`, re-feeds
//! the row with the same dedupe key; the engine's claim makes that a no-op, so the run exists
//! once (RR-12).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use reyin_flow::{
    Alias, Clock, DeliveryOutcome, EventSource, Timestamp, TriggerEvent, TriggerKind, TriggerSink,
};

use super::config::Retention;
use super::store::{DeliveryKind, DeliveryStore, DropReason, StoredDelivery};
use crate::types::ConnectionId;

/// The first wait after a refusal.
pub const BACKOFF_START: Duration = Duration::from_secs(1);
/// The longest wait.
pub const BACKOFF_CAP: Duration = Duration::from_secs(60);
/// How many pending rows one pass reads.
const BATCH: usize = 1024;

/// How long after the first sweep a `pending` row may still be shielded from expiry when no
/// hand-off pass has completed: a wiring that never feeds must not keep buyer data for ever.
pub const REFEED_GRACE: Duration = Duration::from_secs(15 * 60);

/// Holds back the expiry of `pending` rows until the hand-off has offered every one of them
/// once since the process started (HK-I10, MD-21).
///
/// Expiry counts from receipt, so after a long stop a row can be older than the retention the
/// moment the process starts. It must still get its re-feed before anything is expired:
/// [`HandOff::with_gate`] opens the gate when a pass ends with no connection blocked, and
/// [`sweep_gated`] drops no `pending` row while the gate is closed. The gate also opens by
/// itself [`REFEED_GRACE`] after the first sweep, so a host that never wires a hand-off still
/// loses its bodies on time. Clones share one gate.
#[derive(Clone, Debug, Default)]
pub struct RefeedGate {
    inner: Arc<GateInner>,
}

#[derive(Debug, Default)]
struct GateInner {
    open: AtomicBool,
    /// Monotonic milliseconds of the first sweep, plus one; zero means unset.
    first_sweep: AtomicU64,
}

impl RefeedGate {
    /// A closed gate.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens the gate: every pending row has been offered once.
    pub fn open(&self) {
        self.inner.open.store(true, Ordering::Release);
    }

    /// Whether the gate was opened by a completed hand-off pass (not by the grace).
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.inner.open.load(Ordering::Acquire)
    }

    /// Whether `pending` rows may be expired now: the gate is open, or [`REFEED_GRACE`] has
    /// passed since the first call.
    fn allows_expiry(&self, clock: &dyn Clock) -> bool {
        if self.is_open() {
            return true;
        }
        let now = u64::try_from(clock.monotonic().as_millis()).unwrap_or(u64::MAX - 1) + 1;
        let first = match self.inner.first_sweep.compare_exchange(
            0,
            now,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => now,
            Err(first) => first,
        };
        now.saturating_sub(first) >= u64::try_from(REFEED_GRACE.as_millis()).unwrap_or(u64::MAX)
    }
}

/// What one pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HandOffReport {
    /// Rows moved to `handed_off`.
    pub handed_off: u32,
    /// Rows dropped (no flow, disabled, bad payload).
    pub dropped: u32,
    /// Rows left `pending` because the engine was busy or a store call failed.
    pub deferred: u32,
}

type AliasFn = dyn Fn(&ConnectionId) -> Option<Alias> + Send + Sync;

/// Feeds `pending` rows to the engine.
pub struct HandOff {
    store: Arc<dyn DeliveryStore>,
    sink: Arc<dyn TriggerSink>,
    clock: Arc<dyn Clock>,
    alias: Box<AliasFn>,
    shaper: Option<Arc<crate::flow_glue::EventShaper>>,
    gate: Option<RefeedGate>,
}

impl std::fmt::Debug for HandOff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HandOff")
    }
}

impl HandOff {
    /// A hand-off. The alias of a connection in flow files is its id when that is a valid
    /// alias; use [`HandOff::with_alias`] to map names (the flow glue does this).
    #[must_use]
    pub fn new(
        store: Arc<dyn DeliveryStore>,
        sink: Arc<dyn TriggerSink>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            sink,
            clock,
            alias: Box::new(|c| Alias::parse(c.as_str())),
            shaper: None,
            gate: None,
        }
    }

    /// Opens `gate` once a pass has offered every pending row (see [`RefeedGate`]). Give the
    /// same gate to the listener ([`InboundListener::with_refeed_gate`](super::InboundListener::with_refeed_gate))
    /// so its sweep waits for the first re-feed after a restart.
    #[must_use]
    pub fn with_gate(mut self, gate: RefeedGate) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Replaces the mapping from a connection to its alias.
    #[must_use]
    pub fn with_alias(
        mut self,
        f: impl Fn(&ConnectionId) -> Option<Alias> + Send + Sync + 'static,
    ) -> Self {
        self.alias = Box::new(f);
        self
    }

    /// Shapes the events (field map, poll or webhook kind) and turns hint rows into marks on
    /// the pollers instead of events.
    #[must_use]
    pub fn with_shaper(mut self, shaper: Arc<crate::flow_glue::EventShaper>) -> Self {
        self.shaper = Some(shaper);
        self
    }

    /// One pass over the pending rows, oldest first. A connection that refuses (engine busy,
    /// store error) is skipped for the rest of the pass, so the order of arrival is kept per
    /// connection and one busy connection does not hold up the others.
    ///
    /// # Errors
    ///
    /// The store error of reading the pending rows.
    pub async fn run_once(&self) -> Result<HandOffReport, super::store::StoreError> {
        let mut report = HandOffReport::default();
        let mut blocked: std::collections::HashSet<ConnectionId> = std::collections::HashSet::new();
        let rows = self.store.pending(BATCH).await?;
        let complete = rows.len() < BATCH;
        let mut skipped = false;
        for row in rows {
            if blocked.contains(&row.delivery.connection) {
                skipped = true;
                continue;
            }
            if !self.feed(&row, &mut report).await {
                blocked.insert(row.delivery.connection.clone());
            }
        }
        // Every pending row was offered once: from now on the sweep may expire the rows that
        // stay pending past the retention.
        if complete
            && !skipped
            && let Some(gate) = &self.gate
        {
            gate.open();
        }
        Ok(report)
    }

    /// Returns false when this connection must wait (the engine is busy).
    async fn feed(&self, row: &StoredDelivery, report: &mut HandOffReport) -> bool {
        let d = &row.delivery;
        let Some(alias) = (self.alias)(&d.connection) else {
            return self
                .drop_row(row, DropReason::UnknownConnection, report)
                .await;
        };
        if d.kind == DeliveryKind::Hint
            && let Some(shaper) = &self.shaper
        {
            // A hint is only a signal (MD-20): it marks the pollers of the connection and
            // never becomes an event.
            shaper.hints().notify(&d.connection);
            return self.hand_off_row(row, report).await;
        }
        let payload = match (&d.kind, &d.body) {
            (DeliveryKind::Hint, _) => serde_json::json!({}),
            (_, Some(b)) => match serde_json::from_slice(b) {
                Ok(v) => v,
                Err(_) => return self.drop_row(row, DropReason::BadPayload, report).await,
            },
            (_, None) => return self.drop_row(row, DropReason::BadPayload, report).await,
        };
        let ms = d
            .received_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |x| i64::try_from(x.as_millis()).unwrap_or(i64::MAX));
        let (kind, payload) = match &self.shaper {
            Some(shaper) => match shaper.shape(&d.connection, &d.topic, payload) {
                Some(shaped) => shaped,
                None => return self.drop_row(row, DropReason::BadPayload, report).await,
            },
            None => (TriggerKind::Webhook, payload),
        };
        let mut event = TriggerEvent::new(
            EventSource::Connection(alias),
            kind,
            payload,
            Timestamp::from_millis(ms),
        )
        .with_topic(d.topic.as_str())
        .with_dedupe_key(&d.dedupe_key);
        event.untrusted_values = true;
        if event.check().is_err() {
            return self.drop_row(row, DropReason::BadPayload, report).await;
        }
        match self.sink.deliver(event).await {
            Err(_) => {
                report.deferred += 1;
                false
            }
            Ok(outcomes) => {
                // Busy and Paused mean the engine claimed nothing for that flow: the row keeps
                // its body and stays `pending`; the next pass after the resume offers it again
                // and the retention bounds the wait (HK-I10). Handing it off here would clear
                // the body of an order no run holds.
                if outcomes
                    .iter()
                    .any(|o| matches!(o.outcome, DeliveryOutcome::Busy | DeliveryOutcome::Paused))
                {
                    report.deferred += 1;
                    return false;
                }
                // A quarantined connection still verifies and records its deliveries, but the
                // row is dropped as quarantined with the body cleared (FL-65): holding it
                // would let one quarantined connection fill the shared pending set and make
                // every other connection answer 503 (P-M1). Nothing is claimed and nothing
                // prints; the platform's own retry or the reconcile poll recovers an order.
                if outcomes
                    .iter()
                    .any(|o| o.outcome == DeliveryOutcome::Quarantined)
                {
                    return self.drop_row(row, DropReason::Quarantined, report).await;
                }
                if outcomes.is_empty() {
                    return self.drop_row(row, DropReason::NoFlow, report).await;
                }
                if outcomes
                    .iter()
                    .all(|o| o.outcome == DeliveryOutcome::Disabled)
                {
                    return self.drop_row(row, DropReason::Disabled, report).await;
                }
                self.hand_off_row(row, report).await
            }
        }
    }

    /// Moves the row to `handed_off`, which clears its body. This happens only after the
    /// engine answered for **every** matching flow without `Busy`, so a flow that was refused
    /// still finds the body on the next pass. An error leaves the row `pending`; the next pass
    /// offers the same key again and the engine answers `Duplicate` for the flows that claimed.
    async fn hand_off_row(&self, row: &StoredDelivery, report: &mut HandOffReport) -> bool {
        match self.store.mark_handed_off(row.row).await {
            Ok(()) => {
                report.handed_off += 1;
                true
            }
            Err(_) => {
                report.deferred += 1;
                false
            }
        }
    }

    async fn drop_row(
        &self,
        row: &StoredDelivery,
        reason: DropReason,
        report: &mut HandOffReport,
    ) -> bool {
        if self.store.mark_dropped(row.row, reason).await.is_ok() {
            report.dropped += 1;
            true
        } else {
            report.deferred += 1;
            false
        }
    }

    /// Runs passes until `shutdown` completes. A refusal waits 1 s, doubling to 60 s; a pass
    /// that moved something, or found nothing, waits `idle`.
    pub async fn run(&self, idle: Duration, shutdown: impl std::future::Future<Output = ()>) {
        let mut shutdown = std::pin::pin!(shutdown);
        let mut backoff = BACKOFF_START;
        loop {
            let wait = match self.run_once().await {
                Ok(r) if r.deferred == 0 => {
                    backoff = BACKOFF_START;
                    idle
                }
                _ => {
                    let w = backoff;
                    backoff = (backoff * 2).min(BACKOFF_CAP);
                    w
                }
            };
            tokio::select! {
                biased;
                () = &mut shutdown => return,
                () = self.clock.sleep(wait) => {}
            }
        }
    }
}

/// One retention sweep (HK-I10, WH-10): bodies of rows that left `pending` and are older than
/// the body retention go; a row still `pending` after that time is dropped as expired (its
/// body goes with it; the sender's own retry or the reconcile poll recovers the order); rows
/// older than the dedupe TTL go with their keys. `pending` rows younger than the retention are
/// never touched.
pub async fn sweep(store: &dyn DeliveryStore, clock: &dyn Clock, retention: &Retention) {
    let gate = RefeedGate::new();
    gate.open();
    sweep_gated(store, clock, retention, &gate).await;
}

/// [`sweep`] with a [`RefeedGate`]: while the gate is closed no `pending` row is expired, so
/// a restart re-feeds before it drops anything. Everything else is as in [`sweep`].
pub async fn sweep_gated(
    store: &dyn DeliveryStore,
    clock: &dyn Clock,
    retention: &Retention,
    gate: &RefeedGate,
) {
    let expire = gate.allows_expiry(clock);
    let ms = u64::try_from(clock.now().as_millis()).unwrap_or(0);
    let now = SystemTime::UNIX_EPOCH + Duration::from_millis(ms);
    if let Some(t) = now.checked_sub(retention.body_retention) {
        // No body outlives the retention limit: rows that left `pending` lose it, and a row
        // that never left `pending` is dropped as expired (HK-I10).
        let _ = store.purge_bodies(t).await;
        if expire {
            let _ = store.expire_pending(t).await;
        }
    }
    if let Some(t) = now.checked_sub(retention.dedupe_ttl) {
        let _ = store.purge_before(t).await;
    }
}
