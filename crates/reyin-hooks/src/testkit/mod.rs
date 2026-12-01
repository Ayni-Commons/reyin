#![allow(unreachable_patterns)]
//! Test kit for hosts of the hooks crate: the contract suite every
//! [`DeliveryStore`] must pass, and helpers to build deliveries.
//!
//! The in-memory reference store passes it here; the SQLite store of the facade
//! runs the same suite. Each case panics with the case name on failure. Cases cover:
//!
//! * `accept_is_atomic` and `concurrent_accepts_one_new` (WH-11, DD-6);
//! * `duplicate_returns_first_id` (WH-12, DD-1, DD-3b);
//! * `dedupe_expires_after_ttl` (DD-2);
//! * `survives_restart` (DD-5, WH-10);
//! * `store_failure_records_nothing` (DD-4, with [`Reopen::fail_next_accepts`]);
//! * `pending_ceiling_before_row` and `duplicate_still_answered_when_full` (HK-I7);
//! * `pending_oldest_first`, `hand_off_nulls_body` (HK-I10), `drop_and_done_transitions`;
//! * `purge_bodies_spares_pending`, `purge_before_deletes_keys_not_pending`;
//! * `digest_and_state_survive_body_removal` and the planted-marker scan when the storage can
//!   give its raw bytes ([`Reopen::raw_bytes`], `delivery::body_bytes_absent_from_db_and_wal`).

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use sha2::{Digest, Sha256};

use crate::inbound::{
    AcceptContext, Accepted, DeliveryKind, DeliveryState, DeliveryStore, DropReason,
    InboundDelivery, MemoryStorage, Purged, StoreError,
};
use crate::types::{ConnectionId, Topic};

/// The test seams a storage offers. A storage **claims** the seams it has; a claimed seam that
/// does not work is a failure of the suite, and an unclaimed one shows up as a skipped case in
/// the [`ContractReport`], so a store cannot pass by implementing nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seams {
    /// [`Reopen::fail_next_accepts`] works (DD-4).
    pub fail_injection: bool,
    /// [`Reopen::raw_bytes`] returns the bytes on disk (the planted-marker scan).
    pub raw_bytes: bool,
    /// [`Reopen::plant_body`] works (the positive `purge_bodies` case).
    pub plant_body: bool,
}

/// The storage of one store under test. Every call to [`Reopen::open`] returns a store over
/// the same persisted data (the first call opens it; a later call is a restart).
pub trait Reopen: Send + Sync {
    /// Opens (or reopens) the store.
    fn open(&self) -> Arc<dyn DeliveryStore>;

    /// The seams this storage claims.
    fn seams(&self) -> Seams {
        Seams::default()
    }

    /// Makes the next `n` accepts of the stores of this storage fail with
    /// [`StoreError::Unavailable`] without recording anything. Must return `true` when
    /// [`Seams::fail_injection`] is claimed.
    fn fail_next_accepts(&self, n: u32) -> bool {
        let _ = n;
        false
    }

    /// All the bytes the storage holds on disk (database and write-ahead log), for the planted
    /// marker scan. Must be `Some` when [`Seams::raw_bytes`] is claimed.
    fn raw_bytes(&self) -> Option<Vec<u8>> {
        None
    }

    /// Sets the body of a row that is not `pending`, as an older version or a crash could have
    /// left it. Must return `true` when [`Seams::plant_body`] is claimed.
    fn plant_body(&self, row: u64, body: &[u8]) -> bool {
        let _ = (row, body);
        false
    }
}

/// What a run of the suite did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContractReport {
    /// The cases that ran.
    pub run: Vec<&'static str>,
    /// The cases skipped because the storage claims no seam for them.
    pub skipped: Vec<&'static str>,
}

impl ContractReport {
    /// Panics when any case was skipped: a store that claims to be complete must offer every
    /// seam.
    ///
    /// # Panics
    ///
    /// When `skipped` is not empty.
    pub fn assert_nothing_skipped(&self) {
        assert!(
            self.skipped.is_empty(),
            "contract cases skipped: {:?}",
            self.skipped
        );
    }

    fn record(&mut self, name: &'static str, ran: bool) {
        if ran {
            self.run.push(name);
        } else {
            self.skipped.push(name);
        }
    }
}

fn claimed(h: &dyn Reopen) -> Seams {
    h.seams()
}

/// The in-memory storage under the contract.
struct MemoryHarness {
    storage: MemoryStorage,
    last: std::sync::Mutex<Option<crate::inbound::MemoryStore>>,
}

impl Reopen for MemoryHarness {
    fn open(&self) -> Arc<dyn DeliveryStore> {
        let s = self.storage.open();
        *self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(s.clone());
        Arc::new(s)
    }

    fn seams(&self) -> Seams {
        Seams {
            fail_injection: true,
            raw_bytes: true,
            plant_body: true,
        }
    }

    fn fail_next_accepts(&self, n: u32) -> bool {
        match self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            Some(s) => {
                s.fail_next_accepts(n);
                true
            }
            None => false,
        }
    }

    fn raw_bytes(&self) -> Option<Vec<u8>> {
        Some(self.storage.raw_bytes())
    }

    fn plant_body(&self, row: u64, body: &[u8]) -> bool {
        self.storage.plant_body(row, body)
    }
}

fn memory_harness() -> Box<dyn Reopen> {
    Box::new(MemoryHarness {
        storage: MemoryStorage::new(),
        last: std::sync::Mutex::new(None),
    })
}

/// Runs the contract on the in-memory store and returns the report.
pub async fn run_memory_contract() -> ContractReport {
    run_delivery_store_contract(memory_harness).await
}

/// The default dedupe TTL of the cases (7 days).
pub const TTL: Duration = Duration::from_secs(7 * 24 * 3600);

/// A time `secs` after the epoch.
#[must_use]
pub fn t(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000 + secs)
}

