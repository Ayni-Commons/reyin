//! Paths, interpolation, deferred interpolation and the encoding of request addresses
//! (typed and text results, secrets, hostile request values, per-row mapping), plus bounded property tests that stand in for the fuzz
//! targets `fuzz_interpolate` and `fuzz_encode_path_value` where `cargo fuzz` does not link.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;
use reyin_flow::lang::{
    Context, EvalContext, EvalError, MAX_RESULT_BYTES, MAX_STEP_BYTES, RunFacts, TriggerFacts,
    check_final_path, interpolate, interpolate_text, percent_encode, render_target,
    resolve_mapping_row, resolve_params,
};
use reyin_flow::{ActionKind, Path};
use serde_json::{Map, Value, json};

fn cx_with(payload: Value) -> EvalContext {
    EvalContext::new(
        TriggerFacts {
            source: "shop".into(),
            topic: "orders/paid".into(),
            received_at: "2026-11-18T10:00:00Z".into(),
        },
        payload,
        RunFacts {
            id: "run-1".into(),
            flow: "my-flow".into(),
            started_at: "2026-11-18T10:00:01Z".into(),
            mode: "live".into(),
        },
        1 << 20,
    )
    .unwrap()
}

#[test]
fn interpolate_typed() {
    let cx = cx_with(
        json!({"n": 3, "f": 1.5, "b": true, "s": "hi", "o": {"a": 1}, "l": [1, 2], "e": ""}),
    );
    assert_eq!(interpolate("{{trigger.payload.n}}", &cx).unwrap(), json!(3));
    assert_eq!(
        interpolate("{{ trigger.payload.f }}", &cx).unwrap(),
        json!(1.5)
    );
    assert_eq!(
        interpolate("{{trigger.payload.b}}", &cx).unwrap(),
        json!(true)
    );
    assert_eq!(
        interpolate("{{trigger.payload.o}}", &cx).unwrap(),
        json!({"a": 1})
    );
    assert_eq!(
        interpolate("{{trigger.payload.l.1}}", &cx).unwrap(),
        json!(2)
    );
    assert_eq!(
        interpolate("{{trigger.payload.e}}", &cx).unwrap(),
        json!("")
    );
    // Text around it, or two placeholders: scalar text.
    assert_eq!(
        interpolate("#{{trigger.payload.n}}", &cx).unwrap(),
        json!("#3")
    );
    assert_eq!(
        interpolate("{{trigger.payload.n}} ", &cx).unwrap(),
        json!("3 ")
    );
    assert_eq!(
        interpolate(
            "{{trigger.payload.n}}/{{trigger.payload.b}}/{{trigger.payload.s}}",
            &cx
        )
        .unwrap(),
        json!("3/true/hi")
    );
    // Metadata and run facts.
    assert_eq!(
        interpolate("{{trigger.source}}", &cx).unwrap(),
        json!("shop")
    );
    assert_eq!(
        interpolate("{{trigger.received_at}}", &cx).unwrap(),
        json!("2026-11-18T10:00:00Z")
    );
    assert_eq!(
        interpolate("{{run.id}}:{{run.mode}}", &cx).unwrap(),
        json!("run-1:live")
    );
    // Text mode never keeps the type.
    assert_eq!(interpolate_text("{{trigger.payload.n}}", &cx).unwrap(), "3");
    // Literal text is returned as is; no placeholder means no change.
    assert_eq!(interpolate("plain", &cx).unwrap(), json!("plain"));
}

#[test]
fn interpolate_defaults() {
    let cx = cx_with(json!({"z": null, "s": "x"}));
    assert_eq!(
        interpolate("{{trigger.payload.none ?? \"d\"}}", &cx).unwrap(),
        json!("d")
    );
    assert_eq!(
        interpolate("{{trigger.payload.z ?? \"d\"}}", &cx).unwrap(),
        json!("d")
    );
    assert_eq!(
        interpolate("{{trigger.payload.s ?? \"d\"}}", &cx).unwrap(),
        json!("x")
    );
    assert_eq!(
        interpolate("a-{{trigger.payload.none ?? \"\\\"q\"}}", &cx).unwrap(),
        json!("a-\"q")
    );
}

