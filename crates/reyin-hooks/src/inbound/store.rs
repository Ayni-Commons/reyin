//! The delivery store: the trait the listener writes through, and the in-memory reference
//! store (HK-I7, HK-I10, HK-S12, WH-10, WH-11).
//!
//! The listener answers 2xx only after [`DeliveryStore::accept`] returned: the dedupe key and
//! the row in state `pending` are written in one step. The SQLite store of the facade
//! implements the same trait and must pass the contract suite in
//! [`crate::testkit`].

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use reyin_flow::BoxFuture;

use crate::types::{ConnectionId, Topic};

/// The most headers a row keeps.
pub const MAX_ROW_HEADERS: usize = 16;
/// The longest dedupe key.
pub const MAX_KEY_BYTES: usize = 512;

/// Why a delivery left the queue without a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DropReason {
    /// Every matching flow is disabled (`dropped_disabled`).
    Disabled,
    /// No flow matches the connection and topic.
    NoFlow,
    /// The body is not a usable payload.
    BadPayload,
    /// The connection has no flow alias.
    UnknownConnection,
    /// Dropped by an operator.
    Operator,
    /// The connection is quarantined (FL-65): the delivery is recorded as quarantined, its
    /// body is cleared and nothing prints. Holding it would let one quarantined connection fill
    /// the shared pending set.
    Quarantined,
    /// Still `pending` when the body retention ran out (HK-I10): the body is gone, so the row
    /// cannot be fed any more.
    Expired,
}

/// The state of a delivery (HK-I7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DeliveryState {
    /// Durable, not yet handed to the engine. Keeps its body.
    Pending,
    /// Handed to the engine in the transaction of `begin_run_claiming`. The body is gone.
    HandedOff,
    /// The run is finished.
    Done,
    /// Left the queue without a run.
    Dropped(DropReason),
}

/// What kind of delivery this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeliveryKind {
    /// A signed delivery: the body stays until hand-off.
    Signed,
    /// A hint (WH-18): the body was discarded before the row was written (HK-S12).
    Hint,
}

/// One delivery. `Debug` prints sizes and flags only: the body is buyer data.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct InboundDelivery {
    /// The id the reply carries (`dlv_` and 32 hex characters).
    pub delivery_id: String,
    /// The connection.
    pub connection: ConnectionId,
    /// The topic.
    pub topic: Topic,
    /// The id header of the sender, logged and never keyed unless it is signed (HK-I11).
    pub upstream_id: Option<String>,
    /// The dedupe key (HK-I11), namespaced by connection.
    pub dedupe_key: String,
    /// When the listener received it.
    pub received_at: SystemTime,
    /// The allow-listed headers (signature and credential headers removed).
    pub headers: Vec<(String, String)>,
    /// The raw body; `None` for a hint and after retention (HK-I10, HK-S12).
    pub body: Option<Bytes>,
    /// SHA-256 of the body as received.
    pub body_sha256: [u8; 32],
    /// The state. A new delivery is `Pending`.
    pub state: DeliveryState,
    /// The source address, when it is knowable (HK-I8).
    pub source: Option<IpAddr>,
    /// Signed or hint.
    pub kind: DeliveryKind,
}

impl fmt::Debug for InboundDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InboundDelivery")
            .field("connection", &self.connection)
            .field("state", &self.state)
            .field("kind", &self.kind)
            .field("body_len", &self.body.as_ref().map(Bytes::len))
            .field("headers", &self.headers.len())
            .finish_non_exhaustive()
    }
}

impl InboundDelivery {
    /// A pending delivery.
    #[must_use]
    pub fn pending(
        delivery_id: String,
        connection: ConnectionId,
        topic: Topic,
        dedupe_key: String,
        received_at: SystemTime,
        body: Option<Bytes>,
        body_sha256: [u8; 32],
    ) -> Self {
        Self {
            delivery_id,
            connection,
            topic,
            upstream_id: None,
            dedupe_key,
            received_at,
            headers: Vec::new(),
            body,
            body_sha256,
            state: DeliveryState::Pending,
            source: None,
            kind: DeliveryKind::Signed,
        }
    }

