//! Engine behaviour: dedupe, retries, keys, timeouts, cancellation, print safety.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use common::*;
use reyin_flow::engine::{EngineConfig, RetryPlan, idem_key};
use reyin_flow::testing::{FakeAction, FakeOutcome, SeededRng};
use reyin_flow::*;
use serde_json::json;

fn upstream() -> ActionError {
    ActionError::transient(ActionErrorCode::Upstream, "upstream failed")
}

fn retrying(steps: serde_json::Value, attempts: u8) -> serde_json::Value {
    let mut f = webhook_flow(steps);
    f["steps"][0]["retry"] = json!({"max_attempts": attempts, "initial_ms": 100, "factor_percent": 200,
        "max_ms": 1000, "jitter": "none"});
    f
}

#[test]
fn backoff_schedule_exact() {
    let p = RetryPlan::new(None, 5);
    assert_eq!(
        (1..=5).map(|n| p.base_ms(n)).collect::<Vec<_>>(),
        vec![500, 1000, 2000, 4000, 8000]
    );
    let capped = RetryPlan::new(
        Some(&RetrySpec {
            max_ms: Some(1500),
            ..RetrySpec::default()
        }),
        5,
    );
    assert_eq!(capped.base_ms(4), 1500);
    assert_eq!(RetryPlan::new(None, 9).max_attempts, 5);
    assert_eq!(RetryPlan::new(None, 0).max_attempts, 1);
}

#[test]
fn backoff_bounds_property() {
    let rng = SeededRng::new(3);
    let p = RetryPlan::new(None, 5);
    for n in 1..=5 {
        for _ in 0..200 {
            assert!(p.delay(n, &rng, None) <= Duration::from_millis(p.base_ms(n)));
        }
    }
    let ra = p.delay(1, &rng, Some(Duration::from_secs(10_000)));
    assert!(ra <= Duration::from_secs(120).max(Duration::from_millis(60_000 * 4)));
    assert!(p.delay(1, &rng, Some(Duration::from_secs(5))) >= Duration::from_secs(5));
}

#[test]
fn step_against_failing_server_sees_exactly_max_attempts_requests() {
    let r = rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true),
        true,
    );
    for _ in 0..10 {
        r.http.push(FakeOutcome::Err(upstream()));
    }
    r.put(&retrying(json!([http_step("call")]), 4));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(r.http.calls().len(), 4);
    let nums: Vec<u8> = r.http.calls().iter().map(|c| c.attempt).collect();
    assert_eq!(nums, vec![1, 2, 3, 4]);
    // Same keys on every attempt.
    let keys: std::collections::HashSet<_> = r.http.calls().iter().map(|c| c.key.clone()).collect();
    assert_eq!(keys.len(), 1);
}

#[test]
fn executor_defaults_five_and_three_are_used() {
    let r = rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true).attempts(5),
        true,
    );
    for _ in 0..10 {
        r.http.push(FakeOutcome::Err(upstream()));
    }
    r.put(&webhook_flow(json!([http_step("call")])));
    r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(r.http.calls().len(), 5);
}

#[test]
fn no_retry_for_invalid() {
    let r = rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true),
        true,
    );
    let mut e = ActionError::permanent(ActionErrorCode::Invalid, "bad");
    e.retryable = true; // a flag cannot make Invalid retryable
    r.http.push(FakeOutcome::Err(e));
    r.put(&retrying(json!([http_step("call")]), 5));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(r.http.calls().len(), 1);
}

#[test]
fn retry_after_honoured() {
    let r = rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true),
        true,
    );
    let mut e = upstream();
    e.retry_after = Some(Duration::from_secs(3));
    r.http.push(FakeOutcome::Err(e));
    r.put(&retrying(json!([http_step("call")]), 3));
    let start = r.clock.monotonic_for_test();
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Succeeded);
    assert!(info.steps[0].attempts[1].waited_before_ms >= 3000);
    assert!(r.clock.monotonic_for_test() - start >= Duration::from_secs(3));
}

