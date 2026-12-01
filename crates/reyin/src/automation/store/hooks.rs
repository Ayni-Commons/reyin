//! The hook stores over `automation.db`: [`SqliteDeliveryStore`] (`hook_deliveries`) and
//! [`SqliteCursorStore`] (`hook_cursors`).
//!
//! The delivery store implements `reyin_hooks::inbound::DeliveryStore` and passes the contract
//! suite of `reyin_hooks::testkit`. A signed delivery's body is buyer data, so:
//!
//! * the body exists only while the row is `pending`; the table refuses a body on any other
//!   state and on a hint (see `v2.sql`);
//! * leaving `pending` (hand-off, drop, expiry) clears the body in the same statement as the
//!   state, and the write-ahead log is truncated afterwards, so the bytes are in neither the
//!   database file nor `-wal` once the call returns (`secure_delete` zeroes the freed page);
//! * an expiry or purge that cannot truncate the log reports a transient error and is retried
//!   by the next sweep; the hand-off and drop calls keep their committed result and leave the
//!   retry to the next call or sweep;
//! * nothing here logs, and `Debug` prints no stored value.
//!
//! `RunStore::begin_run_claiming` (in [`super::SqliteRunStore`]) does not touch the delivery row.
//! The host calls `mark_handed_off` once every matching flow has claimed; a crash before that
//! leaves the row `pending`, the next pass offers the same key again and the engine answers
//! `Duplicate` for the flows that already claimed, so nothing runs twice and no body is lost.

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use reyin_flow::BoxFuture;
use reyin_hooks::inbound::{
    AcceptContext, Accepted, DeliveryFilter, DeliveryKind, DeliveryState, DeliveryStore,
    DeliverySummary, DropReason, InboundDelivery, MAX_KEY_BYTES, MAX_ROW_HEADERS, Purged,
    StoreError as HookError, StoredDelivery,
};
use reyin_hooks::poll::{Cursor, CursorStore, MAX_MEMORY_CURSORS};
use reyin_hooks::types::{ConnectionId, TriggerName};
use rusqlite::{OptionalExtension, params};

use super::{AutomationDb, StoreError, Tx};

/// The most rows `hook_cursors` holds; a new cursor beyond it is refused with `Full`.
/// Rows one removal statement changes before the log is truncated and the next batch starts.
const REMOVAL_BATCH: i64 = 100;

const MAX_CURSOR_ROWS: usize = MAX_MEMORY_CURSORS;

impl From<StoreError> for HookError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Full => HookError::Full,
            StoreError::Invalid(what) => HookError::Invalid(what),
            StoreError::Sqlite("constraint") => HookError::Conflict,
            // A busy file, a full disk, a failed file operation: the sender retries.
            _ => HookError::Unavailable,
        }
    }
}

/// The error of this module's internals (the orphan rule forbids converting a SQLite error
/// to the trait's error directly).
#[derive(Debug)]
struct He(HookError);

impl From<HookError> for He {
    fn from(e: HookError) -> Self {
        He(e)
    }
}

impl From<StoreError> for He {
    fn from(e: StoreError) -> Self {
        He(e.into())
    }
}

impl From<rusqlite::Error> for He {
    fn from(e: rusqlite::Error) -> Self {
        He(StoreError::from(e).into())
    }
}

impl From<He> for HookError {
    fn from(e: He) -> Self {
        e.0
    }
}

type R<T> = Result<T, He>;

/// Test seam: consumes one injected failure.
#[cfg(test)]
fn take_failure(n: &std::sync::atomic::AtomicU32) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    let left = n.load(SeqCst);
    if left == 0 {
        return false;
    }
    n.store(left - 1, SeqCst);
    true
}