    fn check(&self) -> Result<(), StoreError> {
        if self.state != DeliveryState::Pending {
            return Err(StoreError::Invalid("state"));
        }
        if self.dedupe_key.is_empty() || self.dedupe_key.len() > MAX_KEY_BYTES {
            return Err(StoreError::Invalid("dedupe key"));
        }
        if self.delivery_id.is_empty() || self.delivery_id.len() > 64 {
            return Err(StoreError::Invalid("delivery id"));
        }
        if self.headers.len() > MAX_ROW_HEADERS {
            return Err(StoreError::Invalid("headers"));
        }
        Ok(())
    }
}

/// A stored delivery and its row number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredDelivery {
    /// The row, increasing in the order of acceptance.
    pub row: u64,
    /// The delivery as stored.
    pub delivery: InboundDelivery,
}

/// The most rows one page of a listing holds. A store returns one row more than this at most,
/// so a caller can tell whether another page follows.
pub const MAX_LIST_ROWS: usize = 100;

/// What [`DeliveryStore::list`] selects: one connection's deliveries, newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeliveryFilter {
    /// The connection.
    pub connection: ConnectionId,
    /// Only this topic.
    pub topic: Option<Topic>,
    /// Only these states (empty: every state).
    pub states: Vec<DeliveryState>,
    /// Only rows with a number below this one (the cursor of the previous page).
    pub below_row: Option<u64>,
    /// The most rows wanted; the store caps it at [`MAX_LIST_ROWS`] plus one.
    pub limit: usize,
}

impl DeliveryFilter {
    /// Every delivery of `connection`, one page.
    #[must_use]
    pub fn new(connection: ConnectionId) -> Self {
        Self {
            connection,
            topic: None,
            states: Vec::new(),
            below_row: None,
            limit: MAX_LIST_ROWS,
        }
    }

    /// Only this topic.
    #[must_use]
    pub fn topic(mut self, topic: Topic) -> Self {
        self.topic = Some(topic);
        self
    }

    /// Only these states.
    #[must_use]
    pub fn states(mut self, states: Vec<DeliveryState>) -> Self {
        self.states = states;
        self
    }

    /// Only rows below `row`.
    #[must_use]
    pub fn below(mut self, row: u64) -> Self {
        self.below_row = Some(row);
        self
    }

    /// At most `n` rows (capped at [`MAX_LIST_ROWS`] plus one by the store).
    #[must_use]
    pub fn limit(mut self, n: usize) -> Self {
        self.limit = n;
        self
    }

    /// The limit a store applies.
    #[must_use]
    pub fn effective_limit(&self) -> usize {
        self.limit.min(MAX_LIST_ROWS + 1)
    }

    /// Whether `d` passes the topic and state filters.
    #[must_use]
    pub fn matches(&self, d: &InboundDelivery) -> bool {
        d.connection == self.connection
            && self.topic.as_ref().is_none_or(|t| *t == d.topic)
            && (self.states.is_empty() || self.states.contains(&d.state))
    }
}

/// One row of a listing: metadata only. It carries **no body and no header** (the type has
/// no field for them), so a listing cannot leak buyer data.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeliverySummary {
    /// The row number (the cursor).
    pub row: u64,
    /// The delivery id.
    pub delivery_id: String,
    /// The topic.
    pub topic: Topic,
    /// When the listener received it.
    pub received_at: SystemTime,
    /// The state.
    pub state: DeliveryState,
    /// Bytes of body still held (0 when it is gone).
    pub body_bytes: u64,
    /// SHA-256 of the body as received.
    pub body_sha256: [u8; 32],
}

impl DeliverySummary {
    /// A summary from its parts (for a store that selects the columns without the row).
    #[must_use]
    pub fn new(
        row: u64,
        delivery_id: String,
        topic: Topic,
        received_at: SystemTime,
        state: DeliveryState,
        body_bytes: u64,
        body_sha256: [u8; 32],
    ) -> Self {
        Self {
            row,
            delivery_id,
            topic,
            received_at,
            state,
            body_bytes,
            body_sha256,
        }
    }

    /// The summary of a stored delivery.
    #[must_use]
    pub fn of(s: &StoredDelivery) -> Self {
        Self {
            row: s.row,
            delivery_id: s.delivery.delivery_id.clone(),
            topic: s.delivery.topic.clone(),
            received_at: s.delivery.received_at,
            state: s.delivery.state,
            body_bytes: s.delivery.body.as_ref().map_or(0, |b| b.len() as u64),
            body_sha256: s.delivery.body_sha256,
        }
    }
}

