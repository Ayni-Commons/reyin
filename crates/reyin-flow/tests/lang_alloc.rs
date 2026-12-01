//! No single allocation of the language evaluators grows past a small bound on hostile
//! templates and values, and a value refused for its size is not copied first.
//! The bound is 1 MiB for a template of at most 64 KiB (the spans of a template with
//! thousands of placeholders are the largest block). Its own test binary because it
//! installs the counting allocator.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use reyin_alloc_probe::{CountingAlloc, max_request, reset};
use reyin_flow::lang::{
    EvalContext, MAX_RESULT_BYTES, RunFacts, TriggerFacts, interpolate, interpolate_text,
    render_target,
};
use serde_json::json;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[test]
fn hostile_templates_stay_small() {
    let big = "\u{e9}".repeat(1 << 20); // a 2 MiB value
    let cx = EvalContext::new(
        TriggerFacts {
            source: "s".into(),
            topic: "t".into(),
            received_at: "r".into(),
        },
        json!({"big": big, "arr": vec![json!({"k": "v"}); 20000], "n": 1, "s": "x"}),
        RunFacts {
            id: "i".into(),
            flow: "f".into(),
            started_at: "s".into(),
            mode: "live".into(),
        },
        16 << 20,
    )
    .unwrap();
    let max = MAX_RESULT_BYTES;
    let templates = [
        "{{trigger.payload.big}}".to_owned(),
        "a{{trigger.payload.big}}".to_owned(),
        "{{trigger.payload.arr}}".to_owned(),
        "{{trigger.payload.s}}".repeat(max / 22),
        "{{trigger.payload.n}}".repeat(max / 21),
        "{{".repeat(max / 2),
        "{{trigger.payload.s ?? \"".to_owned() + &"y".repeat(max),
        "x".repeat(max + 1),
        "\u{e9}".repeat(max / 2),
    ];
    for t in &templates {
        for f in [
            |t: &str, cx: &EvalContext| drop(interpolate(t, cx)),
            |t: &str, cx: &EvalContext| drop(interpolate_text(t, cx)),
            |t: &str, cx: &EvalContext| drop(render_target(&format!("/{t}"), None, cx)),
        ] {
            reset();
            f(t, &cx);
            assert!(
                max_request() <= 1024 * 1024,
                "a single allocation of {} bytes",
                max_request()
            );
        }
    }
}