#[test]
fn interpolate_errors() {
    let cx = cx_with(json!({"o": {"a": 1}, "l": [1], "z": null, "t": "{{trigger.payload.s}}"}));
    let e = |t: &str| interpolate(t, &cx).unwrap_err();
    assert_eq!(e("{{trigger.payload.none}}"), EvalError::MissingValue);
    assert_eq!(e("{{trigger.payload.z}}"), EvalError::MissingValue);
    assert_eq!(e("x{{trigger.payload.none}}"), EvalError::MissingValue);
    assert_eq!(e("x{{trigger.payload.o}}"), EvalError::NotScalar);
    assert_eq!(e("{{trigger.payload.l}}-"), EvalError::NotScalar);
    assert_eq!(e("{{item.x}}"), EvalError::MissingValue); // no row in this context
    assert_eq!(e("{{index}}"), EvalError::MissingValue);
    assert_eq!(e("{{"), EvalError::BadTemplate);
    assert_eq!(e("{{trigger.payload.a"), EvalError::BadTemplate);
    assert_eq!(e("{{ }}"), EvalError::BadTemplate);
    assert_eq!(
        e("{{trigger.payload.a.b.c.d.e.f.g.h.i.j.k.l}}"),
        EvalError::BadTemplate
    ); // 13 segments
    // A value is never expanded a second time.
    assert_eq!(
        interpolate("{{trigger.payload.t}}", &cx).unwrap(),
        json!("{{trigger.payload.s}}")
    );
    // None of the errors repeats anything: only fixed sentences.
    for err in [
        EvalError::MissingValue,
        EvalError::NotScalar,
        EvalError::Policy,
        EvalError::TooLarge,
    ] {
        assert!(err.to_string().len() < 80 && !err.retryable());
    }
}

#[test]
fn interpolate_cap() {
    let big = "a".repeat(MAX_RESULT_BYTES);
    let cx = cx_with(json!({"big": big, "arr": vec!["x".repeat(1000); 100], "one": "b"}));
    // Exactly at the cap is accepted, one byte over is refused.
    assert_eq!(
        interpolate("{{trigger.payload.big}}", &cx)
            .unwrap()
            .as_str()
            .unwrap()
            .len(),
        MAX_RESULT_BYTES
    );
    assert_eq!(
        interpolate("{{trigger.payload.big}}x", &cx),
        Err(EvalError::TooLarge)
    );
    // A typed object over the cap is refused without being copied.
    assert_eq!(
        interpolate("{{trigger.payload.arr}}", &cx),
        Err(EvalError::TooLarge)
    );
    // Many placeholders cannot add up beyond the cap.
    let many = "{{trigger.payload.big}}".repeat(3);
    assert_eq!(interpolate(&many, &cx), Err(EvalError::TooLarge));
    // A template over the cap is refused before it is scanned.
    assert_eq!(
        interpolate(&"y".repeat(MAX_RESULT_BYTES + 1), &cx),
        Err(EvalError::TooLarge)
    );
    // The whole step has a total too.
    let params = json!({"data": {"a": "{{trigger.payload.big}}", "b": "{{trigger.payload.big}}",
        "c": "{{trigger.payload.big}}", "d": "{{trigger.payload.big}}", "e": "{{trigger.payload.big}}"}});
    const { assert!(5 * MAX_RESULT_BYTES > MAX_STEP_BYTES) };
    assert_eq!(
        resolve_params(ActionKind::PrintLabel, &params, &cx),
        Err(EvalError::TooLarge)
    );
}

#[test]
fn secret_not_interpolatable() {
    let cx = cx_with(json!({"password": "hunter2", "secret": "s"}));
    for t in [
        "{{secret.x}}",
        "{{ secret.api }}",
        "{{env.HOME}}",
        "{{secrets.x}}",
        "{{vars}}",
        "{{trigger}}",
        "{{ \"x\" }}",
        "{{trigger.payload.password | raw}}",
        "{{ trigger.payload.password ?? secret.x }}",
        "{{{secret.x}}}",
    ] {
        assert!(Path::parse("secret.x").is_none());
        let r = interpolate(t, &cx);
        assert!(r.is_err(), "{t}");
        assert!(!format!("{r:?}").contains("hunter2"));
    }
    // The debug form of a context never prints its values.
    let shown = format!("{cx:?}");
    assert!(!shown.contains("hunter2") && !shown.contains("password"));
}