#[test]
fn step_timeout_retries_when_idempotent() {
    let r = rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true),
        true,
    );
    r.http.push(FakeOutcome::Stall);
    let mut f = retrying(json!([http_step("call")]), 3);
    f["steps"][0]["timeout_ms"] = json!(1000);
    r.put(&f);
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(info.steps[0].attempts[0].outcome, AttemptOutcome::TimedOut);
    assert_eq!(r.http.calls().len(), 2);
}

#[test]
fn timeout_non_idempotent_not_retried() {
    let r = rig();
    r.http.push(FakeOutcome::Stall);
    let mut f = retrying(json!([http_step("call")]), 3);
    f["steps"][0]["timeout_ms"] = json!(1000);
    r.put(&f);
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Interrupted);
    assert_eq!(info.steps[0].state, StepState::Interrupted);
    assert_eq!(r.http.calls().len(), 1);
    assert!(r.audit().iter().any(|a| a.kind == AuditKind::NeedsDecision));
}

#[test]
fn run_timeout() {
    let r = rig();
    r.http.push(FakeOutcome::Stall);
    let mut f = webhook_flow(json!([http_step("call")]));
    f["steps"][0]["timeout_ms"] = json!(120_000);
    f["limits"] = json!({"run_timeout_secs": 10});
    r.put(&f);
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::TimedOut);
    assert_eq!(info.failure.unwrap().code, FailureCode::Timeout);
}

#[test]
fn cancel_hanging_step() {
    let r = rig();
    r.http.push(FakeOutcome::Hang);
    r.put(&webhook_flow(json!([http_step("call")])));
    let d = r.submit(event(1, 1, "id:1"));
    let id = d[0].run.clone().unwrap();
    let t0 = r.clock.monotonic_for_test();
    r.sim.run_with(r.engine.run_until_idle(), async {
        until(|| !r.http.calls().is_empty()).await;
        r.engine.cancel(&id, Actor::System).await.unwrap();
    });
    assert_eq!(r.run_info(&id).state, RunState::Cancelled);
    assert!(r.clock.monotonic_for_test() - t0 < Duration::from_secs(5));
}

#[test]
fn cancel_abandons_an_executor_that_ignores_it() {
    let r = rig();
    r.http.push(FakeOutcome::Stall);
    r.put(&webhook_flow(json!([http_step("call")])));
    let d = r.submit(event(1, 1, "id:1"));
    let id = d[0].run.clone().unwrap();
    let t0 = r.clock.monotonic_for_test();
    r.sim.run_with(r.engine.run_until_idle(), async {
        until(|| !r.http.calls().is_empty()).await;
        r.engine.cancel(&id, Actor::System).await.unwrap();
    });
    let info = r.run_info(&id);
    assert_eq!(info.state, RunState::Cancelled);
    assert_eq!(r.clock.monotonic_for_test() - t0, Duration::from_secs(5));
    assert!(r.audit().iter().any(|a| a.kind == AuditKind::RunCancelled));
}

// ---- dedupe -----------------------------------------------------------------------------

#[test]
fn natural_key_blocks_replay() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    let a = r.submit(event(7, 1, "id:a"));
    assert_eq!(a[0].outcome, DeliveryOutcome::Accepted);
    r.work();
    // A replay with fresh delivery ids: same order, same version.
    for n in 0..5 {
        let b = r.submit(event(7, 1, &format!("id:fresh-{n}")));
        assert_eq!(b[0].outcome, DeliveryOutcome::Stale);
    }
    r.work();
    assert_eq!(r.runs().len(), 1);
    assert_eq!(r.fake_print.batches(), 1);
}

#[test]
fn duplicate_delivery_id_is_duplicate() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    let a = r.submit(event(7, 1, "id:a"));
    let b = r.submit(event(7, 2, "id:a"));
    assert_eq!(b[0].outcome, DeliveryOutcome::Duplicate);
    assert_eq!(b[0].run, a[0].run);
}

