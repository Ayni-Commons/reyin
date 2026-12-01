//! Redacted history excerpts (spec section 7.2, FL-59).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use reyin_flow::history::{REDACTED, TRUNCATED, is_secret_key, output_excerpt, payload_excerpt};
use reyin_flow::ports::payload_fits;
use reyin_flow::{FlowDef, limits, parse_flow};
use serde_json::{Value, json};

fn def_with(history: Value) -> FlowDef {
    let mut f = json!({"format": "reyin-flow", "format_version": 1, "id": "h", "name": "H",
        "revision": 1, "trigger": {"kind": "manual"},
        "steps": [{"id": "s", "kind": "set_variable", "params": {"name": "x", "value": "1"}}]});
    f["history"] = history;
    parse_flow(&serde_json::to_vec(&f).unwrap()).unwrap()
}

fn excerpt(payload: &Value, history: Value) -> Value {
    payload_excerpt(payload, def_with(history).history.as_ref())
}

#[test]
fn scalars_are_redacted_by_default_and_shape_is_kept() {
    let p = json!({"id": 5, "paid": true, "name": "Ada", "lines": [{"sku": "A"}, {"sku": "B"}], "gap": null});
    let e = payload_excerpt(&p, None);
    assert_eq!(
        e,
        json!({"id": REDACTED, "paid": REDACTED, "name": REDACTED,
               "lines": [{"sku": REDACTED}, {"sku": REDACTED}], "gap": null})
    );
}

#[test]
fn keep_shows_values_and_redact_wins_under_a_kept_parent() {
    let p = json!({"order": {"name": "#1001", "zip": "01310", "note": "n"}, "buyer": "Ada"});
    let e = excerpt(
        &p,
        json!({"keep": ["trigger.payload.order"], "redact": ["trigger.payload.order.zip"]}),
    );
    assert_eq!(e["order"]["name"], json!("#1001"));
    assert_eq!(e["order"]["note"], json!("n"));
    assert_eq!(e["order"]["zip"], json!(REDACTED));
    assert_eq!(e["buyer"], json!(REDACTED));
}

#[test]
fn keep_reaches_into_arrays_by_index() {
    let p = json!({"lines": [{"sku": "A"}, {"sku": "B"}]});
    let e = excerpt(&p, json!({"keep": ["trigger.payload.lines.1.sku"]}));
    assert_eq!(e["lines"][0]["sku"], json!(REDACTED));
    assert_eq!(e["lines"][1]["sku"], json!("B"));
}

#[test]
fn credential_keys_are_replaced_whatever_keep_says() {
    let p = json!({"Authorization": "Bearer abc", "cookie": "c=1", "x-secret": 1,
        "token": {"a": "b"}, "Password": "p", "api_key": "k", "api-key": "k",
        "signature": "s", "HMAC": "h", "fine": "ok"});
    let e = excerpt(&p, json!({"keep": ["trigger.payload"]}));
    for k in [
        "Authorization",
        "cookie",
        "x-secret",
        "token",
        "Password",
        "api_key",
        "api-key",
        "signature",
        "HMAC",
    ] {
        assert_eq!(e[k], json!(REDACTED), "{k}");
        assert!(is_secret_key(k), "{k}");
    }
    assert_eq!(e["fine"], json!("ok"));
    assert!(!is_secret_key("order_name"));
}

#[test]
fn a_kept_value_that_looks_like_a_credential_is_still_replaced() {
    let p = json!({"note": concat!("sk_live_", "abcdefghijklmnopqrstuvwx")});
    let e = excerpt(&p, json!({"keep": ["trigger.payload.note"]}));
    assert_eq!(e["note"], json!(REDACTED));
}

#[test]
fn an_excerpt_is_bounded_and_says_it_was_cut() {
    let big: Vec<Value> = (0..400)
        .map(|i| json!({"k": format!("value-{i}"), "n": i}))
        .collect();
    let p = json!({"rows": big, "long": "x".repeat(10_000)});
    let e = excerpt(&p, json!({"keep": ["trigger.payload"]}));
    assert!(payload_fits(&e, limits::MAX_EXCERPT_BYTES));
    assert!(serde_json::to_string(&e).unwrap().contains(TRUNCATED));
    // A kept string is cut on a character boundary.
    let q = json!({"s": "é".repeat(1000)});
    let e = excerpt(&q, json!({"keep": ["trigger.payload.s"]}));
    let s = e["s"].as_str().unwrap();
    assert!(s.ends_with(TRUNCATED) && s.chars().count() < 300);
}

#[test]
fn deep_values_are_cut() {
    let mut v = json!("leaf");
    for _ in 0..20 {
        v = json!({"a": v});
    }
    let e = payload_excerpt(&v, None);
    assert!(serde_json::to_string(&e).unwrap().contains(TRUNCATED));
}

#[test]
fn a_step_output_shows_shape_only() {
    let e = output_excerpt(&json!({"status": 200, "body": {"email": "a@b.test", "id": 4}}));
    assert_eq!(
        e,
        json!({"status": REDACTED, "body": {"email": REDACTED, "id": REDACTED}})
    );
}

#[test]
fn a_hostile_payload_never_breaks_the_bound() {
    // Many keys, long keys, nested arrays: always within the limit, never a panic.
    let mut m = serde_json::Map::new();
    for i in 0..500 {
        m.insert(
            format!("{}{i}", "k".repeat(60)),
            json!([[1, 2], ["x"], {"a": i}]),
        );
    }
    let e = payload_excerpt(&Value::Object(m), None);
    assert!(payload_fits(&e, limits::MAX_EXCERPT_BYTES));
}

/// Documented limit (see the guide): object key names are shape, so they are shown. A
/// payload keyed by buyer data would show those keys; values are never shown.
#[test]
fn excerpt_shows_key_names_but_never_values_documented_limit() {
    let p = json!({"canary-key-name": "CANARY-VALUE-1", "list": [{"inner-key": "CANARY-VALUE-2"}]});
    let e = payload_excerpt(&p, None);
    let text = serde_json::to_string(&e).unwrap();
    assert!(text.contains("canary-key-name"), "keys are shape");
    assert!(!text.contains("CANARY-VALUE"), "values never");
}