#[test]
fn context_reads_are_exactly_the_documented_paths() {
    let mut cx = cx_with(json!({"a": [10, {"b": 1}]}));
    cx.set_var("v", json!({"k": "x"})).unwrap();
    cx.set_step_output("s1", json!({"id": 7})).unwrap();
    let get = |p: &str| cx.json(&Path::parse(p).unwrap()).cloned();
    assert_eq!(get("trigger.payload.a.1.b"), Some(json!(1)));
    assert_eq!(get("trigger.payload.a.01"), None);
    assert_eq!(get("trigger.payload.a.9"), None);
    assert_eq!(get("vars.v.k"), Some(json!("x")));
    assert_eq!(get("vars.nope"), None);
    assert_eq!(get("steps.s1.output.id"), Some(json!(7)));
    assert_eq!(get("steps.s2.output"), None);
    // Only the documented metadata exists; nothing else below trigger or run.
    for p in [
        "trigger.secret",
        "trigger.headers",
        "trigger.signature",
        "run.token",
        "run.secret",
        "trigger.source.x",
    ] {
        assert_eq!(get(p), None, "{p}");
    }
    for p in [
        "trigger.source",
        "trigger.topic",
        "trigger.received_at",
        "run.id",
        "run.flow",
        "run.started_at",
        "run.mode",
    ] {
        assert!(get(p).is_some(), "{p}");
    }
    // `item` and `index` exist only for a row.
    assert_eq!(get("item.x"), None);
    let row = cx.with_row(json!({"x": 5}), 2, 4096).unwrap();
    assert_eq!(row.json(&Path::parse("item.x").unwrap()), Some(&json!(5)));
    assert_eq!(row.json(&Path::parse("index").unwrap()), Some(&json!(2)));
    assert_eq!(cx.json(&Path::parse("index").unwrap()), None);
}

#[test]
fn context_bounds() {
    let mut cx = cx_with(json!({}));
    for i in 0..64 {
        cx.set_var(&format!("v{i}"), json!(i)).unwrap();
    }
    assert_eq!(cx.set_var("extra", json!(1)), Err(EvalError::TooLarge));
    cx.set_var("v0", json!("replaced")).unwrap(); // replacing is not adding
    assert_eq!(
        cx.set_var("v1", json!("x".repeat(70_000))),
        Err(EvalError::TooLarge)
    );
    // A step output is bounded in size too; a huge array is refused without being walked.
    assert_eq!(
        cx.set_step_output("big", json!("x".repeat(2 << 20))),
        Err(EvalError::TooLarge)
    );
    assert_eq!(
        cx.set_step_output("arr", Value::Array(vec![json!(0); 600_000])),
        Err(EvalError::TooLarge)
    );
    assert!(
        cx.set_step_output("ok", json!({"a": "x".repeat(1000)}))
            .is_ok()
    );
    let mut deep = json!(1);
    for _ in 0..40 {
        deep = json!([deep]);
    }
    assert_eq!(cx.set_var("v2", deep.clone()), Err(EvalError::TooComplex));
    assert_eq!(cx.set_step_output("s", deep), Err(EvalError::TooComplex));
    assert!(
        EvalContext::new(
            TriggerFacts {
                source: "a".into(),
                topic: "b".into(),
                received_at: "c".into()
            },
            json!("x".repeat(5000)),
            RunFacts {
                id: "a".into(),
                flow: "b".into(),
                started_at: "c".into(),
                mode: "d".into()
            },
            1000,
        )
        .is_err()
    );
}