#[test]
fn older_version_ignored() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    r.submit(event(7, 5, "id:1"));
    r.work();
    assert_eq!(
        r.submit(event(7, 4, "id:2"))[0].outcome,
        DeliveryOutcome::Stale
    );
    assert_eq!(
        r.submit(event(7, 5, "id:3"))[0].outcome,
        DeliveryOutcome::Stale
    );
    assert_eq!(
        r.submit(event(7, 6, "id:4"))[0].outcome,
        DeliveryOutcome::Accepted
    );
    r.work();
    assert_eq!(r.runs().len(), 2);
}

#[test]
fn webhook_and_poll_print_once() {
    let r = rig();
    let mut f = webhook_flow(json!([print_step("p")]));
    f["trigger"]["reconcile_secs"] = json!(300);
    r.put(&f);
    let hook = event(9, 1, "id:h");
    let mut poll = event(9, 1, "digest:p");
    poll.kind = TriggerKind::Webhook; // the poll source emits the webhook flow's kind
    for (a, b) in [(hook.clone(), poll.clone()), (poll, hook)] {
        let r2 = rig();
        r2.put(&f);
        r2.submit(a);
        r2.work();
        assert_eq!(r2.submit(b)[0].outcome, DeliveryOutcome::Stale);
        r2.work();
        assert_eq!(r2.fake_print.batches(), 1);
    }
    let _ = r;
}

#[test]
fn echo_platform_loop_stops() {
    // A fake platform re-fires a webhook (same order, same version) on every write.
    let r = rig();
    r.put(&webhook_flow(json!([http_step("write-back")])));
    let mut n = 0;
    let mut pending = vec![event(3, 1, "id:0")];
    while let Some(ev) = pending.pop() {
        let d = r.submit(ev);
        r.work();
        n += 1;
        if d[0].outcome == DeliveryOutcome::Accepted {
            // The write-back made the platform re-fire.
            pending.push(event(3, 1, &format!("id:echo-{n}")));
        }
        assert!(n < 10, "the loop did not stop");
    }
    assert_eq!(r.runs().len(), 1);
    assert_eq!(r.http.calls().len(), 1);
}

#[test]
fn failed_run_not_recreated() {
    let r = rig();
    r.http.push(FakeOutcome::Err(ActionError::permanent(
        ActionErrorCode::Invalid,
        "no",
    )));
    r.put(&webhook_flow(json!([http_step("c")])));
    let info = r.deliver_and_run(event(4, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(
        r.submit(event(4, 1, "id:2"))[0].outcome,
        DeliveryOutcome::Stale
    );
    assert_eq!(r.runs().len(), 1);
}

#[test]
fn missing_business_key_runs_nothing() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    let mut ev = event(1, 1, "id:1");
    ev.payload = json!({"sku": "x"});
    let d = r.submit(ev);
    assert_eq!(
        d[0].outcome,
        DeliveryOutcome::Rejected(IssueCode::MissingBusinessKey)
    );
    assert!(r.runs().is_empty());
}

#[test]
fn disabled_flow_and_other_topic() {
    let r = rig();
    let id = r.put(&webhook_flow(json!([print_step("p")])));
    r.sim
        .run(r.flows.set_enabled(&id, false, &Actor::System))
        .unwrap();
    assert_eq!(
        r.submit(event(1, 1, "id:1"))[0].outcome,
        DeliveryOutcome::Disabled
    );
    r.sim
        .run(r.flows.set_enabled(&id, true, &Actor::System))
        .unwrap();
    assert!(
        r.submit(event(1, 1, "id:1").with_topic("orders/other"))
            .is_empty()
    );
}

// ---- keys -------------------------------------------------------------------------------

#[test]
fn idempotency_key_is_stable_and_leaks_nothing() {
    let f = fid();
    let s = StepId::parse("call").unwrap();
    let a = idem_key(&f, "id:abc", &s).unwrap();
    assert_eq!(a, idem_key(&f, "id:abc", &s).unwrap());
    assert_ne!(a, idem_key(&f, "id:abd", &s).unwrap());
    assert!(a.as_str().starts_with("rf1-") && a.as_str().len() <= 40);
    assert!(!a.as_str().contains("abc"));
}

#[test]
fn keys_are_the_same_across_retries_and_duplicates() {
    let r = rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true),
        true,
    );
    r.http.push(FakeOutcome::Err(upstream()));
    r.put(&retrying(json!([http_step("call")]), 3));
    r.deliver_and_run(event(1, 1, "id:fixed"));
    let calls = r.http.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].key, calls[1].key);
    let expected = idem_key(&fid(), "id:fixed", &StepId::parse("call").unwrap()).unwrap();
    assert_eq!(calls[0].key, expected.as_str());
    assert!(calls[0].batch_key.starts_with("flow:run-"));
}