/// What [`DeliveryStore::purge_bodies_of`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Purged {
    /// Bodies set to NULL.
    pub bodies: u64,
    /// Of those rows, how many were still `pending` and became `dropped(operator)`: orders
    /// that will not run.
    pub dropped: u64,
}

impl Purged {
    /// A count.
    #[must_use]
    pub const fn new(bodies: u64, dropped: u64) -> Self {
        Self { bodies, dropped }
    }
}

/// What [`DeliveryStore::accept`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Accepted {
    /// A new row in state `pending`.
    New {
        /// The row.
        row: u64,
        /// The delivery id of the new row.
        delivery_id: String,
    },
    /// The key is already present (within the TTL): nothing was written. The id is the first
    /// delivery's (WH-12).
    Duplicate {
        /// The first row.
        row: u64,
        /// The first delivery's id.
        delivery_id: String,
    },
}

impl Accepted {
    /// The delivery id the reply carries.
    #[must_use]
    pub fn delivery_id(&self) -> &str {
        match self {
            Self::New { delivery_id, .. } | Self::Duplicate { delivery_id, .. } => delivery_id,
        }
    }
}

/// What the store needs to decide one accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcceptContext {
    /// The time of the accept.
    pub now: SystemTime,
    /// How long a key lives. A key older than this counts as absent (WH-10).
    pub dedupe_ttl: Duration,
    /// The most rows in state `pending`. At the ceiling a new key gets [`StoreError::Full`];
    /// a duplicate still gets its 200.
    pub max_pending: u64,
    /// The most rows of one connection in state `pending`. At it a new key of that
    /// connection gets [`StoreError::Full`] while the others are accepted: one held or
    /// flooding connection fills only its own share of the pending set. Use `max_pending`
    /// for no per-connection limit.
    pub max_pending_per_connection: u64,
}

/// Why a store call failed. Fixed sentences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// An argument is outside its limits.
    #[error("invalid argument: {0}")]
    Invalid(&'static str),
    /// The pending set is at its ceiling (no row was written).
    #[error("the pending set is full")]
    Full,
    /// No such row.
    #[error("not found")]
    NotFound,
    /// The call does not fit the state of the row.
    #[error("conflicts with the stored state")]
    Conflict,
    /// The store cannot answer now. Nothing was recorded.
    #[error("the store is temporarily unavailable")]
    Unavailable,
    /// The store does not implement this call (a default body).
    #[error("not supported by this store")]
    Unsupported,
}