fn tx<T>(db: &AutomationDb, f: impl FnOnce(&Tx<'_>) -> R<T>) -> Result<T, HookError> {
    db.transaction_as::<T, He>(f).map_err(|e| e.0)
}

fn rd<T>(db: &AutomationDb, f: impl FnOnce(&Tx<'_>) -> R<T>) -> Result<T, HookError> {
    db.read_as::<T, He>(f).map_err(|e| e.0)
}

fn millis(t: SystemTime) -> R<i64> {
    let d = t
        .duration_since(UNIX_EPOCH)
        .map_err(|_| HookError::Invalid("time"))?;
    i64::try_from(d.as_millis()).map_err(|_| HookError::Invalid("time").into())
}

fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

fn state_text(s: DeliveryState) -> R<(&'static str, Option<&'static str>)> {
    Ok(match s {
        DeliveryState::Pending => ("pending", None),
        DeliveryState::HandedOff => ("handed_off", None),
        DeliveryState::Done => ("done", None),
        DeliveryState::Dropped(r) => ("dropped", Some(reason_text(r)?)),
        _ => return Err(HookError::Invalid("state").into()),
    })
}

fn reason_text(r: DropReason) -> R<&'static str> {
    Ok(match r {
        DropReason::Disabled => "disabled",
        DropReason::NoFlow => "no_flow",
        DropReason::BadPayload => "bad_payload",
        DropReason::UnknownConnection => "unknown_connection",
        DropReason::Operator => "operator",
        DropReason::Expired => "expired",
        DropReason::Quarantined => "quarantined",
        _ => return Err(HookError::Invalid("drop reason").into()),
    })
}

fn reason_of(s: &str) -> Option<DropReason> {
    Some(match s {
        "disabled" => DropReason::Disabled,
        "no_flow" => DropReason::NoFlow,
        "bad_payload" => DropReason::BadPayload,
        "unknown_connection" => DropReason::UnknownConnection,
        "operator" => DropReason::Operator,
        "expired" => DropReason::Expired,
        "quarantined" => DropReason::Quarantined,
        _ => return None,
    })
}

const COLUMNS: &str = "row_id, delivery_id, connection, topic, upstream_id, dedupe_key, \
    received_at, headers, body, body_sha256, state, drop_reason, source, kind";

/// Reads one row selected with [`COLUMNS`]. A value that does not parse back is `Unavailable`
/// (the file was edited or is damaged); it is never guessed.
fn read_row(r: &rusqlite::Row<'_>) -> R<StoredDelivery> {
    let bad = || HookError::Unavailable;
    let row: i64 = r.get(0)?;
    let connection = ConnectionId::parse(&r.get::<_, String>(2)?).map_err(|_| bad())?;
    let topic = reyin_hooks::types::Topic::parse(&r.get::<_, String>(3)?).map_err(|_| bad())?;
    let digest: Vec<u8> = r.get(9)?;
    let digest: [u8; 32] = digest.try_into().map_err(|_| bad())?;
    let body: Option<Vec<u8>> = r.get(8)?;
    let mut d = InboundDelivery::pending(
        r.get(1)?,
        connection,
        topic,
        r.get::<_, Option<String>>(5)?.unwrap_or_default(),
        at(r.get(6)?),
        body.map(Bytes::from),
        digest,
    );
    d.upstream_id = r.get(4)?;
    let headers: Vec<(String, String)> =
        serde_json::from_str(&r.get::<_, String>(7)?).map_err(|_| bad())?;
    d.headers = headers;
    let reason: Option<String> = r.get(11)?;
    d.state = match r.get::<_, String>(10)?.as_str() {
        "pending" => DeliveryState::Pending,
        "handed_off" => DeliveryState::HandedOff,
        "done" => DeliveryState::Done,
        "dropped" => DeliveryState::Dropped(reason.as_deref().and_then(reason_of).ok_or_else(bad)?),
        _ => return Err(bad().into()),
    };
    d.source = r
        .get::<_, Option<String>>(12)?
        .map(|s| s.parse::<IpAddr>())
        .transpose()
        .map_err(|_| bad())?;
    d.kind = match r.get::<_, String>(13)?.as_str() {
        "signed" => DeliveryKind::Signed,
        "hint" => DeliveryKind::Hint,
        _ => return Err(bad().into()),
    };
    Ok(StoredDelivery {
        row: u64::try_from(row).map_err(|_| bad())?,
        delivery: d,
    })
}

fn row_id(row: u64) -> R<i64> {
    i64::try_from(row).map_err(|_| HookError::NotFound.into())
}

fn count(tx: &Tx<'_>, sql: &str, p: impl rusqlite::Params) -> R<u64> {
    let n: i64 = tx.sqlite().query_row(sql, p, |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// Moves a `pending` or `handed_off` row on, in the caller's transaction. Returns whether a
/// body was cleared (the log then needs truncating). The one place that changes the state of a
/// row outside `begin_run_claiming`, `expire_pending` and `purge_*`.
fn transition(
    tx: &Tx<'_>,
    row: u64,
    from_pending: bool,
    from_handed_off: bool,
    to: (&str, Option<&str>),
) -> R<bool> {
    let id = row_id(row)?;
    let found: Option<(String, bool)> = tx
        .sqlite()
        .query_row(
            "SELECT state, body IS NOT NULL FROM hook_deliveries WHERE row_id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((state, had_body)) = found else {
        return Err(HookError::NotFound.into());
    };
    let allowed = match state.as_str() {
        "pending" => from_pending,
        "handed_off" => from_handed_off,
        _ => false,
    };
    if !allowed {
        return Err(HookError::Conflict.into());
    }
    tx.sqlite().execute(
        "UPDATE hook_deliveries SET state = ?2, drop_reason = ?3, body = NULL WHERE row_id = ?1",
        params![id, to.0, to.1],
    )?;
    Ok(had_body)
}

/// The delivery store over `automation.db`.
pub struct SqliteDeliveryStore {
    db: Arc<AutomationDb>,
    #[cfg(test)]
    fail_accepts: std::sync::atomic::AtomicU32,
}

impl fmt::Debug for SqliteDeliveryStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SqliteDeliveryStore")
    }
}

impl SqliteDeliveryStore {
    /// A store over `db`. Several stores may share one `db`.
    #[must_use]
    pub fn new(db: Arc<AutomationDb>) -> Self {
        Self {
            db,
            #[cfg(test)]
            fail_accepts: std::sync::atomic::AtomicU32::new(0),
        }
    }

    /// Test seam of the contract suite: the next `n` accepts fail with `Unavailable` and
    /// record nothing.
    #[cfg(test)]
    pub(crate) fn fail_next_accepts(&self, n: u32) {
        self.fail_accepts
            .store(n, std::sync::atomic::Ordering::SeqCst);
    }

    fn accept_now(&self, delivery: &InboundDelivery, ctx: AcceptContext) -> R<Accepted> {
        if delivery.state != DeliveryState::Pending
            || delivery.dedupe_key.is_empty()
            || delivery.dedupe_key.len() > MAX_KEY_BYTES
            || delivery.delivery_id.is_empty()
            || delivery.delivery_id.len() > 64
            || delivery.headers.len() > MAX_ROW_HEADERS
            || (delivery.kind == DeliveryKind::Hint && delivery.body.is_some())
        {
            return Err(HookError::Invalid("delivery").into());
        }
        let received = millis(delivery.received_at)?;
        let now = millis(ctx.now)?;
        let ttl = i64::try_from(ctx.dedupe_ttl.as_millis()).unwrap_or(i64::MAX);
        let headers =
            serde_json::to_string(&delivery.headers).map_err(|_| HookError::Invalid("headers"))?;
        let accepted = tx(&self.db, |tx| {
            let t = tx.sqlite();
            let first: Option<(i64, String, i64)> = t
                .query_row(
                    "SELECT row_id, delivery_id, received_at FROM hook_deliveries \
                     WHERE dedupe_key = ?1",
                    params![delivery.dedupe_key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((row, id, first_at)) = first {
                if now.saturating_sub(first_at).max(0) < ttl {
                    return Ok(Accepted::Duplicate {
                        row: u64::try_from(row).map_err(|_| HookError::Unavailable)?,
                        delivery_id: id,
                    });
                }
                // The old key expired: the row stays, the key moves to the new row.
                t.execute(
                    "UPDATE hook_deliveries SET dedupe_key = NULL WHERE row_id = ?1",
                    params![row],
                )?;
            }
            if count(
                tx,
                "SELECT count(*) FROM hook_deliveries WHERE state = 'pending'",
                [],
            )? >= ctx.max_pending
            {
                return Err(HookError::Full.into());
            }
            if count(
                tx,
                "SELECT count(*) FROM hook_deliveries WHERE state = 'pending' AND connection = ?1",
                params![delivery.connection.as_str()],
            )? >= ctx.max_pending_per_connection
            {
                return Err(HookError::Full.into());
            }
            let (state, reason) = state_text(DeliveryState::Pending)?;
            t.execute(
                "INSERT INTO hook_deliveries (delivery_id, connection, topic, upstream_id, \
                 dedupe_key, received_at, headers, body, body_sha256, state, drop_reason, \
                 source, kind) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    delivery.delivery_id,
                    delivery.connection.as_str(),
                    delivery.topic.as_str(),
                    delivery.upstream_id,
                    delivery.dedupe_key,
                    received,
                    headers,
                    delivery.body.as_deref(),
                    &delivery.body_sha256[..],
                    state,
                    reason,
                    delivery.source.map(|ip| ip.to_string()),
                    match delivery.kind {
                        DeliveryKind::Hint => "hint",
                        _ => "signed",
                    },
                ],
            )?;
            Ok(Accepted::New {
                row: u64::try_from(t.last_insert_rowid()).map_err(|_| HookError::Unavailable)?,
                delivery_id: delivery.delivery_id.clone(),
            })
        })?;
        Ok(accepted)
    }

    /// Runs a removal in batches of [`REMOVAL_BATCH`] rows (`f` handles one batch and returns
    /// how many rows it changed), truncating the log after each, until a batch comes back
    /// short. Bounded batches keep the statement journal small. A failed truncation is an
    /// error here so that the sweep is retried.
    fn removal(&self, f: impl Fn(&Tx<'_>, i64) -> R<u64>) -> Result<u64, HookError> {
        let mut total = 0;
        loop {
            let n = tx(&self.db, |t| f(t, REMOVAL_BATCH))?;
            total += n;
            if n > 0 {
                self.db.scrub_due();
            }
            self.db.scrub()?;
            if n < REMOVAL_BATCH as u64 {
                return Ok(total);
            }
        }
    }

    /// A transition that cleared a body: truncate the log, but keep the committed result.
    fn left_pending(&self, cleared_body: bool) {
        if cleared_body {
            self.db.scrub_due();
        }
        // Not fatal: the due mark stays and the next call or sweep truncates.
        let _ = self.db.scrub();
    }
}

impl DeliveryStore for SqliteDeliveryStore {
    fn accept<'a>(
        &'a self,
        delivery: InboundDelivery,
        ctx: AcceptContext,
    ) -> BoxFuture<'a, Result<Accepted, HookError>> {
        Box::pin(async move {
            #[cfg(test)]
            if take_failure(&self.fail_accepts) {
                return Err(HookError::Unavailable);
            }
            Ok(self.accept_now(&delivery, ctx)?)
        })
    }

    fn pending<'a>(
        &'a self,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<StoredDelivery>, HookError>> {
        Box::pin(async move {
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            rd(&self.db, |tx| {
                let mut stmt = tx.sqlite().prepare(&format!(
                    "SELECT {COLUMNS} FROM hook_deliveries WHERE state = 'pending' \
                     ORDER BY row_id LIMIT ?1"
                ))?;
                let mut rows = stmt.query(params![limit])?;
                let mut out = Vec::new();
                while let Some(r) = rows.next()? {
                    out.push(read_row(r)?);
                }
                Ok(out)
            })
        })
    }

    fn mark_handed_off<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<(), HookError>> {
        Box::pin(async move {
            let cleared = self
                .db
                .transaction_as(|tx| transition(tx, row, true, false, ("handed_off", None)))?;
            self.left_pending(cleared);
            Ok(())
        })
    }

    fn mark_dropped<'a>(
        &'a self,
        row: u64,
        reason: DropReason,
    ) -> BoxFuture<'a, Result<(), HookError>> {
        Box::pin(async move {
            let reason = reason_text(reason)?;
            let cleared = tx(&self.db, |tx| {
                transition(tx, row, true, true, ("dropped", Some(reason)))
            })?;
            self.left_pending(cleared);
            Ok(())
        })
    }

    fn mark_done<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<(), HookError>> {
        Box::pin(async move {
            let cleared = self
                .db
                .transaction_as(|tx| transition(tx, row, false, true, ("done", None)))?;
            self.left_pending(cleared);
            Ok(())
        })
    }

    fn get<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<Option<StoredDelivery>, HookError>> {
        Box::pin(async move {
            let Ok(id) = i64::try_from(row) else {
                return Ok(None);
            };
            rd(&self.db, |tx| {
                tx.sqlite()
                    .query_row(
                        &format!("SELECT {COLUMNS} FROM hook_deliveries WHERE row_id = ?1"),
                        params![id],
                        |r| Ok(read_row(r)),
                    )
                    .optional()?
                    .transpose()
            })
        })
    }

    fn pending_count<'a>(&'a self) -> BoxFuture<'a, Result<u64, HookError>> {
        Box::pin(async move {
            rd(&self.db, |tx| {
                count(
                    tx,
                    "SELECT count(*) FROM hook_deliveries WHERE state = 'pending'",
                    [],
                )
            })
        })
    }

    fn purge_bodies<'a>(&'a self, before: SystemTime) -> BoxFuture<'a, Result<u64, HookError>> {
        Box::pin(async move {
            let before = millis(before)?;
            self.removal(|tx, batch| {
                let n = tx.sqlite().execute(
                    "UPDATE hook_deliveries SET body = NULL WHERE row_id IN \
                     (SELECT row_id FROM hook_deliveries WHERE state <> 'pending' \
                      AND received_at < ?1 AND body IS NOT NULL ORDER BY row_id LIMIT ?2)",
                    params![before, batch],
                )?;
                Ok(n as u64)
            })
        })
    }

    fn list<'a>(
        &'a self,
        filter: &'a DeliveryFilter,
    ) -> BoxFuture<'a, Result<Vec<DeliverySummary>, HookError>> {
        Box::pin(async move {
            let limit = i64::try_from(filter.effective_limit()).unwrap_or(i64::MAX);
            let below = match filter.below_row {
                Some(r) => i64::try_from(r).unwrap_or(i64::MAX),
                None => i64::MAX,
            };
            // Metadata only: the body and headers are never selected (the length is).
            let mut sql = String::from(
                "SELECT row_id, delivery_id, topic, received_at, state, drop_reason, \
                 coalesce(length(body), 0), body_sha256 FROM hook_deliveries \
                 WHERE connection = ?1 AND row_id < ?2",
            );
            if filter.topic.is_some() {
                sql.push_str(" AND topic = ?3");
            } else {
                sql.push_str(" AND ?3 IS NULL");
            }
            let mut clauses = Vec::new();
            for s in &filter.states {
                let (state, reason) = state_text(*s)?;
                clauses.push(match reason {
                    Some(r) => format!("(state = '{state}' AND drop_reason = '{r}')"),
                    None => format!("state = '{state}'"),
                });
            }
            if !clauses.is_empty() {
                sql.push_str(&format!(" AND ({})", clauses.join(" OR ")));
            }
            sql.push_str(" ORDER BY row_id DESC LIMIT ?4");
            rd(&self.db, |tx| {
                let mut stmt = tx.sqlite().prepare(&sql)?;
                let topic = filter.topic.as_ref().map(|t| t.as_str().to_owned());
                let mut rows =
                    stmt.query(params![filter.connection.as_str(), below, topic, limit])?;
                let bad = || HookError::Unavailable;
                let mut out = Vec::new();
                while let Some(r) = rows.next()? {
                    let digest: Vec<u8> = r.get(7)?;
                    let reason: Option<String> = r.get(5)?;
                    let state = match r.get::<_, String>(4)?.as_str() {
                        "pending" => DeliveryState::Pending,
                        "handed_off" => DeliveryState::HandedOff,
                        "done" => DeliveryState::Done,
                        "dropped" => DeliveryState::Dropped(
                            reason.as_deref().and_then(reason_of).ok_or_else(bad)?,
                        ),
                        _ => return Err(bad().into()),
                    };
                    out.push(DeliverySummary::new(
                        u64::try_from(r.get::<_, i64>(0)?).map_err(|_| bad())?,
                        r.get(1)?,
                        reyin_hooks::types::Topic::parse(&r.get::<_, String>(2)?)
                            .map_err(|_| bad())?,
                        at(r.get(3)?),
                        state,
                        u64::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
                        digest.try_into().map_err(|_| bad())?,
                    ));
                }
                Ok(out)
            })
        })
    }

    fn purge_bodies_of<'a>(
        &'a self,
        connection: Option<&'a ConnectionId>,
        before: SystemTime,
    ) -> BoxFuture<'a, Result<Purged, HookError>> {
        Box::pin(async move {
            let before = millis(before)?;
            let conn = connection.map(|c| c.as_str().to_owned());
            // The table refuses a body outside a pending row, so every body there is is on a
            // pending row: it goes with the state (dropped by the operator). Rows and dedupe
            // keys stay.
            let n = self.removal(|tx, batch| {
                let n = tx.sqlite().execute(
                    "UPDATE hook_deliveries SET state = 'dropped', drop_reason = 'operator', \
                     body = NULL WHERE row_id IN (SELECT row_id FROM hook_deliveries \
                     WHERE body IS NOT NULL AND received_at < ?1 \
                     AND (?2 IS NULL OR connection = ?2) ORDER BY row_id LIMIT ?3)",
                    params![before, conn, batch],
                )?;
                Ok(n as u64)
            })?;
            Ok(Purged::new(n, n))
        })
    }

    fn expire_pending<'a>(&'a self, before: SystemTime) -> BoxFuture<'a, Result<u64, HookError>> {
        Box::pin(async move {
            let before = millis(before)?;
            self.removal(|tx, batch| {
                let n = tx.sqlite().execute(
                    "UPDATE hook_deliveries SET state = 'dropped', drop_reason = 'expired', \
                     body = NULL WHERE row_id IN (SELECT row_id FROM hook_deliveries \
                     WHERE state = 'pending' AND received_at < ?1 ORDER BY row_id LIMIT ?2)",
                    params![before, batch],
                )?;
                Ok(n as u64)
            })
        })
    }

    fn purge_before<'a>(&'a self, before: SystemTime) -> BoxFuture<'a, Result<u64, HookError>> {
        Box::pin(async move {
            let before = millis(before)?;
            self.removal(|tx, batch| {
                let n = tx.sqlite().execute(
                    "DELETE FROM hook_deliveries WHERE row_id IN (SELECT row_id FROM \
                     hook_deliveries WHERE state <> 'pending' AND received_at < ?1 \
                     ORDER BY row_id LIMIT ?2)",
                    params![before, batch],
                )?;
                Ok(n as u64)
            })
        })
    }
}