/// An accept context at time `secs` with the default TTL and a ceiling of `max_pending`.
#[must_use]
pub fn ctx(secs: u64, max_pending: u64) -> AcceptContext {
    AcceptContext {
        now: t(secs),
        dedupe_ttl: TTL,
        max_pending,
        max_pending_per_connection: max_pending,
    }
}

/// A pending delivery of `connection` with `key`, id `dlv_<id>` and `body`, received at `secs`.
///
/// # Panics
///
/// When `connection` is not a valid id (a test helper).
#[must_use]
pub fn delivery(connection: &str, key: &str, id: &str, body: &[u8], secs: u64) -> InboundDelivery {
    let digest: [u8; 32] = Sha256::digest(body).into();
    let mut d = InboundDelivery::pending(
        format!("dlv_{id}"),
        ConnectionId::parse(connection).expect("connection id"),
        Topic::parse("orders/paid").expect("topic"),
        format!("{connection}:{key}"),
        t(secs),
        Some(Bytes::copy_from_slice(body)),
        digest,
    );
    d.kind = DeliveryKind::Signed;
    d
}

fn new_row(a: &Accepted) -> u64 {
    match a {
        Accepted::New { row, .. } => *row,
        other @ Accepted::Duplicate { .. } => panic!("expected New, got {other:?}"),
        _ => panic!("unexpected accept result"),
    }
}

/// Runs every case against a fresh storage each. `new_storage` makes the storage of one case.
/// Returns the report: the cases that ran and the ones skipped for want of a seam.
///
/// # Panics
///
/// On the first case that fails, with the case name in the message; also when a claimed seam
/// does not work.
pub async fn run_delivery_store_contract<F>(new_storage: F) -> ContractReport
where
    F: Fn() -> Box<dyn Reopen>,
{
    let mut r = ContractReport::default();
    macro_rules! case {
        ($name:ident) => {
            r.record(stringify!($name), $name(&*new_storage()).await)
        };
    }
    case!(accept_is_atomic);
    case!(duplicate_returns_first_id);
    case!(dedupe_expires_after_ttl);
    case!(survives_restart);
    case!(store_failure_records_nothing);
    case!(pending_ceiling_before_row);
    case!(duplicate_still_answered_when_full);
    case!(pending_oldest_first);
    case!(hand_off_nulls_body);
    case!(drop_and_done_transitions);
    case!(drop_from_handed_off);
    case!(get_unknown_row_is_none);
    case!(purge_bodies_spares_pending);
    case!(purge_bodies_counts_what_it_removes);
    case!(expire_pending_drops_bodies);
    case!(purge_before_deletes_keys_not_pending);
    case!(list_is_metadata_newest_first_and_capped);
    case!(purge_clears_bodies_only_and_keeps_dedupe_keys);
    case!(digest_and_state_survive_body_removal);
    case!(invalid_input_is_refused);
    case!(concurrent_accepts_one_new);
    case!(planted_marker_absent_after_hand_off);
    r
}

async fn accept_is_atomic(h: &dyn Reopen) -> bool {
    let s = h.open();
    let a = s
        .accept(delivery("shop", "k1", "a", b"{}", 0), ctx(0, 10))
        .await;
    let row = new_row(&a.expect("accept_is_atomic: accept"));
    let got = s.get(row).await.expect("get").expect("row exists");
    assert_eq!(
        got.delivery.state,
        DeliveryState::Pending,
        "accept_is_atomic"
    );
    assert_eq!(
        s.pending_count().await.expect("count"),
        1,
        "accept_is_atomic"
    );
    true
}

async fn duplicate_returns_first_id(h: &dyn Reopen) -> bool {
    let s = h.open();
    let first = s
        .accept(delivery("shop", "k1", "first", b"{\"a\":1}", 0), ctx(0, 10))
        .await
        .expect("first");
    let again = s
        .accept(
            delivery("shop", "k1", "second", b"{\"a\":2}", 5),
            ctx(5, 10),
        )
        .await
        .expect("again");
    assert!(
        matches!(&again, Accepted::Duplicate { delivery_id, .. } if delivery_id == "dlv_first"),
        "duplicate_returns_first_id: {again:?}"
    );
    assert_eq!(first.delivery_id(), "dlv_first");
    assert_eq!(s.pending_count().await.expect("count"), 1, "no second row");
    // Same key text on another connection is its own key: the key is namespaced by the caller.
    let other = s
        .accept(delivery("other", "k1", "third", b"{}", 6), ctx(6, 10))
        .await
        .expect("other");
    assert!(matches!(other, Accepted::New { .. }), "namespaced keys");
    true
}

async fn dedupe_expires_after_ttl(h: &dyn Reopen) -> bool {
    // DD-2: after 7 days and a second the same key is new again.
    let s = h.open();
    s.accept(delivery("shop", "k1", "a", b"{}", 0), ctx(0, 10))
        .await
        .expect("first");
    let just_before = s
        .accept(
            delivery("shop", "k1", "b", b"{}", 1),
            ctx(TTL.as_secs() - 1, 10),
        )
        .await
        .expect("before ttl");
    assert!(
        matches!(just_before, Accepted::Duplicate { .. }),
        "inside the TTL"
    );
    let after = s
        .accept(
            delivery("shop", "k1", "c", b"{}", TTL.as_secs() + 1),
            ctx(TTL.as_secs() + 1, 10),
        )
        .await
        .expect("after ttl");
    assert!(
        matches!(&after, Accepted::New { delivery_id, .. } if delivery_id == "dlv_c"),
        "dedupe_expires_after_ttl: {after:?}"
    );
    // The new row now owns the key.
    let dup = s
        .accept(
            delivery("shop", "k1", "d", b"{}", TTL.as_secs() + 2),
            ctx(TTL.as_secs() + 2, 10),
        )
        .await
        .expect("dup of new");
    assert!(
        matches!(&dup, Accepted::Duplicate { delivery_id, .. } if delivery_id == "dlv_c"),
        "the replaced key points at the new row"
    );
    true
}