/// Hostile values in `path` and `query` placeholders leave the called
/// path unchanged. Each is either encoded inside its own segment or refused (`Policy`).
#[test]
fn hostile_path_values_leave_path_unchanged() {
    let hostile = [
        "../x?y#z",
        "..",
        ".",
        "%2e%2e",
        "%2E%2E%2F",
        "a/b",
        "/",
        "//",
        "\\",
        "..\\x",
        "?a=b",
        "#f",
        "@h",
        "h@evil.example",
        "http://evil.example/",
        "a;b",
        "..;/admin",
        "a%00b",
        "a\u{0}b",
        "a\nb",
        "a\r\nHost: x",
        "\u{202e}x",
        "\u{200b}",
        "%25",
        "%252e",
        "x y",
        "é",
        "",
        "~",
        "a.b",
        "...",
        " ",
    ];
    for v in hostile {
        let cx = cx_with(json!({"v": v}));
        match render_target("/items/{{trigger.payload.v}}/detail", None, &cx) {
            Ok(t) => {
                // Accepted: the path still has exactly the shape /items/<one segment>/detail.
                let p = t.path();
                let segs: Vec<&str> = p.split('/').collect();
                assert_eq!(segs.len(), 4, "{v:?} -> {p}");
                assert_eq!(
                    (segs[0], segs[1], segs[3]),
                    ("", "items", "detail"),
                    "{v:?} -> {p}"
                );
                assert!(
                    !segs[2].is_empty() && segs[2] != "." && segs[2] != "..",
                    "{v:?} -> {p}"
                );
                assert!(check_final_path(p).is_ok());
                assert!(
                    !p.contains(['?', '#', '@', '\\', ';', ' ', '\n', '\r']) && p.is_ascii(),
                    "{p}"
                );
            }
            Err(e) => assert_eq!(e, EvalError::Policy, "{v:?}"),
        }
        // The same value in a query is one value: nothing can end it or start another.
        let mut q = Map::new();
        q.insert("k".into(), json!("{{trigger.payload.v}}"));
        match render_target("/items", Some(&q), &cx) {
            Ok(t) => {
                let s = t.query_string();
                assert_eq!(s.matches('=').count(), 1, "{v:?} -> {s}");
                assert!(
                    !s.contains(['&', '#', '?', ' ', '+', '/', '@']),
                    "{v:?} -> {s}"
                );
                assert_eq!(t.path(), "/items");
            }
            Err(e) => assert_eq!(e, EvalError::Policy, "{v:?}"),
        }
    }
    // Some harmless values pass and are encoded.
    let cx = cx_with(json!({"v": "ab 12~x.y"}));
    assert_eq!(
        render_target("/i/{{trigger.payload.v}}", None, &cx)
            .unwrap()
            .path(),
        "/i/ab%2012~x.y"
    );
    // These are refused outright.
    for v in [
        "..", ".", "a/b", "../x?y#z", "%2e%2e", "a%b", "", "a\u{0}b", "..;/x",
    ] {
        let cx = cx_with(json!({"v": v}));
        assert_eq!(
            render_target("/i/{{trigger.payload.v}}", None, &cx).unwrap_err(),
            EvalError::Policy,
            "{v:?}"
        );
    }
    // A default is a value too.
    let cx = cx_with(json!({}));
    assert_eq!(
        render_target("/i/{{trigger.payload.n ?? \"..\"}}", None, &cx),
        Err(EvalError::Policy)
    );
    assert_eq!(
        render_target("/i/{{trigger.payload.n ?? \"../../admin\"}}", None, &cx),
        Err(EvalError::Policy)
    );
    assert_eq!(
        render_target("/i/{{trigger.payload.n ?? \"@evil.example/x\"}}", None, &cx),
        Err(EvalError::Policy)
    );
    assert_eq!(
        render_target("/i/{{trigger.payload.n ?? \"ok\"}}", None, &cx)
            .unwrap()
            .path(),
        "/i/ok"
    );
    // A literal path from a hand-built or older file is re-checked as well.
    assert_eq!(render_target("/a/../b", None, &cx), Err(EvalError::Policy));
    assert_eq!(render_target("a/b", None, &cx), Err(EvalError::Policy));
    assert_eq!(render_target("//evil/x", None, &cx), Err(EvalError::Policy));
    assert_eq!(
        render_target("/a/%2e%2e/b", None, &cx),
        Err(EvalError::Policy)
    );
    assert_eq!(
        render_target("/a/%252e/b", None, &cx),
        Err(EvalError::Policy)
    );
    // A number or boolean query value is text; a missing one is MissingValue before any request.
    let mut q = Map::new();
    q.insert("n".into(), json!(5));
    q.insert("b".into(), json!(true));
    q.insert("a b".into(), json!("x&y"));
    let t = render_target("/i", Some(&q), &cx).unwrap();
    assert_eq!(t.query_string(), "a%20b=x%26y&b=true&n=5");
    q.insert("m".into(), json!("{{trigger.payload.none}}"));
    assert_eq!(
        render_target("/i", Some(&q), &cx),
        Err(EvalError::MissingValue)
    );
    q.insert("m".into(), json!(["x"]));
    assert_eq!(
        render_target("/i", Some(&q), &cx),
        Err(EvalError::NotScalar)
    );
}

