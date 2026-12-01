//! The hand-off of durable deliveries to the engine (HK-I7, HK-I10): `Busy` never leaves the
//! process as a status, a restart or a crash re-feeds a row with the same key, bodies go at
//! hand-off, and the retention sweep removes keys after the TTL.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use reyin_flow::testing::{ManualClock, RecordingSink};
use reyin_flow::{
    BoxFuture, Clock, Delivery, DeliveryOutcome, FlowError, FlowId, Timestamp, TriggerSink,
};
use reyin_hooks::inbound::{
    AcceptContext, Accepted, DeliveryKind, DeliveryState, DeliveryStore, DropReason, HandOff,
    InboundDelivery, MemoryStorage, MemoryStore, REFEED_GRACE, RefeedGate, Retention, StoreError,
    StoredDelivery, sweep, sweep_gated,
};
use reyin_hooks::testkit::{ctx, delivery};

fn ok(outcome: DeliveryOutcome) -> Result<Vec<Delivery>, FlowError> {
    Ok(vec![Delivery::new(
        FlowId::parse("print-orders").unwrap(),
        1,
        outcome,
        Timestamp::from_millis(0),
    )])
}

fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(Timestamp::from_millis(1_700_000_000_000)))
}

async fn put(store: &dyn DeliveryStore, key: &str, body: &[u8]) -> u64 {
    match store
        .accept(delivery("shop", key, key, body, 0), ctx(0, 100))
        .await
        .unwrap()
    {
        Accepted::New { row, .. } => row,
        _ => panic!("duplicate"),
    }
}

#[tokio::test]
async fn busy_after_2xx_redelivers_once() {
    let store = Arc::new(MemoryStore::new());
    let row = put(&*store, "k1", br#"{"id":1}"#).await;
    let sink = Arc::new(RecordingSink::new());
    sink.push_result(Err(FlowError::Busy { retry_after: None }));
    sink.push_result(ok(DeliveryOutcome::Busy));
    sink.push_result(ok(DeliveryOutcome::Accepted));
    let h = HandOff::new(store.clone(), sink.clone(), clock());
    // Busy as an error, then Busy as an outcome: the row stays pending, no body is lost.
    assert_eq!(h.run_once().await.unwrap().deferred, 1);
    assert_eq!(h.run_once().await.unwrap().deferred, 1);
    let r = store.get(row).await.unwrap().unwrap();
    assert_eq!(r.delivery.state, DeliveryState::Pending);
    assert!(r.delivery.body.is_some());
    let rep = h.run_once().await.unwrap();
    assert_eq!((rep.handed_off, rep.deferred), (1, 0));
    let r = store.get(row).await.unwrap().unwrap();
    assert_eq!(r.delivery.state, DeliveryState::HandedOff);
    assert!(r.delivery.body.is_none(), "body_deleted_after_hand_off");
    // Exactly one hand-off: nothing more is offered.
    assert_eq!(h.run_once().await.unwrap(), Default::default());
    let events = sink.events();
    assert_eq!(events.len(), 3, "offered three times, handed off once");
    assert!(
        events
            .iter()
            .all(|e| e.dedupe_key.as_deref() == Some("shop:k1"))
    );
    assert!(
        events
            .iter()
            .all(|e| e.topic.as_deref() == Some("orders/paid"))
    );
    assert!(events.iter().all(|e| e.untrusted_values));
}

#[tokio::test]
async fn restart_refeeds_pending_exactly_once() {
    let storage = MemoryStorage::new();
    let row = put(&storage.open(), "k1", br#"{"id":1}"#).await;
    put(&storage.open(), "k2", br#"{"id":2}"#).await;
    // The process stops with both rows pending; a new one re-feeds them in order.
    let sink = Arc::new(RecordingSink::new());
    let h = HandOff::new(Arc::new(storage.open()), sink.clone(), clock());
    sink.push_result(ok(DeliveryOutcome::Accepted));
    sink.push_result(ok(DeliveryOutcome::Duplicate));
    let rep = h.run_once().await.unwrap();
    assert_eq!(rep.handed_off, 2);
    let keys: Vec<_> = sink
        .events()
        .iter()
        .map(|e| e.dedupe_key.clone().unwrap())
        .collect();
    assert_eq!(keys, ["shop:k1", "shop:k2"]);
    // Another restart finds nothing to feed.
    let again = HandOff::new(Arc::new(storage.open()), sink.clone(), clock());
    assert_eq!(again.run_once().await.unwrap().handed_off, 0);
    assert_eq!(sink.events().len(), 2);
    let r = storage.open().get(row).await.unwrap().unwrap();
    assert_eq!(r.delivery.state, DeliveryState::HandedOff);
}

/// A store that fails `mark_handed_off` once: the crash between the engine's claim and the
/// move to `handed_off`.
struct CrashOnce {
    inner: MemoryStore,
    crashes: AtomicU32,
}

impl DeliveryStore for CrashOnce {
    fn accept<'a>(
        &'a self,
        d: InboundDelivery,
        c: AcceptContext,
    ) -> BoxFuture<'a, Result<Accepted, StoreError>> {
        self.inner.accept(d, c)
    }
    fn pending<'a>(&'a self, n: usize) -> BoxFuture<'a, Result<Vec<StoredDelivery>, StoreError>> {
        self.inner.pending(n)
    }
    fn mark_handed_off<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            if self.crashes.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(StoreError::Unavailable);
            }
            self.inner.mark_handed_off(row).await
        })
    }
    fn mark_dropped<'a>(
        &'a self,
        row: u64,
        r: DropReason,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.inner.mark_dropped(row, r)
    }
    fn get<'a>(&'a self, row: u64) -> BoxFuture<'a, Result<Option<StoredDelivery>, StoreError>> {
        self.inner.get(row)
    }
}

