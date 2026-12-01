//! The clock, the random source, the cancel token, the print port fake, trigger events,
//! the in-memory flow store, the sink and the action fake.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use reyin_flow::ports::payload_fits;
use reyin_flow::testing::{
    FakeAction, FakeOutcome, FakePrintPort, ManualClock, MemoryFlowStore, RecordingSink, SeededRng,
    block_on,
};
use reyin_flow::{
    ActionError, ActionErrorCode, ActionExecutor, Actor, Alias, AuditFilter, AuditKind, BatchKey,
    BatchState, CancelSource, CancelToken, Clock, Delivery, DeliveryOutcome, EventError,
    EventSource, EventVersion, FlowError, FlowId, FlowStore, IdemKey, Label, PrintError, PrintPort,
    PrintRequest, Rng, RunId, RunMode, StepContext, StepId, StoreError, SystemClock, SystemRng,
    Timestamp, TriggerEvent, TriggerKind, TriggerSink, limits, parse_flow,
};
use serde_json::{Map, Value, json};

struct Counter(AtomicUsize);
impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn manual_clock_wakes_in_deadline_order() {
    let c = ManualClock::new(Timestamp::from_millis(1_000));
    assert_eq!(c.now().as_millis(), 1_000);
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let wakes: Vec<_> = [30u64, 10, 20, 10]
        .iter()
        .map(|_| Arc::new(Counter(AtomicUsize::new(0))))
        .collect();
    let mut futs: Vec<_> = [30u64, 10, 20, 10]
        .iter()
        .map(|s| Box::pin(c.sleep(Duration::from_secs(*s))))
        .collect();
    assert_eq!(c.sleepers(), 4);
    for (f, w) in futs.iter_mut().zip(&wakes) {
        let waker = Waker::from(Arc::clone(w));
        assert!(
            f.as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
    }
    // Nothing is due yet.
    assert_eq!(c.advance(Duration::from_secs(9)), 0);
    assert_eq!(c.now().as_millis(), 10_000);
    // Two sleepers of 10 s wake, then the 20 s one, then the 30 s one.
    assert_eq!(c.advance(Duration::from_secs(1)), 2);
    for (i, w) in wakes.iter().enumerate() {
        if w.0.load(Ordering::SeqCst) > 0 {
            order.lock().unwrap().push(i);
        }
    }
    assert_eq!(*order.lock().unwrap(), vec![1, 3]);
    assert_eq!(c.advance(Duration::from_secs(10)), 1);
    assert_eq!(c.advance(Duration::from_secs(100)), 1);
    assert_eq!(c.sleepers(), 0);
    for f in &mut futs {
        let waker = Waker::from(Arc::new(Counter(AtomicUsize::new(0))));
        assert!(f.as_mut().poll(&mut Context::from_waker(&waker)).is_ready());
    }
    assert_eq!(c.monotonic(), Duration::from_secs(120));
}

#[test]
fn manual_clock_dropped_sleep_leaves_nothing_and_zero_is_ready() {
    let c = ManualClock::new(Timestamp::from_millis(0));
    drop(c.sleep(Duration::from_secs(5)));
    assert_eq!(c.sleepers(), 0);
    block_on(c.sleep(Duration::ZERO));
    // A sleep made before `advance` finishes after it, even on another thread.
    let f = c.sleep(Duration::from_secs(3));
    std::thread::scope(|sc| {
        let h = sc.spawn(|| block_on(f));
        while c.sleepers() > 0 {
            c.advance(Duration::from_secs(1));
            std::thread::yield_now();
        }
        h.join().unwrap();
    });
}

#[test]
fn seeded_rng_repeats_and_system_rng_varies() {
    let a = SeededRng::new(7);
    let b = SeededRng::new(7);
    let xs: Vec<u64> = (0..8).map(|_| a.next_u64()).collect();
    let ys: Vec<u64> = (0..8).map(|_| b.next_u64()).collect();
    assert_eq!(xs, ys);
    assert_ne!(
        xs,
        (0..8)
            .map(|_| SeededRng::new(8).next_u64())
            .collect::<Vec<_>>()
    );
    let r = SystemRng::new();
    let v: std::collections::HashSet<u64> = (0..64).map(|_| r.next_u64()).collect();
    assert!(v.len() > 60);
}

#[tokio::test]
async fn system_clock_sleeps_and_is_monotonic() {
    let c = SystemClock::new();
    let (t0, m0) = (c.now(), c.monotonic());
    c.sleep(Duration::from_millis(5)).await;
    assert!(c.monotonic() >= m0 + Duration::from_millis(5));
    assert!(c.now() >= t0);
    assert!(t0.as_millis() > 1_600_000_000_000);
}

#[test]
fn timestamp_arithmetic_saturates() {
    let t = Timestamp::from_millis(i64::MAX - 1);
    assert_eq!(
        t.saturating_add(Duration::from_secs(10)).as_millis(),
        i64::MAX
    );
    assert_eq!(
        Timestamp::from_millis(5)
            .saturating_sub(Duration::from_millis(7))
            .as_millis(),
        -2
    );
    assert_eq!(
        Timestamp::from_millis(i64::MIN)
            .saturating_sub(Duration::MAX)
            .as_millis(),
        i64::MIN
    );
}

#[test]
fn cancel_token_wakes_on_cancel() {
    let (src, tok) = CancelSource::new();
    assert!(!tok.is_cancelled());
    let t2 = src.token();
    let h = std::thread::spawn(move || block_on(t2.cancelled()));
    std::thread::sleep(Duration::from_millis(10));
    src.cancel();
    src.cancel();
    h.join().unwrap();
    assert!(tok.is_cancelled());
    block_on(tok.cancelled());
}

#[test]
fn cancel_token_never_ends_when_nobody_can_cancel() {
    let waker = Waker::from(Arc::new(Counter(AtomicUsize::new(0))));
    let mut cx = Context::from_waker(&waker);
    let never = CancelToken::never();
    assert!(!never.is_cancelled());
    assert!(pin!(never.cancelled()).poll(&mut cx).is_pending());
    let (src, tok) = CancelSource::new();
    drop(src);
    assert!(pin!(tok.cancelled()).poll(&mut cx).is_pending());
}

fn alias(s: &str) -> Alias {
    Alias::parse(s).unwrap()
}

fn row(k: &str, v: Value) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(k.to_owned(), v);
    m
}