// ---- printing ---------------------------------------------------------------------------

#[test]
fn print_goes_through_the_port_untrusted_and_pending() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(info.prints, 1);
    assert_eq!(r.fake_print.last_flags(), Some((true, true)));
    assert_eq!(info.batches.len(), 1);
}

#[test]
fn flow_retry_prints_once() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    // The first start takes effect but its answer is lost (a timeout after the effect).
    r.sim.run(async {
        // plan is call 0 of the first attempt, start call 1.
    });
    r.print.gate.arm(1, FaultMode::ErrAfter);
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    r.print.gate.disarm();
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 1);
    let key = BatchKey::parse(&format!("flow:{}:p", info.id)).unwrap();
    assert_eq!(r.fake_print.created_for(&key), 1);
    assert_eq!(info.prints, 1);
}

#[test]
fn unsafe_driver_fails_the_run_and_creates_no_batch() {
    let r = rig();
    r.fake_print.refuse_untrusted_on("lp");
    r.put(&webhook_flow(json!([print_step("p")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(info.failure.unwrap().code, FailureCode::UnsafeDriver);
    assert_eq!(r.fake_print.batches(), 0);
}

#[test]
fn per_run_cap_stops_before_submitting() {
    let mut cfg = EngineConfig::default();
    cfg.max_prints_per_run = 2;
    let r = rig_with(cfg, FakeAction::new("http_request"), true);
    let mut p = print_step("p2");
    p["params"]["copies"] = json!(2);
    r.put(&webhook_flow(json!([print_step("p1"), p])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(info.steps[0].state, StepState::Succeeded);
    assert_eq!(r.fake_print.batches(), 1);
}

#[test]
fn flow_file_can_only_lower_the_cap() {
    let r = rig();
    let mut f = webhook_flow(json!([print_step("p")]));
    f["limits"] = json!({"max_prints_per_run": 1});
    let mut p = print_step("p2");
    p["params"]["copies"] = json!(1);
    f["steps"] = json!([print_step("p"), p]);
    r.put(&f);
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 1);
}

#[test]
fn dry_run_prints_nothing() {
    let r = rig();
    r.put(&manual_flow(json!([print_step("p")])));
    let h = r
        .sim
        .run(
            r.engine
                .run_manual(&fid(), json!({"sku": "A"}), RunMode::Dry, Actor::System),
        )
        .unwrap();
    r.work();
    let info = r.sim.run(h.wait()).unwrap();
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(info.prints, 0);
}

#[test]
fn run_batch_maps_rows_and_respects_the_cap() {
    let r = rig();
    let step = json!({"id": "b", "kind": "run_batch", "params": {
        "template": "lab", "printer": "lp", "rows": "trigger.payload.lines",
        "mapping": {"sku": "{{ item.sku }}"}}});
    r.put(&webhook_flow(json!([step])));
    let mut ev = event(1, 1, "id:1");
    ev.payload = json!({"id": 1, "v": 1, "lines": [{"sku": "A"}, {"sku": "B"}, {"sku": "C"}]});
    let info = r.deliver_and_run(ev);
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(info.prints, 3);
    // Too many rows for the cap: nothing is mapped or printed.
    let mut cfg = EngineConfig::default();
    cfg.max_prints_per_run = 2;
    let r = rig_with(cfg, FakeAction::new("http_request"), true);
    r.put(&webhook_flow(
        json!([{"id": "b", "kind": "run_batch", "params": {
        "template": "lab", "printer": "lp", "rows": "trigger.payload.lines",
        "mapping": {"sku": "{{ item.sku }}"}}}]),
    ));
    let mut ev = event(2, 1, "id:2");
    ev.payload = json!({"id": 2, "v": 1, "lines": [{"sku": "A"}, {"sku": "B"}, {"sku": "C"}]});
    let info = r.deliver_and_run(ev);
    // Over the cap: the run waits for a person; nothing was mapped or printed.
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 0);
}

// ---- policy, limits, secrets -------------------------------------------------------------

/// A flow store that hides `requires`, as a corrupted or tampered store could.
struct Tampered(std::sync::Arc<dyn FlowStore>);

impl FlowStore for Tampered {
    fn put_revision<'a>(
        &'a self,
        d: FlowDef,
        a: &'a Actor,
    ) -> BoxFuture<'a, Result<StoredFlow, StoreError>> {
        self.0.put_revision(d, a)
    }
    fn get<'a>(
        &'a self,
        id: &'a FlowId,
        rev: Option<u32>,
    ) -> BoxFuture<'a, Result<Option<StoredFlow>, StoreError>> {
        Box::pin(async move {
            let mut r = self.0.get(id, rev).await?;
            if let Some(f) = r.as_mut() {
                f.def.requires = None;
            }
            Ok(r)
        })
    }
    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<StoredFlow>, StoreError>> {
        Box::pin(async move {
            let mut v = self.0.list().await?;
            for f in &mut v {
                f.def.requires = None;
            }
            Ok(v)
        })
    }
    fn set_enabled<'a>(
        &'a self,
        id: &'a FlowId,
        e: bool,
        a: &'a Actor,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.0.set_enabled(id, e, a)
    }
    fn delete<'a>(&'a self, id: &'a FlowId, a: &'a Actor) -> BoxFuture<'a, Result<(), StoreError>> {
        self.0.delete(id, a)
    }
}

