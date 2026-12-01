//! Fuzz target for the run-time encoding of request addresses in `reyin-flow`: any value
//! (lossily taken from the bytes) in a path segment and in a query value. An accepted path
//! has exactly one segment for the value, passes the path rules and holds only ASCII;
//! an accepted query value holds no `&`, `#`, `?` or space; everything else is `Policy`.
//! `cargo +nightly fuzz run fuzz_encode_path_value`.
//!
//! Status: built, never run coverage-guided (the sanitizer build does not link on the
//! machine it was written on). The bounded stand-in is `crates/reyin-flow/tests/lang.rs`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_flow::lang::{
    EvalContext, EvalError, RunFacts, TriggerFacts, check_final_path, encoded_len, percent_encode,
    render_target,
};
use serde_json::{Map, json};

fuzz_target!(|data: &[u8]| {
    let v = String::from_utf8_lossy(data).into_owned();
    assert_eq!(percent_encode(&v).len(), encoded_len(&v));
    let Ok(cx) = EvalContext::new(
        TriggerFacts {
            source: "s".into(),
            topic: "t".into(),
            received_at: "r".into(),
        },
        json!({ "v": v }),
        RunFacts {
            id: "i".into(),
            flow: "f".into(),
            started_at: "s".into(),
            mode: "live".into(),
        },
        1 << 20,
    ) else {
        return;
    };
    let mut q = Map::new();
    q.insert("k".into(), json!("{{trigger.payload.v}}"));
    match render_target("/base/{{trigger.payload.v}}", Some(&q), &cx) {
        Ok(t) => {
            assert_eq!(t.path().split('/').count(), 3);
            assert!(t.path().is_ascii() && check_final_path(t.path()).is_ok());
            let s = t.query_string();
            assert_eq!(s.matches('=').count(), 1);
            assert!(!s.contains(['&', '#', '?', ' ']));
        }
        Err(e) => assert!(matches!(e, EvalError::Policy | EvalError::TooLarge)),
    }
});