fn req(rows: usize, copies: u32) -> PrintRequest {
    PrintRequest::new(
        alias("asset-tag"),
        alias("dock"),
        (0..rows)
            .map(|i| row("name", json!(format!("n{i}"))))
            .collect(),
        copies,
    )
    .unwrap()
}

#[test]
fn print_request_limits() {
    assert!(PrintRequest::new(alias("t"), alias("p"), vec![], 1).is_err());
    assert_eq!(
        PrintRequest::new(alias("t"), alias("p"), vec![row("a", json!(1))], 0).unwrap_err(),
        PrintError::Invalid
    );
    assert_eq!(
        PrintRequest::new(alias("t"), alias("p"), vec![row("a", json!(1))], 101).unwrap_err(),
        PrintError::Invalid
    );
    assert!(PrintRequest::new(alias("t"), alias("p"), vec![row("a", json!(1))], 100).is_ok());
    // A key outside the variable grammar.
    assert_eq!(
        PrintRequest::new(alias("t"), alias("p"), vec![row("Bad Key", json!(1))], 1).unwrap_err(),
        PrintError::Invalid
    );
    // Too many rows, refused by the count before the values are looked at.
    let rows = vec![Map::new(); limits::MAX_PRINT_ROWS + 1];
    assert_eq!(
        PrintRequest::new(alias("t"), alias("p"), rows, 1).unwrap_err(),
        PrintError::Invalid
    );
    // Values over the byte budget.
    let big = json!("x".repeat(limits::MAX_PRINT_REQUEST_BYTES));
    assert_eq!(
        PrintRequest::new(alias("t"), alias("p"), vec![row("a", big)], 1).unwrap_err(),
        PrintError::TooLarge
    );
    // Many small rows that together pass the budget.
    let rows: Vec<_> = (0..limits::MAX_PRINT_ROWS)
        .map(|_| row("a", json!("y".repeat(500))))
        .collect();
    assert_eq!(
        PrintRequest::new(alias("t"), alias("p"), rows, 1).unwrap_err(),
        PrintError::TooLarge
    );
    // Safer defaults.
    let r = req(1, 1);
    assert!(r.untrusted_values() && r.start_pending());
    // Rows times copies must fit and the limits are checked again on a changed field.
    let mut r = req(2, 3);
    assert_eq!(r.labels(), Some(6));
    r.copies = 1000;
    assert_eq!(r.check().unwrap_err(), PrintError::Invalid);
}