#[test]
fn undeclared_connection_is_refused_at_run_time() {
    use std::sync::Arc;
    let clock = reyin_flow::testing::ManualClock::new(Timestamp::from_millis(1));
    let sim = Sim::new(&clock);
    let inner = Arc::new(reyin_flow::testing::MemoryFlowStore::new(Arc::new(
        clock.clone(),
    )));
    let http = Arc::new(FakeAction::new("http_request"));
    let mut reg = reyin_flow::engine::ActionRegistry::new();
    assert!(reg.register(Arc::clone(&http) as Arc<dyn ActionExecutor>));
    let runs = Arc::new(reyin_flow::testing::MemoryRunStore::new());
    let eng = reyin_flow::engine::FlowEngine::new(reyin_flow::engine::EngineDeps::new(
        Arc::new(clock.clone()),
        Arc::new(SeededRng::new(1)),
        Arc::new(reyin_flow::testing::FakeSecrets::new()),
        reg,
        Arc::new(Tampered(Arc::clone(&inner) as Arc<dyn FlowStore>)),
        Arc::clone(&runs) as Arc<dyn RunStore>,
    ));
    let def =
        parse_flow(&serde_json::to_vec(&manual_flow(json!([http_step("c")]))).unwrap()).unwrap();
    sim.run(inner.put_revision(def, &Actor::System)).unwrap();
    sim.run(inner.set_enabled(&fid(), true, &Actor::System))
        .unwrap();
    let h = sim
        .run(eng.run_manual(&fid(), json!({}), RunMode::Live, Actor::System))
        .unwrap();
    sim.run(eng.run_until_idle());
    let info = sim.run(h.wait()).unwrap();
    assert_eq!(info.state, RunState::Failed);
    assert!(http.calls().is_empty());
}

