//! Fuzz target for the flow interpolation and request-address encoding of `reyin-flow`:
//! an arbitrary template and an arbitrary payload value go through `interpolate`,
//! `interpolate_text` and `render_target`. No panic; a result never exceeds the 64 KiB
//! cap; an accepted request path keeps one segment for the value and passes the path
//! rules; no single allocation above 1 MiB. `cargo +nightly fuzz run fuzz_interpolate`.
//!
//! Status: built, never run coverage-guided (the sanitizer build does not link on the
//! machine it was written on). The bounded stand-in is `crates/reyin-flow/tests/lang.rs`
//! and `lang_alloc.rs`; it is not a coverage-guided run and does not replace one.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_alloc_probe::{CountingAlloc, max_request, reset};
use reyin_flow::lang::{
    EvalContext, MAX_RESULT_BYTES, RunFacts, TriggerFacts, check_final_path, interpolate,
    interpolate_text, render_target,
};
use serde_json::json;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fuzz_target!(|data: &[u8]| {
    let split = data.first().map_or(0, |b| usize::from(*b)).min(data.len());
    let (value, template) = data.split_at(split);
    let (value, template) = (
        String::from_utf8_lossy(value).into_owned(),
        String::from_utf8_lossy(template).into_owned(),
    );
    let cx = EvalContext::new(
        TriggerFacts {
            source: "s".into(),
            topic: "t".into(),
            received_at: "r".into(),
        },
        json!({ "v": value, "n": 1 }),
        RunFacts {
            id: "i".into(),
            flow: "f".into(),
            started_at: "s".into(),
            mode: "live".into(),
        },
        1 << 20,
    )
    .expect("small payload");
    reset();
    if let Ok(v) = interpolate(&template, &cx) {
        if let Some(s) = v.as_str() {
            assert!(s.len() <= MAX_RESULT_BYTES);
        }
    }
    let _ = interpolate_text(&template, &cx);
    if let Ok(t) = render_target(&format!("/p/{template}"), None, &cx) {
        assert!(check_final_path(t.path()).is_ok());
    }
    if let Ok(t) = render_target("/p/{{trigger.payload.v}}", None, &cx) {
        assert_eq!(t.path().split('/').count(), 3);
    }
    assert!(
        max_request() <= 1024 * 1024,
        "allocation of {} bytes",
        max_request()
    );
});