#[test]
fn print_request_debug_holds_no_value() {
    let r = PrintRequest::new(
        alias("t"),
        alias("p"),
        vec![row("name", json!("Alice Example"))],
        1,
    )
    .unwrap();
    let d = format!("{r:?} {r:#?}");
    assert!(!d.contains("Alice") && !d.contains("name"));
    assert!(d.contains("rows"));
}

#[test]
fn same_batch_key_prints_once() {
    let p = FakePrintPort::new();
    let key = BatchKey::new(
        &RunId::parse("run-1").unwrap(),
        &StepId::parse("label").unwrap(),
    );
    assert_eq!(key.as_str(), "flow:run-1:label");
    let a = block_on(p.start(req(2, 1).pending(false), &key)).unwrap();
    assert!(a.created);
    // A retry after a timeout: same key, same request.
    let b = block_on(p.start(req(2, 1).pending(false), &key)).unwrap();
    assert!(!b.created);
    assert_eq!(a.batch, b.batch);
    assert_eq!(p.created_for(&key), 1);
    assert_eq!(p.batches(), 1);
    assert_eq!(p.start_calls(), 2);
    // The same key for a different request is refused, not merged.
    assert_eq!(
        block_on(p.start(req(3, 1), &key)).unwrap_err(),
        PrintError::KeyConflict
    );
    assert_eq!(p.batches(), 1);
    let st = block_on(p.status(&a)).unwrap();
    assert_eq!((st.state, st.printed), (BatchState::Completed, 2));
}

#[test]
fn print_port_plan_pending_and_release() {
    let p = FakePrintPort::new();
    let plan = block_on(p.plan(req(4, 2))).unwrap();
    assert_eq!((plan.rows, plan.labels), (4, 8));
    assert_eq!(p.batches(), 0, "a plan creates nothing");
    let key = BatchKey::parse("flow:run-2:s1").unwrap();
    let r = block_on(p.start(req(1, 1), &key)).unwrap();
    assert_eq!(p.last_flags(), Some((true, true)));
    assert_eq!(block_on(p.status(&r)).unwrap().state, BatchState::Pending);
    assert_eq!(
        block_on(p.release(&r)).unwrap().state,
        BatchState::Completed
    );
    p.set_state(&r.batch, BatchState::Failed);
    assert!(block_on(p.status(&r)).unwrap().state.is_final());
}

#[test]
fn unsafe_driver_refused_for_untrusted_values() {
    let p = FakePrintPort::new();
    p.refuse_untrusted_on("dock");
    let key = BatchKey::parse("flow:run-3:s1").unwrap();
    assert_eq!(
        block_on(p.plan(req(1, 1))).unwrap_err(),
        PrintError::UnsafeDriver
    );
    assert_eq!(
        block_on(p.start(req(1, 1), &key)).unwrap_err(),
        PrintError::UnsafeDriver
    );
    assert_eq!(p.batches(), 0);
    // A request that says its values are trusted is not refused by this rule.
    assert!(block_on(p.start(req(1, 1).untrusted(false), &key)).is_ok());
}

