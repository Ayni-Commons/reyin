//! Fuzz target for the flow condition evaluator of `reyin-flow`: arbitrary bytes are taken
//! as a flow file; when the parser accepts a `when`, it is evaluated on payloads built from
//! the same bytes. No panic, deterministic result, and `not` of a result is its negation.
//! `cargo +nightly fuzz run fuzz_condition_eval`.
//!
//! Status: built, never run coverage-guided (the sanitizer build does not link on the
//! machine it was written on). The bounded stand-in is `crates/reyin-flow/tests/conditions.rs`
//! and its property tests.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_flow::lang::{EvalContext, RunFacts, TriggerFacts, evaluate};
use reyin_flow::{Condition, parse_flow};

fuzz_target!(|data: &[u8]| {
    let Ok(def) = parse_flow(data) else { return };
    let payload = serde_json::from_slice(data).unwrap_or(serde_json::Value::Null);
    let Ok(cx) = EvalContext::new(
        TriggerFacts {
            source: "s".into(),
            topic: "t".into(),
            received_at: "r".into(),
        },
        payload,
        RunFacts {
            id: "i".into(),
            flow: "f".into(),
            started_at: "s".into(),
            mode: "dry".into(),
        },
        1 << 20,
    ) else {
        return;
    };
    for step in &def.steps {
        if let Some(c) = &step.when {
            let r = evaluate(c, &cx);
            assert_eq!(r, evaluate(c, &cx));
            let n = Condition::Not(Box::new(c.clone()));
            if let (Ok(a), Ok(b)) = (r, evaluate(&n, &cx)) {
                assert_ne!(a, b);
            }
        }
    }
});