async fn survives_restart(h: &dyn Reopen) -> bool {
    // DD-5: a reopened store still knows the key and still holds the pending row.
    {
        let s = h.open();
        s.accept(delivery("shop", "k1", "a", b"{\"x\":1}", 0), ctx(0, 10))
            .await
            .expect("accept");
    }
    let s = h.open();
    let dup = s
        .accept(delivery("shop", "k1", "b", b"{}", 1), ctx(1, 10))
        .await
        .expect("after restart");
    assert!(
        matches!(dup, Accepted::Duplicate { .. }),
        "survives_restart: key kept"
    );
    let pending = s.pending(10).await.expect("pending");
    assert_eq!(pending.len(), 1, "survives_restart: pending row kept");
    assert_eq!(
        pending[0].delivery.body.as_deref(),
        Some(&b"{\"x\":1}"[..]),
        "a pending row keeps its body so it can be re-fed"
    );
    true
}

async fn store_failure_records_nothing(h: &dyn Reopen) -> bool {
    let s = h.open();
    // An earlier row must survive the failure (a store that loses a row on error fails here).
    let first = new_row(
        &s.accept(delivery("shop", "k0", "first", b"{\"f\":1}", 0), ctx(0, 10))
            .await
            .expect("first accept"),
    );
    if !claimed(h).fail_injection {
        return false;
    }
    assert!(
        h.fail_next_accepts(1),
        "the storage claims fail injection but does not inject"
    );
    let e = s
        .accept(delivery("shop", "k1", "a", b"{}", 1), ctx(1, 10))
        .await
        .expect_err("failure injected");
    assert_eq!(e, StoreError::Unavailable);
    assert_eq!(
        s.pending_count().await.expect("count"),
        1,
        "DD-4: nothing recorded, nothing lost"
    );
    let kept = s
        .get(first)
        .await
        .expect("get")
        .expect("first row is still there");
    assert_eq!(kept.delivery.state, DeliveryState::Pending);
    assert!(
        kept.delivery.body.is_some(),
        "the earlier row kept its body"
    );
    // The sender's retry is processed as new.
    let again = s
        .accept(delivery("shop", "k1", "a", b"{}", 2), ctx(2, 10))
        .await
        .expect("retry");
    assert!(
        matches!(again, Accepted::New { .. }),
        "DD-4: redelivery is new"
    );
    true
}

async fn pending_ceiling_before_row(h: &dyn Reopen) -> bool {
    let s = h.open();
    for i in 0..3 {
        s.accept(
            delivery("shop", &format!("k{i}"), &format!("{i}"), b"{}", 0),
            ctx(0, 3),
        )
        .await
        .expect("under the ceiling");
    }
    let e = s
        .accept(delivery("shop", "k3", "3", b"{}", 0), ctx(0, 3))
        .await
        .expect_err("ceiling");
    assert_eq!(e, StoreError::Full, "pending_ceiling_before_row");
    assert_eq!(
        s.pending_count().await.expect("count"),
        3,
        "no row for the refused one"
    );
    // After one leaves pending, there is room again.
    let first = s.pending(1).await.expect("pending")[0].row;
    s.mark_handed_off(first).await.expect("hand off");
    s.accept(delivery("shop", "k3", "3", b"{}", 0), ctx(0, 3))
        .await
        .expect("room again");
    true
}

async fn duplicate_still_answered_when_full(h: &dyn Reopen) -> bool {
    let s = h.open();
    s.accept(delivery("shop", "k0", "0", b"{}", 0), ctx(0, 1))
        .await
        .expect("fills the set");
    let dup = s
        .accept(delivery("shop", "k0", "x", b"{}", 1), ctx(1, 1))
        .await
        .expect("a duplicate is not refused for a full set");
    assert!(matches!(dup, Accepted::Duplicate { .. }));
    true
}

async fn pending_oldest_first(h: &dyn Reopen) -> bool {
    let s = h.open();
    for i in 0..5 {
        s.accept(
            delivery("shop", &format!("k{i}"), &format!("{i}"), b"{}", i),
            ctx(i, 10),
        )
        .await
        .expect("accept");
    }
    let rows = s.pending(3).await.expect("pending");
    let ids: Vec<&str> = rows
        .iter()
        .map(|r| r.delivery.delivery_id.as_str())
        .collect();
    assert_eq!(ids, ["dlv_0", "dlv_1", "dlv_2"], "oldest first, limited");
    s.mark_handed_off(rows[0].row).await.expect("hand off");
    let ids: Vec<String> = s
        .pending(10)
        .await
        .expect("pending")
        .into_iter()
        .map(|r| r.delivery.delivery_id)
        .collect();
    assert_eq!(
        ids,
        ["dlv_1", "dlv_2", "dlv_3", "dlv_4"],
        "only pending rows"
    );
    true
}

async fn hand_off_nulls_body(h: &dyn Reopen) -> bool {
    // delivery::body_deleted_after_hand_off
    let s = h.open();
    let row = new_row(
        &s.accept(
            delivery("shop", "k1", "a", b"{\"name\":\"Ada\"}", 0),
            ctx(0, 10),
        )
        .await
        .expect("accept"),
    );
    s.mark_handed_off(row).await.expect("hand off");
    let got = s.get(row).await.expect("get").expect("row");
    assert_eq!(got.delivery.state, DeliveryState::HandedOff);
    assert!(got.delivery.body.is_none(), "body_deleted_after_hand_off");
    assert_eq!(
        s.mark_handed_off(row).await,
        Err(StoreError::Conflict),
        "a second hand-off conflicts"
    );
    assert_eq!(s.mark_handed_off(9_999).await, Err(StoreError::NotFound));
    assert!(s.pending(10).await.expect("pending").is_empty());
    true
}