#[test]
fn transient_print_errors_are_transient() {
    let p = FakePrintPort::new();
    let key = BatchKey::parse("flow:run-4:s1").unwrap();
    p.fail_next(PrintError::Unavailable);
    let e = block_on(p.start(req(1, 1), &key)).unwrap_err();
    assert!(e.is_transient());
    assert!(PrintError::Busy.is_transient());
    for e in [
        PrintError::Invalid,
        PrintError::TooLarge,
        PrintError::NotFound,
        PrintError::UnsafeDriver,
        PrintError::KeyConflict,
        PrintError::Unsupported,
    ] {
        assert!(!e.is_transient());
    }
    // After the transient failure the same call works and prints once.
    assert!(block_on(p.start(req(1, 1), &key)).unwrap().created);
    assert_eq!(p.created_for(&key), 1);
    assert_eq!(
        block_on(p.status(&reyin_flow::PrintReceipt::new("nope", true, 1))).unwrap_err(),
        PrintError::NotFound
    );
}

#[test]
fn batch_key_grammar() {
    assert!(BatchKey::parse("flow:run-1:s1").is_some());
    assert!(BatchKey::parse("").is_none());
    assert!(BatchKey::parse("has space").is_none());
    assert!(BatchKey::parse(&"a".repeat(129)).is_none());
    assert!(BatchKey::parse(&"a".repeat(128)).is_some());
    let long_run = RunId::parse(&"r".repeat(64)).unwrap();
    let long_step = StepId::parse(&"s".repeat(40)).unwrap();
    assert!(BatchKey::new(&long_run, &long_step).as_str().len() <= limits::MAX_BATCH_KEY);
    assert!(IdemKey::parse("rf1-abcdefghijklmnopqrstuvwxyz234567").is_some());
    assert!(IdemKey::parse("abc").is_none());
    assert!(IdemKey::parse(&format!("rf1-{}", "a".repeat(40))).is_none());
    assert!(Label::parse("control").is_some());
    assert!(Label::parse("Has Space").is_none());
}

fn event(payload: Value) -> TriggerEvent {
    TriggerEvent::new(
        EventSource::Connection(alias("shop")),
        TriggerKind::Webhook,
        payload,
        Timestamp::from_millis(1),
    )
}

#[test]
fn trigger_event_limits_and_debug() {
    let e = event(json!({"buyer": "Alice Example", "order": 7}))
        .with_topic("orders/paid")
        .with_dedupe_key("digest:abc")
        .with_business_key("ORD-4242", Some(EventVersion(3)));
    assert!(e.untrusted_values, "events start untrusted");
    e.check().unwrap();
    let d = format!("{e:?} {e:#?}");
    for secret in ["Alice", "ORD-4242", "orders/paid", "digest:abc"] {
        assert!(!d.contains(secret), "{secret}");
    }
    assert_eq!(
        event(json!("x".repeat(limits::MAX_EVENT_PAYLOAD_BYTES))).check(),
        Err(EventError::PayloadTooLarge)
    );
    assert_eq!(
        event(json!(1)).with_topic("").check(),
        Err(EventError::BadKey)
    );
    assert_eq!(
        event(json!(1))
            .with_dedupe_key(&"k".repeat(limits::MAX_EVENT_KEY_BYTES + 1))
            .check(),
        Err(EventError::BadKey)
    );
    assert_eq!(
        event(json!(1)).with_business_key("a\u{7}b", None).check(),
        Err(EventError::BadKey)
    );
}

#[test]
fn payload_budget_stops_early_and_bounds_depth() {
    assert!(payload_fits(&json!({"a": [1, 2, {"b": null}]}), 1024));
    assert!(!payload_fits(&json!({"a": "x".repeat(100)}), 50));
    let mut v = json!(1);
    for _ in 0..=limits::MAX_DEPTH {
        v = json!([v]);
    }
    assert!(!payload_fits(&v, 1 << 20), "too deep");
    let mut v = json!(1);
    for _ in 0..limits::MAX_DEPTH {
        v = json!([v]);
    }
    assert!(payload_fits(&v, 1 << 20));
    // A wide array is refused after the budget is spent, not after it is walked.
    let wide = Value::Array(vec![Value::Null; 100_000]);
    assert!(!payload_fits(&wide, 1000));
}