/// The store of deliveries and dedupe keys.
///
/// Methods without a default body are the ones the listener cannot work without; the others
/// fail closed with [`StoreError::Unsupported`] until an implementation provides them (a
/// method added later always has a default body, RR-28). A store that passes the contract
/// suite implements all of them.
pub trait DeliveryStore: Send + Sync {
    /// Writes the dedupe key and the row in state `pending` in **one atomic step** (WH-11):
    ///
    /// 1. the key is present and younger than `ctx.dedupe_ttl`: [`Accepted::Duplicate`];
    ///    nothing changes;
    /// 2. the pending set is at `ctx.max_pending`: [`StoreError::Full`]; nothing changes;
    /// 3. otherwise the row is written and the key points at it ([`Accepted::New`]). A key
    ///    older than the TTL is replaced.
    ///
    /// Two concurrent calls with the same key: exactly one is `New`. On an error nothing is
    /// recorded, so the sender's retry is processed (DD-4).
    ///
    /// # Errors
    ///
    /// [`StoreError`].
    fn accept<'a>(
        &'a self,
        delivery: InboundDelivery,
        ctx: AcceptContext,
    ) -> BoxFuture<'a, Result<Accepted, StoreError>>;

    /// The rows in state `pending`, oldest first, at most `limit`, with their bodies. For the
    /// re-feed after a restart or a `Busy` (HK-I7).
    ///
    /// # Errors
    ///
    /// [`StoreError`].
    fn pending<'a>(
        &'a self,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<StoredDelivery>, StoreError>>;

    /// `pending` to `handed_off`, and the body becomes NULL (HK-I10). The host calls it once
    /// every matching flow has claimed the delivery (the claim itself does not touch the row).
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`], or [`StoreError::Conflict`] when the row is not `pending`.
    fn mark_handed_off<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<(), StoreError>>;

    /// `pending` or `handed_off` to `dropped`; the body becomes NULL.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`], or [`StoreError::Conflict`] from `done` or `dropped`.
    fn mark_dropped<'a>(
        &'a self,
        row: u64,
        reason: DropReason,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let _ = (row, reason);
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// `handed_off` to `done`.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`], or [`StoreError::Conflict`] from any other state.
    fn mark_done<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<(), StoreError>> {
        let _ = row;
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// One row, as stored (the body is `None` once it is gone).
    ///
    /// # Errors
    ///
    /// [`StoreError`].
    fn get<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<Option<StoredDelivery>, StoreError>> {
        let _ = row;
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// How many rows are `pending`.
    ///
    /// # Errors
    ///
    /// [`StoreError`].
    fn pending_count<'a>(&'a self) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// Sets the body to NULL of every row that is **not** `pending` and was received before
    /// `before` (HK-I10; the operator call is [`DeliveryStore::purge_bodies_of`]). A `pending` row keeps its body: it is still to be
    /// re-fed. Returns how many bodies went.
    ///
    /// # Errors
    ///
    /// [`StoreError`].
    fn purge_bodies<'a>(&'a self, before: SystemTime) -> BoxFuture<'a, Result<u64, StoreError>> {
        let _ = before;
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// The deliveries of one connection as metadata, newest first, at most
    /// [`DeliveryFilter::effective_limit`] rows, with no body and no header (`hooks.deliveries`).
    ///
    /// # Errors
    ///
    /// [`StoreError`].
    fn list<'a>(
        &'a self,
        filter: &'a DeliveryFilter,
    ) -> BoxFuture<'a, Result<Vec<DeliverySummary>, StoreError>> {
        let _ = filter;
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// The operator purge (`hooks.purge`): the body of **every** row of `connection` (all
    /// connections when `None`) received before `before` becomes NULL, whatever its state. A
    /// row still `pending` cannot be fed without its body, so it becomes `dropped(operator)`
    /// in the same step. No row and no dedupe key is deleted: a replay of a purged delivery
    /// is still `duplicate`. Returns how many bodies went and how many rows were dropped.
    ///
    /// # Errors
    ///
    /// [`StoreError`].
    fn purge_bodies_of<'a>(
        &'a self,
        connection: Option<&'a ConnectionId>,
        before: SystemTime,
    ) -> BoxFuture<'a, Result<Purged, StoreError>> {
        let _ = (connection, before);
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// A row that is still `pending` and was received before `before` becomes
    /// `dropped(expired)` and its body becomes NULL (HK-I10: no body outlives the retention
    /// limit, even one that was never handed off). Returns how many rows went.
    ///
    /// # Errors
    ///
    /// [`StoreError`].
    fn expire_pending<'a>(&'a self, before: SystemTime) -> BoxFuture<'a, Result<u64, StoreError>> {
        let _ = before;
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// Deletes the rows (and so the keys) that are **not** `pending` and were received before
    /// `before`: the dedupe TTL. A `pending` row is never deleted. Returns how many rows went.
    ///
    /// # Errors
    ///
    /// [`StoreError`].
    fn purge_before<'a>(&'a self, before: SystemTime) -> BoxFuture<'a, Result<u64, StoreError>> {
        let _ = before;
        Box::pin(async { Err(StoreError::Unsupported) })
    }
}

// ---------------------------------------------------------------------------------------
// The in-memory reference store
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct MemState {
    next_row: u64,
    rows: BTreeMap<u64, InboundDelivery>,
    keys: HashMap<String, u64>,
    pending: u64,
    /// Test seam: fail the next `accept` calls.
    fail_accepts: u32,
}

/// The storage behind [`MemoryStore`]; clones share it, so a "restart" is a new
/// [`MemoryStore`] over the same storage. It lives in memory: it does not survive the
/// process.
#[derive(Clone, Default)]
pub struct MemoryStorage {
    inner: Arc<Mutex<MemState>>,
}