#[tokio::test]
async fn crash_between_claim_and_run() {
    let store = Arc::new(CrashOnce {
        inner: MemoryStore::new(),
        crashes: AtomicU32::new(0),
    });
    let row = put(&*store, "k1", br#"{"id":1}"#).await;
    let sink = Arc::new(RecordingSink::new());
    // The engine claims the key on the first offer and answers `Duplicate` on the second:
    // the run exists once.
    sink.push_result(ok(DeliveryOutcome::Accepted));
    sink.push_result(ok(DeliveryOutcome::Duplicate));
    let h = HandOff::new(store.clone(), sink.clone(), clock());
    assert_eq!(h.run_once().await.unwrap().deferred, 1);
    assert_eq!(
        store.get(row).await.unwrap().unwrap().delivery.state,
        DeliveryState::Pending
    );
    assert_eq!(h.run_once().await.unwrap().handed_off, 1);
    let events = sink.events();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0].dedupe_key, events[1].dedupe_key,
        "the same key: the claim dedupes"
    );
    assert_eq!(h.run_once().await.unwrap(), Default::default());
}

#[tokio::test]
async fn disabled_no_flow_and_bad_payloads_are_dropped_not_replayed() {
    let store = Arc::new(MemoryStore::new());
    let a = put(&*store, "a", br#"{"id":1}"#).await;
    let b = put(&*store, "b", br#"{"id":2}"#).await;
    let c = put(&*store, "c", b"not json").await;
    let d = put(&*store, "d", br#"{"id":4}"#).await;
    let sink = Arc::new(RecordingSink::new());
    sink.push_result(ok(DeliveryOutcome::Disabled));
    sink.push_result(Ok(Vec::new()));
    // `c` is dropped before the engine is asked; `d` is accepted.
    sink.push_result(ok(DeliveryOutcome::Accepted));
    let h = HandOff::new(store.clone(), sink.clone(), clock());
    let rep = h.run_once().await.unwrap();
    assert_eq!((rep.handed_off, rep.dropped), (1, 3));
    let st = |row| {
        let s = store.clone();
        async move { s.get(row).await.unwrap().unwrap().delivery }
    };
    assert_eq!(
        st(a).await.state,
        DeliveryState::Dropped(DropReason::Disabled)
    );
    assert_eq!(
        st(b).await.state,
        DeliveryState::Dropped(DropReason::NoFlow)
    );
    assert_eq!(
        st(c).await.state,
        DeliveryState::Dropped(DropReason::BadPayload)
    );
    assert_eq!(st(d).await.state, DeliveryState::HandedOff);
    assert!(st(a).await.body.is_none());
    assert_eq!(sink.events().len(), 3);
}

#[tokio::test]
async fn a_hint_is_offered_without_a_payload_and_order_is_kept_on_busy() {
    let store = Arc::new(MemoryStore::new());
    let mut hint = delivery("shop", "h1", "h1", b"", 0);
    hint.kind = DeliveryKind::Hint;
    hint.body = None;
    store.accept(hint, ctx(0, 10)).await.unwrap();
    put(&*store, "k2", br#"{"id":2}"#).await;
    let sink = Arc::new(RecordingSink::new());
    sink.push_result(Err(FlowError::Draining));
    let h = HandOff::new(store.clone(), sink.clone(), clock());
    // The first row is refused: the pass stops, so the second is not offered ahead of it.
    let rep = h.run_once().await.unwrap();
    assert_eq!(rep.deferred, 1);
    assert_eq!(sink.events().len(), 1);
    sink.push_result(ok(DeliveryOutcome::Accepted));
    sink.push_result(ok(DeliveryOutcome::Accepted));
    assert_eq!(h.run_once().await.unwrap().handed_off, 2);
    let ev = sink.events();
    assert_eq!(ev[0].payload, serde_json::json!({}));
    assert_eq!(
        ev[0]
            .dedupe_key
            .as_deref()
            .map(|k| k.starts_with("shop:h1")),
        Some(true)
    );
}

#[tokio::test]
async fn unknown_alias_is_dropped() {
    let store = Arc::new(MemoryStore::new());
    let row = match store
        .accept(delivery("under_score", "k", "k", br#"{}"#, 0), ctx(0, 10))
        .await
        .unwrap()
    {
        Accepted::New { row, .. } => row,
        _ => unreachable!(),
    };
    let sink = Arc::new(RecordingSink::new());
    let h = HandOff::new(store.clone(), sink.clone(), clock());
    assert_eq!(h.run_once().await.unwrap().dropped, 1);
    assert_eq!(
        store.get(row).await.unwrap().unwrap().delivery.state,
        DeliveryState::Dropped(DropReason::UnknownConnection)
    );
    assert!(sink.events().is_empty());
}

#[tokio::test]
async fn run_loop_backs_off_one_second_doubling() {
    let store = Arc::new(MemoryStore::new());
    put(&*store, "k1", br#"{"id":1}"#).await;
    let clk = clock();
    let sink = Arc::new(RecordingSink::new());
    for _ in 0..4 {
        sink.push_result(Err(FlowError::Busy { retry_after: None }));
    }
    let h = Arc::new(HandOff::new(
        store.clone(),
        sink.clone() as Arc<dyn TriggerSink>,
        clk.clone(),
    ));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let h2 = h.clone();
    let task = tokio::spawn(async move {
        h2.run(Duration::from_secs(5), async {
            let _ = rx.await;
        })
        .await;
    });
    async fn until(sink: &RecordingSink, n: usize) {
        for _ in 0..1000 {
            if sink.events().len() >= n {
                return;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("events never reached {n}");
    }
    until(&sink, 1).await;
    for (i, wait) in [1_u64, 2, 4].into_iter().enumerate() {
        // Not before the wait is over.
        clk.advance(Duration::from_secs(wait) - Duration::from_millis(1));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(sink.events().len(), i + 1, "retried too early");
        clk.advance(Duration::from_millis(1));
        until(&sink, i + 2).await;
    }
    let _ = tx.send(());
    task.await.unwrap();
}

#[tokio::test]
async fn sweep_applies_the_ttl_and_spares_pending() {
    let store = MemoryStore::new();
    let clk = ManualClock::new(Timestamp::from_millis(1_700_000_000_000));
    let t0 = ctx(0, 10).now;
    // Rows stamped at the clock's start.
    let mk = |key: &str| {
        let mut d = delivery("shop", key, key, b"{}", 0);
        d.received_at = std::time::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000);
        d
    };
    let _ = t0;
    let ctx_at = |c: &ManualClock| AcceptContext {
        now: std::time::UNIX_EPOCH + Duration::from_millis(c.now().as_millis() as u64),
        dedupe_ttl: Retention::default().dedupe_ttl,
        max_pending: 10,
        max_pending_per_connection: 10,
    };
    let Accepted::New { row: done, .. } = store.accept(mk("done"), ctx_at(&clk)).await.unwrap()
    else {
        panic!()
    };
    store.accept(mk("pend"), ctx_at(&clk)).await.unwrap();
    store.mark_handed_off(done).await.unwrap();
    let r = Retention::default();
    sweep(&store, &clk, &r).await;
    assert!(store.get(done).await.unwrap().is_some(), "inside the TTL");
    assert_eq!(
        store.pending_count().await.unwrap(),
        1,
        "a young pending row is spared"
    );
    clk.advance(Duration::from_secs(7 * 24 * 3600 + 1));
    sweep(&store, &clk, &r).await;
    assert!(
        store.get(done).await.unwrap().is_none(),
        "key and row gone after the TTL"
    );
    // A row that stayed pending past the retention limit was dropped as expired (HK-I10).
    assert_eq!(store.pending_count().await.unwrap(), 0);
}

#[tokio::test]
async fn one_busy_connection_does_not_hold_up_the_others() {
    let store = Arc::new(MemoryStore::new());
    let a1 = put(&*store, "a1", br#"{"id":1}"#).await; // connection "shop"
    let a2 = put(&*store, "a2", br#"{"id":2}"#).await;
    let other = match store
        .accept(delivery("woo", "w1", "w1", br#"{"id":3}"#, 0), ctx(0, 100))
        .await
        .unwrap()
    {
        Accepted::New { row, .. } => row,
        _ => unreachable!(),
    };
    let sink = Arc::new(RecordingSink::new());
    sink.push_result(Err(FlowError::Busy { retry_after: None })); // shop a1: refused
    sink.push_result(ok(DeliveryOutcome::Accepted)); // woo w1
    let h = HandOff::new(store.clone(), sink.clone(), clock());
    let rep = h.run_once().await.unwrap();
    assert_eq!((rep.handed_off, rep.deferred), (1, 1));
    let state = |row| {
        let s = store.clone();
        async move { s.get(row).await.unwrap().unwrap().delivery.state }
    };
    assert_eq!(state(other).await, DeliveryState::HandedOff);
    // The refused connection keeps its order: a2 was not offered ahead of a1.
    assert_eq!(state(a1).await, DeliveryState::Pending);
    assert_eq!(state(a2).await, DeliveryState::Pending);
    assert_eq!(sink.events().len(), 2);
}

#[tokio::test]
async fn a_pending_body_does_not_outlive_the_retention_limit() {
    // HK-I10: even a delivery that was never handed off loses its body after the limit.
    let store = MemoryStore::new();
    let clk = ManualClock::new(Timestamp::from_millis(1_700_000_000_000));
    let mut d = delivery("shop", "stuck", "stuck", br#"{"name":"Ada"}"#, 0);
    d.received_at = std::time::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000);
    let ctx_now = AcceptContext {
        now: d.received_at,
        dedupe_ttl: Retention::default().dedupe_ttl,
        max_pending: 10,
        max_pending_per_connection: 10,
    };
    let Accepted::New { row, .. } = store.accept(d, ctx_now).await.unwrap() else {
        panic!()
    };
    let r = Retention::default();
    clk.advance(Duration::from_secs(24 * 3600 - 1));
    sweep(&store, &clk, &r).await;
    assert!(
        store
            .get(row)
            .await
            .unwrap()
            .unwrap()
            .delivery
            .body
            .is_some()
    );
    clk.advance(Duration::from_secs(2));
    sweep(&store, &clk, &r).await;
    let got = store.get(row).await.unwrap().unwrap().delivery;
    assert!(got.body.is_none(), "body gone after 24 hours");
    assert_eq!(got.state, DeliveryState::Dropped(DropReason::Expired));
    assert!(store.pending(10).await.unwrap().is_empty());
}

#[tokio::test]
async fn expiry_waits_for_the_first_refeed_after_a_restart() {
    // The process was down longer than the retention: the row is already "old" at start.
    let store = Arc::new(MemoryStore::new());
    let clk = clock();
    let mut d = delivery("shop", "old", "old", br#"{"id":9}"#, 0);
    d.received_at = std::time::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000);
    let ctx_at = AcceptContext {
        now: d.received_at,
        dedupe_ttl: Retention::default().dedupe_ttl,
        max_pending: 10,
        max_pending_per_connection: 10,
    };
    let Accepted::New { row, .. } = store.accept(d, ctx_at).await.unwrap() else {
        panic!()
    };
    clk.advance(Duration::from_secs(25 * 3600));
    let r = Retention::default();
    let gate = RefeedGate::new();
    // Closed gate: the sweep keeps the row and its body.
    sweep_gated(&*store, &*clk, &r, &gate).await;
    let got = store.get(row).await.unwrap().unwrap().delivery;
    assert_eq!(got.state, DeliveryState::Pending);
    assert!(got.body.is_some());
    // The hand-off offers it; with the gate wired, the pass opens it.
    let sink = Arc::new(RecordingSink::new());
    sink.push_result(ok(DeliveryOutcome::Accepted));
    let h = HandOff::new(store.clone(), sink.clone(), clk.clone()).with_gate(gate.clone());
    assert_eq!(h.run_once().await.unwrap().handed_off, 1);
    assert!(gate.is_open());
    assert_eq!(
        sink.events().len(),
        1,
        "it was re-fed before anything expired"
    );
    assert_eq!(
        store.get(row).await.unwrap().unwrap().delivery.state,
        DeliveryState::HandedOff
    );
}

#[tokio::test]
async fn a_gate_nobody_opens_gives_way_after_the_grace() {
    // A host that never wires a hand-off must still lose its bodies on time.
    let store = MemoryStore::new();
    let clk = clock();
    let mut d = delivery("shop", "stuck", "stuck", br#"{"id":9}"#, 0);
    d.received_at = std::time::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000);
    let ctx_at = AcceptContext {
        now: d.received_at,
        dedupe_ttl: Retention::default().dedupe_ttl,
        max_pending: 10,
        max_pending_per_connection: 10,
    };
    let Accepted::New { row, .. } = store.accept(d, ctx_at).await.unwrap() else {
        panic!()
    };
    clk.advance(Duration::from_secs(25 * 3600));
    let r = Retention::default();
    let gate = RefeedGate::new();
    sweep_gated(&store, &*clk, &r, &gate).await;
    assert_eq!(
        store.pending_count().await.unwrap(),
        1,
        "first sweep: shielded"
    );
    clk.advance(REFEED_GRACE - Duration::from_secs(1));
    sweep_gated(&store, &*clk, &r, &gate).await;
    assert_eq!(store.pending_count().await.unwrap(), 1, "inside the grace");
    clk.advance(Duration::from_secs(2));
    sweep_gated(&store, &*clk, &r, &gate).await;
    let got = store.get(row).await.unwrap().unwrap().delivery;
    assert_eq!(got.state, DeliveryState::Dropped(DropReason::Expired));
    assert!(got.body.is_none());
}

// The kill switch answers before any claim, so a row offered while
// it is on keeps its body and is offered again after the resume. Mutation checked: treating
// `Paused` as handled (the old behaviour) fails this loop.
#[tokio::test]
async fn paused_deliveries_keep_their_body_until_resumed() {
    let store = Arc::new(MemoryStore::new());
    let row = put(&*store, "k1", br#"{"id":1}"#).await;
    let sink = Arc::new(RecordingSink::new());
    sink.push_result(ok(DeliveryOutcome::Paused));
    sink.push_result(ok(DeliveryOutcome::Paused));
    sink.push_result(ok(DeliveryOutcome::Accepted));
    let h = HandOff::new(store.clone(), sink.clone(), clock());
    for _ in 0..2 {
        let rep = h.run_once().await.unwrap();
        assert_eq!((rep.handed_off, rep.deferred), (0, 1));
        let r = store.get(row).await.unwrap().unwrap();
        assert_eq!(r.delivery.state, DeliveryState::Pending);
        assert!(r.delivery.body.is_some(), "the body was cleared");
    }
    let rep = h.run_once().await.unwrap();
    assert_eq!((rep.handed_off, rep.deferred), (1, 0));
    let r = store.get(row).await.unwrap().unwrap();
    assert_eq!(r.delivery.state, DeliveryState::HandedOff);
    assert!(r.delivery.body.is_none());
}

// P-M1: a quarantined connection's delivery is recorded as dropped(quarantined)
// with the body cleared, so it cannot fill the shared pending set. Mutation checked: keeping
// the row pending (the previous behaviour) fails the state and body assertions.
#[tokio::test]
async fn quarantined_deliveries_are_dropped_with_the_body_cleared() {
    let store = Arc::new(MemoryStore::new());
    let row = put(&*store, "k1", br#"{"id":1}"#).await;
    let sink = Arc::new(RecordingSink::new());
    sink.push_result(ok(DeliveryOutcome::Quarantined));
    let h = HandOff::new(store.clone(), sink, clock());
    let rep = h.run_once().await.unwrap();
    assert_eq!((rep.dropped, rep.deferred), (1, 0));
    let r = store.get(row).await.unwrap().unwrap();
    assert_eq!(
        r.delivery.state,
        DeliveryState::Dropped(DropReason::Quarantined)
    );
    assert!(r.delivery.body.is_none());
    assert!(store.pending(10).await.unwrap().is_empty());
}

// P-M1: one connection that holds rows (a paused engine) fills only its own share of the
// pending set; another connection is still accepted, and a duplicate still gets its answer.
#[tokio::test]
async fn one_connection_cannot_fill_the_pending_set_of_the_others() {
    let store = MemoryStore::new();
    let ctx = |secs| AcceptContext {
        max_pending_per_connection: 3,
        ..ctx(secs, 10)
    };
    for i in 0..3 {
        let k = format!("flood{i}");
        let d = delivery("noisy", &k, &k, b"{}", 0);
        assert!(matches!(
            store.accept(d, ctx(0)).await.unwrap(),
            Accepted::New { .. }
        ));
    }
    let over = delivery("noisy", "flood3", "flood3", b"{}", 0);
    assert_eq!(
        store.accept(over, ctx(0)).await.unwrap_err(),
        StoreError::Full
    );
    // The others are untouched.
    for i in 0..3 {
        let k = format!("calm{i}");
        let d = delivery("calm", &k, &k, b"{}", 0);
        assert!(
            matches!(store.accept(d, ctx(0)).await.unwrap(), Accepted::New { .. }),
            "calm connection {i} was refused"
        );
    }
    // A redelivery of a held row is a duplicate, not a refusal.
    let again = delivery("noisy", "flood0", "flood0", b"{}", 0);
    assert!(matches!(
        store.accept(again, ctx(0)).await.unwrap(),
        Accepted::Duplicate { .. }
    ));
}