fn flow_json(id: &str, rev: u32) -> Vec<u8> {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": id, "name": "Test", "revision": rev,
        "trigger": {"kind": "manual"},
        "steps": [{"id": "s1", "kind": "set_variable", "params": {"name": "greeting", "value": "hi"}}]
    })
    .to_string()
    .into_bytes()
}

#[test]
fn flow_store_rules() {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(10)));
    let s = MemoryFlowStore::new(clock);
    let actor = Actor::Local {
        label: Label::parse("owner").unwrap(),
    };
    let fid = FlowId::parse("shop").unwrap();
    let d1 = parse_flow(&flow_json("shop", 1)).unwrap();
    let st = block_on(s.put_revision(d1.clone(), &actor)).unwrap();
    assert!(!st.enabled, "a stored flow starts disabled");
    // The same or an older revision is a conflict.
    assert_eq!(
        block_on(s.put_revision(d1.clone(), &actor)).unwrap_err(),
        StoreError::Conflict
    );
    block_on(s.set_enabled(&fid, true, &actor)).unwrap();
    assert!(block_on(s.get(&fid, None)).unwrap().unwrap().enabled);
    // A new revision leaves the flow disabled again.
    let d2 = parse_flow(&flow_json("shop", 2)).unwrap();
    block_on(s.put_revision(d2, &actor)).unwrap();
    assert!(!block_on(s.get(&fid, None)).unwrap().unwrap().enabled);
    // Only the current and the previous revision exist.
    let d3 = parse_flow(&flow_json("shop", 3)).unwrap();
    block_on(s.put_revision(d3, &actor)).unwrap();
    assert!(block_on(s.get(&fid, Some(1))).unwrap().is_none());
    assert_eq!(
        block_on(s.get(&fid, Some(2)))
            .unwrap()
            .unwrap()
            .def
            .revision,
        2
    );
    assert_eq!(
        block_on(s.get(&fid, Some(3)))
            .unwrap()
            .unwrap()
            .def
            .revision,
        3
    );
    assert_eq!(block_on(s.list()).unwrap().len(), 1);
    // A definition that does not validate is refused.
    let mut bad = parse_flow(&flow_json("other", 1)).unwrap();
    bad.steps.clear();
    assert!(matches!(
        block_on(s.put_revision(bad, &actor)),
        Err(StoreError::Invalid { .. })
    ));
    assert!(matches!(
        block_on(s.set_enabled(&FlowId::parse("nope").unwrap(), true, &actor)),
        Err(StoreError::NotFound)
    ));
    block_on(s.delete(&fid, &actor)).unwrap();
    assert!(block_on(s.get(&fid, None)).unwrap().is_none());
    assert!(matches!(
        block_on(s.delete(&fid, &actor)),
        Err(StoreError::NotFound)
    ));
    // One audit row per change, with ids and revisions only.
    let rows = s.audit().list(&AuditFilter::new().limit(50));
    let kinds: Vec<_> = rows.iter().rev().map(|r| r.kind).collect();
    assert_eq!(
        kinds,
        [
            AuditKind::FlowPut,
            AuditKind::FlowEnabled,
            AuditKind::FlowPut,
            AuditKind::FlowPut,
            AuditKind::FlowDeleted
        ]
    );
    assert!(rows.iter().all(|r| r.at.as_millis() == 10));
}