impl MemoryStorage {
    /// Empty storage.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Test seam of the contract suite: sets the body of a row, as a crash or an older version
    /// could have left it. Returns false when there is no such row.
    #[must_use]
    pub fn plant_body(&self, row: u64, body: &[u8]) -> bool {
        let mut s = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        match s.rows.get_mut(&row) {
            Some(d) => {
                d.body = Some(Bytes::copy_from_slice(body));
                true
            }
            None => false,
        }
    }

    /// Everything the storage holds that could carry a body, as bytes (for the planted-marker
    /// scan of the contract suite).
    #[must_use]
    pub fn raw_bytes(&self) -> Vec<u8> {
        let s = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out = Vec::new();
        for d in s.rows.values() {
            out.extend_from_slice(d.dedupe_key.as_bytes());
            if let Some(b) = &d.body {
                out.extend_from_slice(b);
            }
            for (k, v) in &d.headers {
                out.extend_from_slice(k.as_bytes());
                out.extend_from_slice(v.as_bytes());
            }
        }
        out
    }

    /// A store over this storage.
    #[must_use]
    pub fn open(&self) -> MemoryStore {
        MemoryStore {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// The reference [`DeliveryStore`]: for tests and tools. One mutex makes every call atomic.
#[derive(Clone, Default)]
pub struct MemoryStore {
    inner: Arc<Mutex<MemState>>,
}

impl fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MemoryStore")
    }
}

impl MemoryStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes the next `n` calls of `accept` fail with [`StoreError::Unavailable`] (DD-4 tests).
    pub fn fail_next_accepts(&self, n: u32) {
        self.lock().fail_accepts = n;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn leave_pending(s: &mut MemState, row: u64, to: DeliveryState) -> Result<(), StoreError> {
    let d = s.rows.get_mut(&row).ok_or(StoreError::NotFound)?;
    if d.state != DeliveryState::Pending {
        return Err(StoreError::Conflict);
    }
    d.state = to;
    d.body = None;
    s.pending = s.pending.saturating_sub(1);
    Ok(())
}

impl DeliveryStore for MemoryStore {
    fn accept<'a>(
        &'a self,
        delivery: InboundDelivery,
        ctx: AcceptContext,
    ) -> BoxFuture<'a, Result<Accepted, StoreError>> {
        Box::pin(async move {
            delivery.check()?;
            let mut s = self.lock();
            if s.fail_accepts > 0 {
                s.fail_accepts -= 1;
                return Err(StoreError::Unavailable);
            }
            if let Some(&row) = s.keys.get(&delivery.dedupe_key)
                && let Some(first) = s.rows.get(&row)
            {
                let age = ctx
                    .now
                    .duration_since(first.received_at)
                    .unwrap_or(Duration::ZERO);
                if age < ctx.dedupe_ttl {
                    return Ok(Accepted::Duplicate {
                        row,
                        delivery_id: first.delivery_id.clone(),
                    });
                }
            }
            if s.pending >= ctx.max_pending {
                return Err(StoreError::Full);
            }
            let own = s
                .rows
                .values()
                .filter(|d| {
                    d.state == DeliveryState::Pending && d.connection == delivery.connection
                })
                .count() as u64;
            if own >= ctx.max_pending_per_connection {
                return Err(StoreError::Full);
            }
            s.next_row += 1;
            let row = s.next_row;
            let id = delivery.delivery_id.clone();
            s.keys.insert(delivery.dedupe_key.clone(), row);
            s.rows.insert(row, delivery);
            s.pending += 1;
            Ok(Accepted::New {
                row,
                delivery_id: id,
            })
        })
    }