#[test]
fn encoding_is_exact() {
    assert_eq!(percent_encode(""), "");
    assert_eq!(percent_encode("AZaz09-._~"), "AZaz09-._~");
    assert_eq!(
        percent_encode("a/b?c#d@e%f g;h"),
        "a%2Fb%3Fc%23d%40e%25f%20g%3Bh"
    );
    assert_eq!(percent_encode("é€"), "%C3%A9%E2%82%AC");
    assert_eq!(percent_encode("\u{0}"), "%00");
}

#[test]
fn params_resolve_before_the_executor_and_mapping_is_deferred() {
    let cx = cx_with(json!({"who": "Ana", "rows": [{"sku": "A1"}], "qty": 4, "id": "42"}));
    // print_label: strings resolved (typed when one placeholder), keys never.
    let p = json!({"template": "tpl", "copies": 2, "data": {"{{x}}": "{{trigger.payload.who}}", "n": "{{trigger.payload.qty}}", "t": "Dear {{trigger.payload.who}}"}});
    let r = resolve_params(ActionKind::PrintLabel, &p, &cx).unwrap();
    assert_eq!(
        r.params,
        json!({"template": "tpl", "copies": 2, "data": {"{{x}}": "Ana", "n": 4, "t": "Dear Ana"}})
    );
    assert!(r.target.is_none());
    // A missing value anywhere fails the step before the executor.
    let p = json!({"data": {"a": "ok", "b": ["x", "{{trigger.payload.none}}"]}});
    assert_eq!(
        resolve_params(ActionKind::PrintLabel, &p, &cx),
        Err(EvalError::MissingValue)
    );
    // http_request: path and query come back encoded in the target.
    let p = json!({"connection": "shop", "method": "GET", "path": "/orders/{{trigger.payload.id}}",
        "query": {"who": "{{trigger.payload.who}}"}, "body": {"id": "{{trigger.payload.id}}"}});
    let r = resolve_params(ActionKind::HttpRequest, &p, &cx).unwrap();
    let t = r.target.unwrap();
    assert_eq!(
        (t.path(), t.query_string().as_str()),
        ("/orders/42", "who=Ana")
    );
    assert_eq!(
        r.params,
        json!({"connection": "shop", "method": "GET", "body": {"id": "42"}})
    );
}

/// `run_batch.mapping` reaches the executor unresolved and is resolved per row.
#[test]
fn mapping_deferred_interpolation() {
    let cx = cx_with(json!({"rows": [{"sku": "A1"}], "prefix": "P-"}));
    let p = json!({"template": "t", "printer": "p", "rows": "{{trigger.payload.rows}}",
        "mapping": {"sku": "{{item.sku}}", "n": "{{index}}", "lbl": "{{trigger.payload.prefix}}{{item.sku}}", "c": 3}});
    let r = resolve_params(ActionKind::RunBatch, &p, &cx).unwrap();
    // rows resolved (typed), mapping exactly as written: item and index are not resolved here.
    assert_eq!(r.params["rows"], json!([{"sku": "A1"}]));
    assert_eq!(r.params["mapping"], p["mapping"]);
    // The executor resolves it per row with the row scope.
    let row0 = cx.with_row(json!({"sku": "A1"}), 0, 1024).unwrap();
    let m = resolve_mapping_row(&r.params["mapping"], &row0).unwrap();
    assert_eq!(
        Value::Object(m),
        json!({"sku": "A1", "n": 0, "lbl": "P-A1", "c": 3})
    );
    // A missing value in a row is a per-row MissingValue; other rows are unaffected.
    let row1 = cx.with_row(json!({"other": 1}), 1, 1024).unwrap();
    assert_eq!(
        resolve_mapping_row(&r.params["mapping"], &row1),
        Err(EvalError::MissingValue)
    );
    let row2 = cx.with_row(json!({"sku": "B2"}), 2, 1024).unwrap();
    assert!(resolve_mapping_row(&r.params["mapping"], &row2).is_ok());
    // A row value that is an object cannot become a label value.
    let row3 = cx.with_row(json!({"sku": {"a": 1}}), 3, 1024).unwrap();
    assert_eq!(
        resolve_mapping_row(&json!({"sku": "{{item.sku}}"}), &row3),
        Err(EvalError::NotScalar)
    );
    assert_eq!(
        resolve_mapping_row(&json!({"sku": ["x"]}), &row3),
        Err(EvalError::NotScalar)
    );
    // Outside a mapping `item` has no value: the engine fails the step, never prints.
    let p = json!({"data": {"a": "{{item.sku}}"}});
    assert_eq!(
        resolve_params(ActionKind::PrintLabel, &p, &cx),
        Err(EvalError::MissingValue)
    );
}