#[test]
fn flow_store_is_bounded() {
    let s = MemoryFlowStore::new(Arc::new(ManualClock::new(Timestamp::from_millis(0))));
    let a = Actor::System;
    for i in 0..limits::MEMORY_MAX_FLOWS {
        let d = parse_flow(&flow_json(&format!("flow-{i}"), 1)).unwrap();
        block_on(s.put_revision(d, &a)).unwrap();
    }
    let d = parse_flow(&flow_json("one-too-many", 1)).unwrap();
    assert_eq!(
        block_on(s.put_revision(d, &a)).unwrap_err(),
        StoreError::Full
    );
}

#[test]
fn recording_sink_records_and_answers() {
    let sink = RecordingSink::new();
    let e = event(json!({"a": 1}));
    assert!(block_on(sink.deliver(e.clone())).unwrap().is_empty());
    let d = Delivery::new(
        FlowId::parse("shop").unwrap(),
        1,
        DeliveryOutcome::Busy,
        Timestamp::from_millis(2),
    );
    sink.push_result(Ok(vec![d.clone()]));
    sink.push_result(Err(FlowError::Busy {
        retry_after: Some(Duration::from_secs(1)),
    }));
    assert_eq!(block_on(sink.deliver(e.clone())).unwrap(), vec![d]);
    let err = block_on(sink.deliver(e)).unwrap_err();
    assert!(err.is_transient());
    assert_eq!(sink.events().len(), 3);
    assert!(!FlowError::UnknownRun.is_transient());
    assert!(FlowError::Store(StoreError::Unavailable).is_transient());
    assert!(!FlowError::Store(StoreError::Corrupt).is_transient());
}

fn step_context(secrets: Arc<dyn reyin_flow::SecretStore>, cancel: CancelToken) -> StepContext {
    StepContext::new(
        RunId::parse("run-1").unwrap(),
        FlowId::parse("shop").unwrap(),
        StepId::parse("s1").unwrap(),
        1,
        IdemKey::parse("rf1-abcdefghijklmnopqrstuvwxyz234567").unwrap(),
        BatchKey::parse("flow:run-1:s1").unwrap(),
        Timestamp::from_millis(99),
        cancel,
        secrets,
        RunMode::Live,
    )
}

#[test]
fn fake_action_scripts_records_and_hangs_until_cancelled() {
    let secrets: Arc<dyn reyin_flow::SecretStore> =
        Arc::new(reyin_flow::testing::FakeSecrets::new());
    let (src, tok) = CancelSource::new();
    let cx = step_context(secrets, tok);
    let a = FakeAction::new("http_request").idempotent(true);
    assert!(a.defaults().idempotent);
    a.push(FakeOutcome::Err(ActionError::transient(
        ActionErrorCode::Network,
        "network failed",
    )));
    a.push(FakeOutcome::Ok(json!({"ok": true})));
    let e = block_on(a.execute(&cx, json!({"p": 1}))).unwrap_err();
    assert!(e.retryable && !e.to_string().contains('{'));
    assert_eq!(
        block_on(a.execute(&cx, json!({}))).unwrap().value,
        json!({"ok": true})
    );
    assert_eq!(
        block_on(a.dry_run(&cx, json!({}))).unwrap().value,
        Value::Null
    );
    let calls = a.calls();
    assert_eq!(calls.len(), 3);
    assert!(calls[2].dry && !calls[0].dry);
    assert_eq!(calls[0].key, "rf1-abcdefghijklmnopqrstuvwxyz234567");
    assert!(!format!("{:?}", calls[0]).contains("params"));
    assert!(!format!("{cx:?}").contains("rf1-"));
    // A scripted hang ends only when the step is cancelled.
    a.push(FakeOutcome::Hang);
    let h = std::thread::scope(|sc| {
        let t = sc.spawn(|| block_on(a.execute(&cx, json!({}))));
        std::thread::sleep(Duration::from_millis(10));
        src.cancel();
        t.join().unwrap()
    });
    assert!(h.is_err());
}

#[allow(dead_code)]
fn _poll_once<F: Future>(f: F) -> Poll<F::Output> {
    let waker = Waker::from(Arc::new(Counter(AtomicUsize::new(0))));
    pin!(f).poll(&mut Context::from_waker(&waker))
}