#[test]
fn full_queue_is_busy_and_claims_nothing() {
    let mut cfg = EngineConfig::default();
    cfg.queue_capacity = 2;
    let r = rig_with(cfg, FakeAction::new("http_request"), true);
    r.put(&webhook_flow(json!([print_step("p")])));
    assert_eq!(
        r.submit(event(1, 1, "id:1"))[0].outcome,
        DeliveryOutcome::Accepted
    );
    assert_eq!(
        r.submit(event(2, 1, "id:2"))[0].outcome,
        DeliveryOutcome::Accepted
    );
    assert_eq!(
        r.submit(event(3, 1, "id:3"))[0].outcome,
        DeliveryOutcome::Busy
    );
    assert_eq!(r.runs().len(), 2);
    r.work();
    // Offered again later: now it is created.
    assert_eq!(
        r.submit(event(3, 1, "id:3"))[0].outcome,
        DeliveryOutcome::Accepted
    );
}

#[test]
fn queued_payload_bytes_are_bounded() {
    let mut cfg = EngineConfig::default();
    cfg.max_queued_bytes = 200;
    let r = rig_with(cfg, FakeAction::new("http_request"), true);
    r.put(&webhook_flow(json!([print_step("p")])));
    let mut ev = event(1, 1, "id:1");
    ev.payload = json!({"id": 1, "v": 1, "sku": "x".repeat(500)});
    assert_eq!(r.submit(ev)[0].outcome, DeliveryOutcome::Busy);
    assert!(r.runs().is_empty());
}

#[test]
fn secrets_never_reach_a_store_or_an_excerpt() {
    use std::sync::Arc;
    struct Leaky;
    impl ActionExecutor for Leaky {
        fn kind(&self) -> &'static str {
            "notify"
        }
        fn validate(&self, _: &serde_json::Value) -> Vec<ParamIssue> {
            Vec::new()
        }
        fn execute<'a>(
            &'a self,
            cx: &'a StepContext,
            _: serde_json::Value,
        ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
            Box::pin(async move {
                let v = cx
                    .secrets
                    .get(&SecretRef::parse("shop-token").unwrap())
                    .await
                    .unwrap();
                let text = String::from_utf8(v.expose().to_vec()).unwrap();
                Ok(ActionOutput::new(
                    json!({"echo": format!("got {text}"), "api_key": "zzzzzzzz"}),
                ))
            })
        }
    }
    let r = rig();
    r.secrets
        .insert("shop-token", b"hunter2-secret-value")
        .unwrap();
    // Register the leaky executor through a second registry-less path: a fresh rig.
    let _ = Arc::new(Leaky);
    let mut reg = reyin_flow::engine::ActionRegistry::new();
    assert!(reg.register(Arc::new(Leaky)));
    let clock = reyin_flow::testing::ManualClock::new(Timestamp::from_millis(1));
    let runs = Arc::new(reyin_flow::testing::MemoryRunStore::new());
    let flows = Arc::new(reyin_flow::testing::MemoryFlowStore::new(Arc::new(
        clock.clone(),
    )));
    let secrets = Arc::new(reyin_flow::testing::FakeSecrets::new());
    secrets
        .insert("shop-token", b"hunter2-secret-value")
        .unwrap();
    let eng = reyin_flow::engine::FlowEngine::new(reyin_flow::engine::EngineDeps::new(
        Arc::new(clock.clone()),
        Arc::new(SeededRng::new(1)),
        secrets,
        reg,
        Arc::clone(&flows) as Arc<dyn FlowStore>,
        Arc::clone(&runs) as Arc<dyn RunStore>,
    ));
    let mut f = manual_flow(
        json!([{"id": "n", "kind": "notify", "params": {"connection": "local", "message": "hi"}}]),
    );
    f["requires"] = json!({});
    let def = parse_flow(&serde_json::to_vec(&f).unwrap()).unwrap();
    let sim = Sim::new(&clock);
    sim.run(flows.put_revision(def, &Actor::System)).unwrap();
    sim.run(flows.set_enabled(&fid(), true, &Actor::System))
        .unwrap();
    let h = sim
        .run(eng.run_manual(&fid(), json!({}), RunMode::Live, Actor::System))
        .unwrap();
    sim.run(eng.run_until_idle());
    let info = sim.run(h.wait()).unwrap();
    assert_eq!(info.state, RunState::Succeeded);
    let dump = format!(
        "{info:?} {:?} {:?}",
        info.steps,
        runs.audit().list(&AuditFilter::new())
    );
    assert!(!dump.contains("hunter2"));
    let all = sim.run(runs.list_runs(&RunFilter::new())).unwrap();
    assert!(!format!("{all:?}").contains("hunter2"));
}

