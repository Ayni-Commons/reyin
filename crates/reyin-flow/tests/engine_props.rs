//! Property tests of the engine: dedupe against a model, retry bounds, no double print.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;

use common::*;
use proptest::prelude::*;
use reyin_flow::engine::{EngineConfig, RetryPlan};
use reyin_flow::testing::{FakeAction, FakeOutcome, SeededRng};
use reyin_flow::*;
use serde_json::json;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Whatever order events arrive in, a run is created exactly when the model says: the
    /// delivery id is new and the order's version is strictly greater than the applied one.
    #[test]
    fn dedupe_matches_the_model(events in prop::collection::vec((0_u64..4, 0_u64..5, 0_u8..6), 1..30)) {
        let r = rig();
        r.put(&webhook_flow(json!([print_step("p")])));
        let mut applied: HashMap<u64, u64> = HashMap::new();
        let mut seen: HashMap<String, ()> = HashMap::new();
        let mut expected = 0_usize;
        for (order, version, dup) in events {
            let id = format!("id:{dup}-{order}");
            let d = r.submit(event(order, version, &id));
            let new_id = !seen.contains_key(&id);
            let outcome = d[0].outcome;
            if !new_id {
                prop_assert_eq!(outcome, DeliveryOutcome::Duplicate);
            } else if applied.get(&order).is_some_and(|&v| version <= v) {
                prop_assert_eq!(outcome, DeliveryOutcome::Stale);
            } else {
                prop_assert_eq!(outcome, DeliveryOutcome::Accepted);
                applied.insert(order, version);
                seen.insert(id, ());
                expected += 1;
            }
            r.work();
        }
        prop_assert_eq!(r.runs().len(), expected);
        prop_assert_eq!(r.fake_print.batches(), expected);
    }

    /// Retries never exceed the attempt count, the waits never exceed their bounds, and a
    /// non-retryable error is never retried.
    #[test]
    fn retries_stay_inside_their_bounds(
        attempts in 1_u8..=5,
        script in prop::collection::vec(0_u8..4, 0..8),
    ) {
        let r = rig_with(EngineConfig::default(), FakeAction::new("http_request").idempotent(true), true);
        for c in &script {
            r.http.push(match c {
                0 => FakeOutcome::Ok(json!({"ok": true})),
                1 => FakeOutcome::Err(ActionError::transient(ActionErrorCode::Upstream, "u")),
                2 => FakeOutcome::Err(ActionError::transient(ActionErrorCode::RateLimited, "r")),
                _ => FakeOutcome::Err(ActionError::permanent(ActionErrorCode::Invalid, "i")),
            });
        }
        let mut f = webhook_flow(json!([http_step("c")]));
        f["steps"][0]["retry"] = json!({"max_attempts": attempts, "initial_ms": 100,
            "factor_percent": 300, "max_ms": 700, "jitter": "full"});
        r.put(&f);
        let info = r.deliver_and_run(event(1, 1, "id:1"));
        let calls = r.http.calls().len();
        prop_assert!(calls <= usize::from(attempts));
        prop_assert!(matches!(info.state, RunState::Succeeded | RunState::Failed));
        for a in &info.steps[0].attempts {
            prop_assert!(a.waited_before_ms <= 700);
        }
        // Every call before the last was a retryable failure; an Invalid ends the run.
        for (n, c) in script.iter().take(calls.saturating_sub(1)).enumerate() {
            prop_assert!(*c == 1 || *c == 2, "attempt {} followed a non-retryable outcome", n + 1);
        }
    }

    /// Whatever the print port does, a batch key never prints twice and the run ends in a
    /// legal state.
    #[test]
    fn print_faults_never_double_print(at in 0_usize..6, mode in 0_usize..4) {
        let r = rig();
        r.put(&webhook_flow(json!([print_step("a"), print_step("b")])));
        r.print.gate.arm(at, MODES[mode]);
        let hung = || r.print.gate.is_hung();
        let _ = r.sim.run_until_crash(async {
            let _ = r.engine.submit(event(1, 1, "id:1")).await;
            r.engine.run_until_idle().await;
        }, hung);
        r.print.gate.disarm();
        r.work();
        let run = &r.runs()[0];
        for step in ["a", "b"] {
            let key = BatchKey::parse(&format!("flow:{}:{step}", run.id)).unwrap();
            prop_assert!(r.fake_print.created_for(&key) <= 1);
        }
        prop_assert_eq!(run.state, RunState::Succeeded);
    }

    /// The backoff never exceeds its base and the base never exceeds `max_ms`.
    #[test]
    fn backoff_never_exceeds_bounds(
        initial in 100_u32..60_000, factor in 100_u16..=1000, max in 100_u32..600_000,
        n in 1_u8..=5, seed in any::<u64>(), ra in prop::option::of(0_u64..1_000_000),
    ) {
        let p = RetryPlan::new(Some(&RetrySpec {
            max_attempts: Some(5), initial_ms: Some(initial), factor_percent: Some(factor),
            max_ms: Some(max), jitter: Some(Jitter::Full) }), 5);
        let rng = SeededRng::new(seed);
        prop_assert!(p.base_ms(n) <= u64::from(max));
        let d = p.delay(n, &rng, ra.map(std::time::Duration::from_secs));
        prop_assert!(d.as_millis() <= u128::from(max) * 4 || ra.is_none());
        if ra.is_none() {
            prop_assert!(d.as_millis() <= u128::from(p.base_ms(n)));
        }
    }
}