async fn drop_and_done_transitions(h: &dyn Reopen) -> bool {
    let s = h.open();
    let a = new_row(
        &s.accept(delivery("shop", "k1", "a", b"{}", 0), ctx(0, 10))
            .await
            .expect("a"),
    );
    let b = new_row(
        &s.accept(delivery("shop", "k2", "b", b"{}", 0), ctx(0, 10))
            .await
            .expect("b"),
    );
    s.mark_dropped(a, DropReason::Disabled).await.expect("drop");
    let got = s.get(a).await.expect("get").expect("row");
    assert_eq!(
        got.delivery.state,
        DeliveryState::Dropped(DropReason::Disabled)
    );
    assert!(
        got.delivery.body.is_none(),
        "a dropped delivery has no body"
    );
    assert_eq!(s.mark_done(a).await, Err(StoreError::Conflict));
    assert_eq!(
        s.mark_dropped(a, DropReason::NoFlow).await,
        Err(StoreError::Conflict)
    );
    // pending -> done is not allowed; handed_off -> done is.
    assert_eq!(s.mark_done(b).await, Err(StoreError::Conflict));
    s.mark_handed_off(b).await.expect("hand off");
    s.mark_done(b).await.expect("done");
    assert_eq!(
        s.get(b).await.expect("get").expect("row").delivery.state,
        DeliveryState::Done
    );
    assert_eq!(s.pending_count().await.expect("count"), 0);
    true
}

async fn purge_bodies_spares_pending(h: &dyn Reopen) -> bool {
    // HK-I10: a body of a row that left pending goes on demand or after retention; a pending
    // row keeps its body whatever its age.
    let s = h.open();
    let old_pending = new_row(
        &s.accept(delivery("shop", "k0", "p", b"{\"p\":1}", 0), ctx(0, 10))
            .await
            .expect("p"),
    );
    let old_done = new_row(
        &s.accept(delivery("shop", "k1", "d", b"{\"d\":1}", 0), ctx(0, 10))
            .await
            .expect("d"),
    );
    s.mark_handed_off(old_done).await.expect("hand off");
    // A non-pending row whose body is still there: only a dropped/handed-off row, whose body
    // the store already nulled, so the count is the rows that still had one (zero or more);
    // the point is what remains.
    let n = s.purge_bodies(t(100)).await.expect("purge");
    let _ = n;
    let p = s.get(old_pending).await.expect("get").expect("row");
    assert!(p.delivery.body.is_some(), "purge_bodies_spares_pending");
    // A cutoff before the receipt time leaves everything.
    let q = new_row(
        &s.accept(delivery("shop", "k2", "q", b"{\"q\":1}", 500), ctx(500, 10))
            .await
            .expect("q"),
    );
    assert_eq!(s.purge_bodies(t(400)).await.expect("purge"), 0);
    assert!(
        s.get(q)
            .await
            .expect("get")
            .expect("row")
            .delivery
            .body
            .is_some()
    );
    true
}

async fn drop_from_handed_off(h: &dyn Reopen) -> bool {
    // The trait allows `handed_off` to `dropped` (an engine refusal after the claim).
    let s = h.open();
    let row = new_row(
        &s.accept(delivery("shop", "k1", "a", b"{\"x\":1}", 0), ctx(0, 10))
            .await
            .expect("accept"),
    );
    s.mark_handed_off(row).await.expect("hand off");
    s.mark_dropped(row, DropReason::Operator)
        .await
        .expect("drop from handed_off");
    let got = s.get(row).await.expect("get").expect("row").delivery;
    assert_eq!(got.state, DeliveryState::Dropped(DropReason::Operator));
    assert!(got.body.is_none());
    assert_eq!(s.mark_done(row).await, Err(StoreError::Conflict));
    assert_eq!(
        s.mark_dropped(9_999, DropReason::Operator).await,
        Err(StoreError::NotFound)
    );
    true
}

async fn get_unknown_row_is_none(h: &dyn Reopen) -> bool {
    let s = h.open();
    assert!(s.get(1).await.expect("get").is_none(), "empty store");
    let row = new_row(
        &s.accept(delivery("shop", "k1", "a", b"{}", 0), ctx(0, 10))
            .await
            .expect("accept"),
    );
    assert!(s.get(row + 1000).await.expect("get").is_none());
    assert_eq!(s.mark_done(row + 1000).await, Err(StoreError::NotFound));
    true
}

async fn purge_bodies_counts_what_it_removes(h: &dyn Reopen) -> bool {
    // A body that outlived the hand-off (an older version, a crash) is removed on demand, and
    // the count says how many went. A pending row is not touched.
    if !claimed(h).plant_body {
        return false;
    }
    let s = h.open();
    let pending = new_row(
        &s.accept(delivery("shop", "kp", "p", b"{\"p\":1}", 0), ctx(0, 10))
            .await
            .expect("p"),
    );
    let mut handed = Vec::new();
    for i in 0..2 {
        let row = new_row(
            &s.accept(
                delivery("shop", &format!("kh{i}"), &format!("h{i}"), b"{}", 0),
                ctx(0, 10),
            )
            .await
            .expect("h"),
        );
        s.mark_handed_off(row).await.expect("hand off");
        assert!(
            h.plant_body(row, b"{\"stale\":1}"),
            "the storage claims plant_body"
        );
        handed.push(row);
    }
    // Too early a cutoff removes nothing.
    assert_eq!(s.purge_bodies(t(0)).await.expect("purge"), 0);
    assert!(
        s.get(handed[0])
            .await
            .expect("get")
            .expect("row")
            .delivery
            .body
            .is_some()
    );
    assert_eq!(
        s.purge_bodies(t(100)).await.expect("purge"),
        2,
        "counts removed bodies"
    );
    for row in handed {
        assert!(
            s.get(row)
                .await
                .expect("get")
                .expect("row")
                .delivery
                .body
                .is_none()
        );
    }
    assert!(
        s.get(pending)
            .await
            .expect("get")
            .expect("row")
            .delivery
            .body
            .is_some(),
        "pending keeps its body"
    );
    assert_eq!(
        s.purge_bodies(t(100)).await.expect("purge"),
        0,
        "nothing left to remove"
    );
    true
}