    fn pending<'a>(
        &'a self,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<StoredDelivery>, StoreError>> {
        Box::pin(async move {
            let s = self.lock();
            Ok(s.rows
                .iter()
                .filter(|(_, d)| d.state == DeliveryState::Pending)
                .take(limit)
                .map(|(row, d)| StoredDelivery {
                    row: *row,
                    delivery: d.clone(),
                })
                .collect())
        })
    }

    fn mark_handed_off<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move { leave_pending(&mut self.lock(), row, DeliveryState::HandedOff) })
    }

    fn mark_dropped<'a>(
        &'a self,
        row: u64,
        reason: DropReason,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let mut s = self.lock();
            let state = s.rows.get(&row).ok_or(StoreError::NotFound)?.state;
            match state {
                DeliveryState::Pending => {
                    leave_pending(&mut s, row, DeliveryState::Dropped(reason))
                }
                DeliveryState::HandedOff => {
                    if let Some(d) = s.rows.get_mut(&row) {
                        d.state = DeliveryState::Dropped(reason);
                        d.body = None;
                    }
                    Ok(())
                }
                _ => Err(StoreError::Conflict),
            }
        })
    }

    fn mark_done<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let mut s = self.lock();
            let d = s.rows.get_mut(&row).ok_or(StoreError::NotFound)?;
            if d.state != DeliveryState::HandedOff {
                return Err(StoreError::Conflict);
            }
            d.state = DeliveryState::Done;
            d.body = None;
            Ok(())
        })
    }

    fn get<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<Option<StoredDelivery>, StoreError>> {
        Box::pin(async move {
            Ok(self.lock().rows.get(&row).map(|d| StoredDelivery {
                row,
                delivery: d.clone(),
            }))
        })
    }

    fn pending_count<'a>(&'a self) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move { Ok(self.lock().pending) })
    }

    fn purge_bodies<'a>(&'a self, before: SystemTime) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let mut n = 0;
            for d in self.lock().rows.values_mut() {
                if d.state != DeliveryState::Pending
                    && d.received_at < before
                    && d.body.take().is_some()
                {
                    n += 1;
                }
            }
            Ok(n)
        })
    }

    fn list<'a>(
        &'a self,
        filter: &'a DeliveryFilter,
    ) -> BoxFuture<'a, Result<Vec<DeliverySummary>, StoreError>> {
        Box::pin(async move {
            let s = self.lock();
            Ok(s.rows
                .iter()
                .rev()
                .filter(|(row, d)| filter.below_row.is_none_or(|b| **row < b) && filter.matches(d))
                .take(filter.effective_limit())
                .map(|(row, d)| {
                    DeliverySummary::of(&StoredDelivery {
                        row: *row,
                        delivery: d.clone(),
                    })
                })
                .collect())
        })
    }

    fn purge_bodies_of<'a>(
        &'a self,
        connection: Option<&'a ConnectionId>,
        before: SystemTime,
    ) -> BoxFuture<'a, Result<Purged, StoreError>> {
        Box::pin(async move {
            let mut s = self.lock();
            let mut dropped = 0;
            let rows: Vec<u64> = s
                .rows
                .iter()
                .filter(|(_, d)| {
                    d.body.is_some()
                        && d.received_at < before
                        && connection.is_none_or(|c| *c == d.connection)
                })
                .map(|(r, _)| *r)
                .collect();
            for r in &rows {
                if s.rows
                    .get(r)
                    .is_some_and(|d| d.state == DeliveryState::Pending)
                {
                    leave_pending(&mut s, *r, DeliveryState::Dropped(DropReason::Operator))?;
                    dropped += 1;
                } else if let Some(d) = s.rows.get_mut(r) {
                    d.body = None;
                }
            }
            Ok(Purged::new(rows.len() as u64, dropped))
        })
    }

    fn expire_pending<'a>(&'a self, before: SystemTime) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let mut s = self.lock();
            let rows: Vec<u64> = s
                .rows
                .iter()
                .filter(|(_, d)| d.state == DeliveryState::Pending && d.received_at < before)
                .map(|(r, _)| *r)
                .collect();
            for r in &rows {
                leave_pending(&mut s, *r, DeliveryState::Dropped(DropReason::Expired))?;
            }
            Ok(rows.len() as u64)
        })
    }

    fn purge_before<'a>(&'a self, before: SystemTime) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let mut s = self.lock();
            let gone: Vec<u64> = s
                .rows
                .iter()
                .filter(|(_, d)| d.state != DeliveryState::Pending && d.received_at < before)
                .map(|(r, _)| *r)
                .collect();
            for r in &gone {
                if let Some(d) = s.rows.remove(r)
                    && s.keys.get(&d.dedupe_key) == Some(r)
                {
                    s.keys.remove(&d.dedupe_key);
                }
            }
            Ok(gone.len() as u64)
        })
    }
}