#[test]
fn print_kind_without_a_plan_is_refused() {
    // An executor for a print kind that does not implement `plan_prints` fails closed.
    let r = rig_with(
        EngineConfig::default(),
        FakeAction::new("print_label"),
        false,
    );
    r.put(&webhook_flow(json!([print_step("p")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert!(r.http.calls().is_empty());
}

#[test]
fn rate_limited_non_idempotent_step_is_retried() {
    let r = rig(); // the fake http kind is not idempotent
    r.http.push(FakeOutcome::Err(ActionError::transient(
        ActionErrorCode::RateLimited,
        "429",
    )));
    r.put(&retrying(json!([http_step("call")]), 3));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(r.http.calls().len(), 2);
}

#[test]
fn other_retryable_error_on_non_idempotent_step_stops_the_run() {
    for code in [
        ActionErrorCode::Upstream,
        ActionErrorCode::Network,
        ActionErrorCode::Timeout,
        ActionErrorCode::Internal,
    ] {
        let r = rig();
        r.http
            .push(FakeOutcome::Err(ActionError::transient(code, "x")));
        let mut f = retrying(json!([http_step("call")]), 3);
        f["steps"][0]["on_error"] = json!("continue"); // even `continue` must not go on
        r.put(&f);
        let info = r.deliver_and_run(event(1, 1, "id:1"));
        assert_eq!(info.state, RunState::Interrupted, "{code:?}");
        assert_eq!(r.http.calls().len(), 1, "{code:?}");
        assert!(r.audit().iter().any(|a| a.kind == AuditKind::NeedsDecision));
    }
}

#[test]
fn cancel_mid_call_of_a_non_idempotent_step_needs_a_decision() {
    let r = rig();
    r.http.push(FakeOutcome::Stall);
    r.put(&webhook_flow(json!([http_step("call")])));
    let id = r.submit(event(1, 1, "id:1"))[0].run.clone().unwrap();
    r.sim.run_with(r.engine.run_until_idle(), async {
        until(|| !r.http.calls().is_empty()).await;
        r.engine.cancel(&id, Actor::System).await.unwrap();
    });
    let info = r.run_info(&id);
    assert_eq!(info.state, RunState::Cancelled);
    assert_eq!(info.steps[0].state, StepState::Interrupted);
    assert!(r.audit().iter().any(|a| a.kind == AuditKind::NeedsDecision));
}

#[test]
fn run_timeout_mid_call_of_a_non_idempotent_step_needs_a_decision() {
    let r = rig();
    r.http.push(FakeOutcome::Stall);
    let mut f = webhook_flow(json!([http_step("call")]));
    f["steps"][0]["timeout_ms"] = json!(120_000);
    f["limits"] = json!({"run_timeout_secs": 10});
    r.put(&f);
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::TimedOut);
    assert_eq!(info.steps[0].state, StepState::Interrupted);
    assert!(r.audit().iter().any(|a| a.kind == AuditKind::NeedsDecision));
}

#[test]
fn cancel_of_an_idempotent_step_needs_no_decision() {
    let r = rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true),
        true,
    );
    r.http.push(FakeOutcome::Stall);
    r.put(&webhook_flow(json!([http_step("call")])));
    let id = r.submit(event(1, 1, "id:1"))[0].run.clone().unwrap();
    r.sim.run_with(r.engine.run_until_idle(), async {
        until(|| !r.http.calls().is_empty()).await;
        r.engine.cancel(&id, Actor::System).await.unwrap();
    });
    assert!(!r.audit().iter().any(|a| a.kind == AuditKind::NeedsDecision));
}