async fn list_is_metadata_newest_first_and_capped(h: &dyn Reopen) -> bool {
    use crate::inbound::{DeliveryFilter, MAX_LIST_ROWS};
    let s = h.open();
    let n = MAX_LIST_ROWS as u64 + 60;
    let mut rows = Vec::new();
    for i in 0..n {
        let other = i % 5 == 0;
        let conn = if other { "other" } else { "shop" };
        let a = s
            .accept(
                delivery(
                    conn,
                    &format!("k{i}"),
                    &format!("{conn}{i:03}"),
                    b"{\"b\":1}",
                    i,
                ),
                ctx(i, 10_000),
            )
            .await
            .expect("accept");
        rows.push(new_row(&a));
    }
    s.mark_handed_off(rows[1]).await.expect("hand off");
    let shop = ConnectionId::parse("shop").expect("id");
    // Only the connection's rows, newest first, capped whatever is asked.
    let all = s
        .list(&DeliveryFilter::new(shop.clone()).limit(10_000))
        .await
        .expect("list");
    assert_eq!(all.len(), MAX_LIST_ROWS + 1, "the cap");
    assert!(all.windows(2).all(|w| w[0].row > w[1].row), "newest first");
    // The ids carry the connection, and every fifth row of the newest 101 belongs to "other":
    // a listing that dropped the connection filter would show them.
    assert!(
        all.iter().all(|d| !d.delivery_id.starts_with("dlv_other")),
        "only the connection's rows"
    );
    // The cursor continues below the last row, and a later insert does not move it.
    let page1 = s
        .list(&DeliveryFilter::new(shop.clone()).limit(10))
        .await
        .expect("page 1");
    s.accept(
        delivery("shop", "late", "late", b"{}", n + 1),
        ctx(n + 1, 10_000),
    )
    .await
    .expect("late");
    let last = page1.last().expect("rows").row;
    let page2 = s
        .list(&DeliveryFilter::new(shop.clone()).below(last).limit(10))
        .await
        .expect("page 2");
    assert!(page2.iter().all(|d| d.row < last));
    assert!(
        page2.iter().all(|d| page1.iter().all(|p| p.row != d.row)),
        "no overlap"
    );
    // State filter, and the body size without the body.
    let handed = s
        .list(&DeliveryFilter::new(shop).states(vec![DeliveryState::HandedOff]))
        .await
        .expect("handed");
    assert_eq!(handed.len(), 1);
    assert_eq!(handed[0].body_bytes, 0);
    assert_eq!(all[0].body_bytes, 7);
    true
}

async fn purge_clears_bodies_only_and_keeps_dedupe_keys(h: &dyn Reopen) -> bool {
    let s = h.open();
    let shop = new_row(
        &s.accept(delivery("shop", "k1", "a", b"{\"a\":1}", 0), ctx(0, 10))
            .await
            .expect("shop"),
    );
    let other = new_row(
        &s.accept(delivery("other", "k1", "b", b"{\"b\":1}", 0), ctx(0, 10))
            .await
            .expect("other"),
    );
    let young = new_row(
        &s.accept(delivery("shop", "k2", "c", b"{\"c\":1}", 500), ctx(500, 10))
            .await
            .expect("young"),
    );
    let shop_id = ConnectionId::parse("shop").expect("id");
    // Scoped to one connection and a cutoff: only that connection's older body goes.
    assert_eq!(
        s.purge_bodies_of(Some(&shop_id), t(100))
            .await
            .expect("purge"),
        Purged::new(1, 1)
    );
    let got = s
        .get(shop)
        .await
        .expect("get")
        .expect("row exists")
        .delivery;
    assert!(got.body.is_none(), "body cleared");
    assert_eq!(got.state, DeliveryState::Dropped(DropReason::Operator));
    assert_eq!(
        got.body_sha256,
        delivery("shop", "k1", "a", b"{\"a\":1}", 0).body_sha256
    );
    assert!(
        s.get(other)
            .await
            .expect("get")
            .expect("row")
            .delivery
            .body
            .is_some()
    );
    assert!(
        s.get(young)
            .await
            .expect("get")
            .expect("row")
            .delivery
            .body
            .is_some()
    );
    // The row and its key stay: a replay is still a duplicate.
    let again = s
        .accept(delivery("shop", "k1", "z", b"{}", 50), ctx(50, 10))
        .await
        .expect("replay");
    assert!(matches!(again, Accepted::Duplicate { .. }), "key kept");
    // Everything, later cutoff; running it again finds nothing.
    assert_eq!(
        s.purge_bodies_of(None, t(10_000)).await.expect("purge"),
        Purged::new(2, 2)
    );
    assert_eq!(
        s.purge_bodies_of(None, t(10_000)).await.expect("purge"),
        Purged::new(0, 0)
    );
    assert_eq!(s.pending_count().await.expect("count"), 0);
    true
}