#[test]
fn hostile_params_are_refused_cheaply() {
    let cx = cx_with(json!({"x": 1}));
    let mut deep = json!("{{trigger.payload.x}}");
    for _ in 0..40 {
        deep = json!({"a": deep});
    }
    assert_eq!(
        resolve_params(ActionKind::PrintLabel, &json!({"data": deep}), &cx),
        Err(EvalError::TooComplex)
    );
    assert_eq!(
        resolve_params(ActionKind::PrintLabel, &json!([1]), &cx),
        Err(EvalError::BadTemplate)
    );
    assert_eq!(
        resolve_params(ActionKind::HttpRequest, &json!({"query": {}}), &cx),
        Err(EvalError::BadTemplate)
    );
    assert_eq!(
        resolve_mapping_row(&json!(1), &cx),
        Err(EvalError::BadTemplate)
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Any text is a template that either resolves within the cap or errors; never a panic.
    #[test]
    fn interpolate_never_panics_and_stays_bounded(t in "\\PC{0,300}", v in "\\PC{0,100}") {
        let cx = cx_with(json!({"v": v, "n": 5}));
        if let Ok(r) = interpolate(&t, &cx) {
            prop_assert!(r.to_string().len() <= 6 * MAX_STEP_BYTES);
        }
        let _ = interpolate_text(&t, &cx);
        let _ = render_target(&t, None, &cx);
    }

    /// Templates made of the real syntax pieces, mixed with hostile values.
    #[test]
    fn placeholder_soup(parts in prop::collection::vec(
        prop::sample::select(vec!["{{", "}}", " ", "trigger.payload.v", "trigger.payload.n", "??", "\"d\"", "\"", "\\", "/", "..", "x", "{{trigger.payload.v}}", "{{ trigger.payload.n ?? \"q\" }}", "item.a", "%", "?"]),
        0..30), v in "\\PC{0,40}") {
        let t: String = parts.concat();
        let cx = cx_with(json!({"v": v, "n": 5}));
        let _ = interpolate(&t, &cx);
        let _ = render_target(&format!("/p/{t}"), None, &cx);
    }

    /// Property form of the encoding rule: whatever the value, an accepted path has the shape
    /// `/base/<one segment>` and passes the path rules; an encoded value never changes the
    /// segment count.
    #[test]
    fn encoded_value_stays_in_one_segment(v in "\\PC{0,60}") {
        let cx = cx_with(json!({"v": v}));
        match render_target("/base/{{trigger.payload.v}}", None, &cx) {
            Ok(t) => {
                let p = t.path();
                prop_assert_eq!(p.split('/').count(), 3);
                prop_assert!(p.is_ascii() && !p.contains(['?', '#', '@', ' ', '\\']));
                prop_assert!(check_final_path(p).is_ok());
            }
            Err(e) => prop_assert_eq!(e, EvalError::Policy),
        }
        let enc = percent_encode(&v);
        prop_assert_eq!(enc.len(), reyin_flow::lang::encoded_len(&v));
        prop_assert!(enc.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~%".contains(&b)));
    }
}