/// The cursor store over `automation.db`.
pub struct SqliteCursorStore {
    db: Arc<AutomationDb>,
    #[cfg(test)]
    fail_commits: std::sync::atomic::AtomicU32,
}

impl fmt::Debug for SqliteCursorStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SqliteCursorStore")
    }
}

impl SqliteCursorStore {
    /// A store over `db`.
    #[must_use]
    pub fn new(db: Arc<AutomationDb>) -> Self {
        Self {
            db,
            #[cfg(test)]
            fail_commits: std::sync::atomic::AtomicU32::new(0),
        }
    }

    /// Test seam of the contract suite: the next `n` commits fail and record nothing.
    #[cfg(test)]
    pub(crate) fn fail_next_commits(&self, n: u32) {
        self.fail_commits
            .store(n, std::sync::atomic::Ordering::SeqCst);
    }
}

impl CursorStore for SqliteCursorStore {
    fn load<'a>(
        &'a self,
        connection: &'a ConnectionId,
        trigger: &'a TriggerName,
    ) -> BoxFuture<'a, Result<Option<Cursor>, HookError>> {
        Box::pin(async move {
            let text: Option<String> = rd(&self.db, |tx| {
                Ok::<_, He>(
                    tx.sqlite()
                        .query_row(
                            "SELECT cursor FROM hook_cursors \
                             WHERE connection = ?1 AND trigger_name = ?2",
                            params![connection.as_str(), trigger.as_str()],
                            |r| r.get(0),
                        )
                        .optional()?,
                )
            })?;
            // A stored text that is not a cursor is damage, not "no cursor": a poll that
            // restarted from the beginning would list every order again.
            text.map(|t| Cursor::parse(&t).map_err(|_| HookError::Unavailable))
                .transpose()
        })
    }

    fn commit<'a>(
        &'a self,
        connection: &'a ConnectionId,
        trigger: &'a TriggerName,
        cursor: Cursor,
    ) -> BoxFuture<'a, Result<(), HookError>> {
        Box::pin(async move {
            #[cfg(test)]
            if take_failure(&self.fail_commits) {
                return Err(HookError::Unavailable);
            }
            tx(&self.db, |tx| {
                let t = tx.sqlite();
                let old: Option<String> = t
                    .query_row(
                        "SELECT cursor FROM hook_cursors \
                         WHERE connection = ?1 AND trigger_name = ?2",
                        params![connection.as_str(), trigger.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                match old {
                    Some(o) if o == cursor.as_str() => return Ok(()),
                    Some(_) => {}
                    None => {
                        let n = count(tx, "SELECT count(*) FROM hook_cursors", [])?;
                        if n >= MAX_CURSOR_ROWS as u64 {
                            return Err(HookError::Full.into());
                        }
                    }
                }
                t.execute(
                    "INSERT OR REPLACE INTO hook_cursors (connection, trigger_name, cursor) \
                     VALUES (?1, ?2, ?3)",
                    params![connection.as_str(), trigger.as_str(), cursor.as_str()],
                )?;
                Ok(())
            })
        })
    }
}