async fn expire_pending_drops_bodies(h: &dyn Reopen) -> bool {
    // HK-I10: no body outlives the retention limit, not even a pending one.
    let s = h.open();
    let old = new_row(
        &s.accept(delivery("shop", "ko", "o", b"{\"o\":1}", 0), ctx(0, 10))
            .await
            .expect("old"),
    );
    let young = new_row(
        &s.accept(delivery("shop", "ky", "y", b"{\"y\":1}", 500), ctx(500, 10))
            .await
            .expect("young"),
    );
    assert_eq!(
        s.expire_pending(t(0)).await.expect("expire"),
        0,
        "nothing is older"
    );
    assert_eq!(s.expire_pending(t(100)).await.expect("expire"), 1);
    let o = s.get(old).await.expect("get").expect("row").delivery;
    assert_eq!(o.state, DeliveryState::Dropped(DropReason::Expired));
    assert!(o.body.is_none());
    assert_eq!(o.dedupe_key, "shop:ko", "the key stays for the TTL");
    let y = s.get(young).await.expect("get").expect("row").delivery;
    assert_eq!(y.state, DeliveryState::Pending);
    assert!(y.body.is_some());
    assert_eq!(s.pending_count().await.expect("count"), 1);
    assert!(
        s.pending(10)
            .await
            .expect("pending")
            .iter()
            .all(|r| r.row == young)
    );
    true
}

async fn purge_before_deletes_keys_not_pending(h: &dyn Reopen) -> bool {
    let s = h.open();
    let pending = new_row(
        &s.accept(delivery("shop", "kp", "p", b"{}", 0), ctx(0, 10))
            .await
            .expect("p"),
    );
    let done = new_row(
        &s.accept(delivery("shop", "kd", "d", b"{}", 0), ctx(0, 10))
            .await
            .expect("d"),
    );
    s.mark_handed_off(done).await.expect("hand off");
    let gone = s.purge_before(t(100)).await.expect("purge");
    assert_eq!(gone, 1, "only the row that left pending");
    assert!(s.get(done).await.expect("get").is_none(), "row deleted");
    assert!(
        s.get(pending).await.expect("get").is_some(),
        "pending never purged"
    );
    // The key of the deleted row is free again; the pending one is still a duplicate.
    let again = s
        .accept(delivery("shop", "kd", "d2", b"{}", 101), ctx(101, 10))
        .await
        .expect("kd again");
    assert!(
        matches!(again, Accepted::New { .. }),
        "purged key is new again"
    );
    let dup = s
        .accept(delivery("shop", "kp", "p2", b"{}", 102), ctx(102, 10))
        .await
        .expect("kp again");
    assert!(
        matches!(dup, Accepted::Duplicate { .. }),
        "pending key kept"
    );
    true
}

async fn digest_and_state_survive_body_removal(h: &dyn Reopen) -> bool {
    let s = h.open();
    let d = delivery("shop", "k1", "a", b"{\"secret\":\"x\"}", 0);
    let digest = d.body_sha256;
    let row = new_row(&s.accept(d, ctx(0, 10)).await.expect("accept"));
    s.mark_handed_off(row).await.expect("hand off");
    let got = s.get(row).await.expect("get").expect("row").delivery;
    assert_eq!(got.body_sha256, digest, "digest stays");
    assert_eq!(got.dedupe_key, "shop:k1", "key stays");
    assert_eq!(got.state, DeliveryState::HandedOff, "state stays");
    // A hint row has no body from the start and keeps its digest (HK-S12).
    let mut hint = delivery("shop", "h1", "h", b"", 0);
    hint.kind = DeliveryKind::Hint;
    hint.body = None;
    let hrow = new_row(&s.accept(hint, ctx(0, 10)).await.expect("hint"));
    let stored = s.get(hrow).await.expect("get").expect("row").delivery;
    assert!(stored.body.is_none());
    assert_eq!(stored.kind, DeliveryKind::Hint);
    true
}

async fn invalid_input_is_refused(h: &dyn Reopen) -> bool {
    let s = h.open();
    let mut d = delivery("shop", "k1", "a", b"{}", 0);
    d.state = DeliveryState::Done;
    assert!(matches!(
        s.accept(d, ctx(0, 10)).await,
        Err(StoreError::Invalid(_))
    ));
    let mut d = delivery("shop", "k1", "a", b"{}", 0);
    d.dedupe_key = String::new();
    assert!(matches!(
        s.accept(d, ctx(0, 10)).await,
        Err(StoreError::Invalid(_))
    ));
    assert_eq!(
        s.pending_count().await.expect("count"),
        0,
        "nothing recorded"
    );
    true
}

async fn concurrent_accepts_one_new(h: &dyn Reopen) -> bool {
    // DD-6: 300 concurrent deliveries of one key: exactly one new, the rest duplicates.
    let s = h.open();
    let mut tasks = Vec::new();
    for i in 0..300 {
        let s = Arc::clone(&s);
        tasks.push(tokio::spawn(async move {
            s.accept(
                delivery("shop", "same", &format!("{i}"), b"{}", 0),
                ctx(0, 1000),
            )
            .await
            .expect("accept")
        }));
    }
    let mut new = 0;
    let mut first_ids = std::collections::HashSet::new();
    for t in tasks {
        match t.await.expect("task") {
            Accepted::New { .. } => new += 1,
            Accepted::Duplicate { delivery_id, .. } => {
                first_ids.insert(delivery_id);
            }
            _ => panic!("unexpected result"),
        }
    }
    assert_eq!(new, 1, "concurrent_accepts_one_new");
    assert_eq!(
        first_ids.len(),
        1,
        "every duplicate names the same first delivery"
    );
    assert_eq!(s.pending_count().await.expect("count"), 1);
    true
}

async fn planted_marker_absent_after_hand_off(h: &dyn Reopen) -> bool {
    // delivery::body_bytes_absent_from_db_and_wal
    if !claimed(h).raw_bytes {
        return false;
    }
    let marker = b"PLANTED-BODY-MARKER-7f3a9c";
    let s = h.open();
    let body = [&b"{\"n\":\""[..], &marker[..], &b"\"}"[..]].concat();
    let row = new_row(
        &s.accept(delivery("shop", "k1", "a", &body, 0), ctx(0, 10))
            .await
            .expect("accept"),
    );
    let before = h.raw_bytes().expect("the storage claims raw bytes");
    assert!(
        before.windows(marker.len()).any(|w| w == marker),
        "the scan cannot see a pending body: the seam is blind"
    );
    s.mark_handed_off(row).await.expect("hand off");
    let after = h.raw_bytes().expect("the storage claims raw bytes");
    assert!(
        !after.windows(marker.len()).any(|w| w == marker),
        "the body marker is still in the storage bytes"
    );
    true
}

// ---------------------------------------------------------------------------------------
// The cursor store contract (HK-P2)
// ---------------------------------------------------------------------------------------

/// The storage of one cursor store under the contract (as [`Reopen`] for deliveries).
pub trait CursorReopen: Send + Sync {
    /// Opens (or reopens, as a restart) the store.
    fn open(&self) -> Arc<dyn crate::poll::CursorStore>;

    /// Makes the next `n` commits fail with [`StoreError::Unavailable`], recording nothing.
    /// Returns `false` when the storage has no such seam (the case is then reported skipped).
    fn fail_next_commits(&self, n: u32) -> bool {
        let _ = n;
        false
    }
}

struct MemoryCursorHarness(crate::poll::MemoryCursorStorage);

impl CursorReopen for MemoryCursorHarness {
    fn open(&self) -> Arc<dyn crate::poll::CursorStore> {
        Arc::new(self.0.open())
    }

    fn fail_next_commits(&self, n: u32) -> bool {
        self.0.fail_next_commits(n);
        true
    }
}

/// Runs the cursor contract on the in-memory store.
pub async fn run_memory_cursor_contract() -> ContractReport {
    run_cursor_contract(|| Box::new(MemoryCursorHarness(crate::poll::MemoryCursorStorage::new())))
        .await
}

/// The cursor store contract: every store of cursors must pass it. Cases, each panicking with
/// its name on failure: `cursor::empty_is_none`, `cursor::commit_then_load`,
/// `cursor::commit_replaces`, `cursor::isolated_per_connection_and_trigger`,
/// `cursor::survives_restart`, `cursor::failed_commit_keeps_old_value` (needs the failure seam).
///
/// # Panics
///
/// When a case fails.
pub async fn run_cursor_contract(make: impl Fn() -> Box<dyn CursorReopen>) -> ContractReport {
    use crate::poll::Cursor;
    use crate::types::TriggerName;
    let mut report = ContractReport::default();
    let c = |s: &str| ConnectionId::parse(s).expect("connection");
    let tr = |s: &str| TriggerName::parse(s).expect("trigger");
    let cur = |s: &str| Cursor::parse(s).expect("cursor");

    let h = make();
    let s = h.open();
    assert_eq!(
        s.load(&c("shop"), &tr("orders")).await,
        Ok(None),
        "cursor::empty_is_none"
    );
    report.record("cursor::empty_is_none", true);

    s.commit(&c("shop"), &tr("orders"), cur("2026-11-19T10:00:00Z"))
        .await
        .expect("cursor::commit_then_load");
    assert_eq!(
        s.load(&c("shop"), &tr("orders")).await,
        Ok(Some(cur("2026-11-19T10:00:00Z"))),
        "cursor::commit_then_load"
    );
    report.record("cursor::commit_then_load", true);

    s.commit(&c("shop"), &tr("orders"), cur("2026-11-19T11:00:00Z"))
        .await
        .expect("cursor::commit_replaces");
    s.commit(&c("shop"), &tr("orders"), cur("2026-11-19T11:00:00Z"))
        .await
        .expect("cursor::commit_replaces (same value)");
    assert_eq!(
        s.load(&c("shop"), &tr("orders")).await,
        Ok(Some(cur("2026-11-19T11:00:00Z"))),
        "cursor::commit_replaces"
    );
    report.record("cursor::commit_replaces", true);

    assert_eq!(
        s.load(&c("other"), &tr("orders")).await,
        Ok(None),
        "cursor::isolated (connection)"
    );
    assert_eq!(
        s.load(&c("shop"), &tr("refunds")).await,
        Ok(None),
        "cursor::isolated (trigger)"
    );
    report.record("cursor::isolated_per_connection_and_trigger", true);

    let restarted = h.open();
    assert_eq!(
        restarted.load(&c("shop"), &tr("orders")).await,
        Ok(Some(cur("2026-11-19T11:00:00Z"))),
        "cursor::survives_restart"
    );
    report.record("cursor::survives_restart", true);

    if h.fail_next_commits(1) {
        let s = h.open();
        assert_eq!(
            s.commit(&c("shop"), &tr("orders"), cur("2026-11-19T12:00:00Z"))
                .await,
            Err(StoreError::Unavailable),
            "cursor::failed_commit_keeps_old_value"
        );
        assert_eq!(
            s.load(&c("shop"), &tr("orders")).await,
            Ok(Some(cur("2026-11-19T11:00:00Z"))),
            "cursor::failed_commit_keeps_old_value"
        );
        report.record("cursor::failed_commit_keeps_old_value", true);
    } else {
        report.record("cursor::failed_commit_keeps_old_value", false);
    }
    report
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::SystemTime;

    use reyin_flow::BoxFuture;

    use super::*;
    use crate::inbound::{MemoryStore, StoredDelivery};

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn memory_store_passes_the_contract_and_skips_nothing() {
        let report = super::run_memory_contract().await;
        report.assert_nothing_skipped();
        assert!(report.run.len() >= 20, "{:?}", report.run);
        for name in [
            "drop_from_handed_off",
            "get_unknown_row_is_none",
            "purge_bodies_counts_what_it_removes",
            "expire_pending_drops_bodies",
            "store_failure_records_nothing",
            "planted_marker_absent_after_hand_off",
        ] {
            assert!(report.run.contains(&name), "{name} did not run");
        }
    }

    /// A storage that claims nothing: the suite runs and reports the skipped cases.
    struct Bare(MemoryHarnessLike);
    type MemoryHarnessLike = MemoryStorage;
    impl Reopen for Bare {
        fn open(&self) -> Arc<dyn DeliveryStore> {
            Arc::new(self.0.open())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_storage_without_seams_shows_its_skips() {
        let report = run_delivery_store_contract(|| Box::new(Bare(MemoryStorage::new()))).await;
        assert_eq!(
            report.skipped,
            [
                "store_failure_records_nothing",
                "purge_bodies_counts_what_it_removes",
                "planted_marker_absent_after_hand_off"
            ]
        );
        let caught = std::panic::catch_unwind(|| report.assert_nothing_skipped());
        assert!(caught.is_err(), "a skip is a visible failure when asked");
    }

    // ---- mutant stores: each MUST fail the suite -------------------------------------------

    #[derive(Clone, Copy, Debug)]
    enum Mutant {
        NoopPurgeBodies,
        AckBeforeCommit,
        LosesRowOnFailure,
        DedupeOff,
        NoExpiry,
    }

    struct Mutated {
        inner: MemoryStore,
        mode: Mutant,
        n: AtomicU64,
    }

    impl DeliveryStore for Mutated {
        fn accept<'a>(
            &'a self,
            mut d: InboundDelivery,
            c: AcceptContext,
        ) -> BoxFuture<'a, Result<Accepted, StoreError>> {
            Box::pin(async move {
                match self.mode {
                    Mutant::AckBeforeCommit => {
                        // Answers New and never writes.
                        Ok(Accepted::New {
                            row: self.n.fetch_add(1, Ordering::SeqCst) + 1,
                            delivery_id: d.delivery_id,
                        })
                    }
                    Mutant::DedupeOff => {
                        d.dedupe_key =
                            format!("{}#{}", d.dedupe_key, self.n.fetch_add(1, Ordering::SeqCst));
                        self.inner.accept(d, c).await
                    }
                    Mutant::LosesRowOnFailure => {
                        let r = self.inner.accept(d, c).await;
                        if r.is_err()
                            && let Some(p) = self.inner.pending(1).await?.first()
                        {
                            self.inner.mark_handed_off(p.row).await?;
                        }
                        r
                    }
                    _ => self.inner.accept(d, c).await,
                }
            })
        }
        fn pending<'a>(
            &'a self,
            n: usize,
        ) -> BoxFuture<'a, Result<Vec<StoredDelivery>, StoreError>> {
            self.inner.pending(n)
        }
        fn mark_handed_off<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<(), StoreError>> {
            self.inner.mark_handed_off(row)
        }
        fn mark_dropped<'a>(
            &'a self,
            row: u64,
            r: DropReason,
        ) -> BoxFuture<'a, Result<(), StoreError>> {
            self.inner.mark_dropped(row, r)
        }
        fn mark_done<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<(), StoreError>> {
            self.inner.mark_done(row)
        }
        fn get<'a>(
            &'a self,
            row: u64,
        ) -> BoxFuture<'a, Result<Option<StoredDelivery>, StoreError>> {
            self.inner.get(row)
        }
        fn pending_count<'a>(&'a self) -> BoxFuture<'a, Result<u64, StoreError>> {
            self.inner.pending_count()
        }
        fn purge_bodies<'a>(
            &'a self,
            before: SystemTime,
        ) -> BoxFuture<'a, Result<u64, StoreError>> {
            match self.mode {
                Mutant::NoopPurgeBodies => Box::pin(async { Ok(0) }),
                _ => self.inner.purge_bodies(before),
            }
        }
        fn expire_pending<'a>(
            &'a self,
            before: SystemTime,
        ) -> BoxFuture<'a, Result<u64, StoreError>> {
            match self.mode {
                Mutant::NoExpiry => Box::pin(async { Ok(0) }),
                _ => self.inner.expire_pending(before),
            }
        }
        fn purge_before<'a>(
            &'a self,
            before: SystemTime,
        ) -> BoxFuture<'a, Result<u64, StoreError>> {
            self.inner.purge_before(before)
        }
    }

    struct MutantHarness {
        storage: MemoryStorage,
        mode: Mutant,
        last: std::sync::Mutex<Option<MemoryStore>>,
    }

    impl Reopen for MutantHarness {
        fn open(&self) -> Arc<dyn DeliveryStore> {
            let inner = self.storage.open();
            *self.last.lock().unwrap() = Some(inner.clone());
            Arc::new(Mutated {
                inner,
                mode: self.mode,
                n: AtomicU64::new(0),
            })
        }
        fn seams(&self) -> Seams {
            Seams {
                fail_injection: true,
                raw_bytes: false,
                plant_body: true,
            }
        }
        fn fail_next_accepts(&self, n: u32) -> bool {
            self.last.lock().unwrap().as_ref().is_some_and(|s| {
                s.fail_next_accepts(n);
                true
            })
        }
        fn plant_body(&self, row: u64, body: &[u8]) -> bool {
            self.storage.plant_body(row, body)
        }
    }

    async fn suite_fails_for(mode: Mutant) -> bool {
        let handle = tokio::spawn(async move {
            run_delivery_store_contract(move || {
                Box::new(MutantHarness {
                    storage: MemoryStorage::new(),
                    mode,
                    last: std::sync::Mutex::new(None),
                })
            })
            .await
        });
        handle.await.is_err()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mutant_stores_fail_the_suite() {
        // The default hook would print each expected panic; keep the output readable.
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let mut survivors = Vec::new();
        for mode in [
            Mutant::NoopPurgeBodies,
            Mutant::AckBeforeCommit,
            Mutant::LosesRowOnFailure,
            Mutant::DedupeOff,
            Mutant::NoExpiry,
        ] {
            if !suite_fails_for(mode).await {
                survivors.push(mode);
            }
        }
        std::panic::set_hook(hook);
        assert!(
            survivors.is_empty(),
            "the suite passed broken stores: {survivors:?}"
        );
    }
}
