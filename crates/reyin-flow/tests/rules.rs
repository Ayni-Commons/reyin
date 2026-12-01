//! Rules of the flow file format that the vector files do not spell out one by one:
//! limits, numbers, versions, conditions, placeholders, paths, secrets, hostile input,
//! deferred features and the dependency rule.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use reyin_flow::{IssueCode, limits, parse_flow, parse_flow_checked};
use serde_json::{Value, json};

fn flow(steps: Value) -> Value {
    json!({"format": "reyin-flow", "format_version": 1, "id": "t", "name": "T", "revision": 1,
        "trigger": {"kind": "manual"}, "steps": steps})
}

fn var(value: Value) -> Value {
    json!([{"id": "s1", "kind": "set_variable", "params": {"name": "x", "value": value}}])
}

fn shop(step_params: Value) -> Value {
    let mut f = flow(json!([{"id": "call", "kind": "http_request", "params": step_params}]));
    f["requires"] = json!({"connections": [{"alias": "shop", "kind": "shopify"}]});
    f
}

fn http(extra: Value) -> Value {
    let mut p = json!({"connection": "shop", "method": "POST", "path": "/orders"});
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    shop(p)
}

fn codes(v: &Value) -> Vec<&'static str> {
    match parse_flow(&serde_json::to_vec(v).unwrap()) {
        Ok(_) => Vec::new(),
        Err(i) => i.iter().map(|i| i.code.as_str()).collect(),
    }
}

fn first(v: &Value) -> String {
    codes(v)
        .first()
        .map(|c| (*c).to_owned())
        .unwrap_or_default()
}

fn ok(v: &Value) {
    let r = parse_flow(&serde_json::to_vec(v).unwrap());
    assert!(r.is_ok(), "{r:?}");
}

#[test]
fn format_limits_match_spec() {
    assert_eq!(limits::MAX_FILE_BYTES, 32 * 1024);
    assert_eq!(limits::MAX_DEPTH, 32);
    assert_eq!(limits::MAX_SAFE_INT, 9_007_199_254_740_991);
    assert_eq!(
        (limits::NAME_CHARS.start(), limits::NAME_CHARS.end()),
        (&1, &120)
    );
    assert_eq!(limits::MAX_DESCRIPTION_CHARS, 1000);
    assert_eq!(
        (limits::REVISION.start(), limits::REVISION.end()),
        (&1, &1_000_000)
    );
    assert_eq!((limits::STEPS.start(), limits::STEPS.end()), (&1, &50));
    assert_eq!(limits::MAX_VARS, 64);
    assert_eq!(
        (
            limits::MAX_CONNECTIONS,
            limits::MAX_PRINTERS,
            limits::MAX_TEMPLATES
        ),
        (16, 8, 16)
    );
    assert_eq!(
        (limits::MAX_FLOW_ID, limits::MAX_STEP_ID, limits::MAX_KIND),
        (64, 40, 32)
    );
    assert_eq!(
        (limits::RECONCILE_SECS.start(), limits::RECONCILE_SECS.end()),
        (&300, &86_400)
    );
    assert_eq!(
        (
            limits::POLL_EVERY_SECS.start(),
            limits::POLL_EVERY_SECS.end()
        ),
        (&60, &86_400)
    );
    assert_eq!(
        (
            limits::SCHEDULE_EVERY_SECS.start(),
            limits::SCHEDULE_EVERY_SECS.end()
        ),
        (&60, &604_800)
    );
    assert_eq!(
        (limits::RETRY_ATTEMPTS.start(), limits::RETRY_ATTEMPTS.end()),
        (&1, &5)
    );
    assert_eq!(
        (
            limits::RETRY_INITIAL_MS.start(),
            limits::RETRY_INITIAL_MS.end()
        ),
        (&100, &60_000)
    );
    assert_eq!(
        (
            limits::RETRY_FACTOR_PERCENT.start(),
            limits::RETRY_FACTOR_PERCENT.end()
        ),
        (&100, &1000)
    );
    assert_eq!(
        (limits::RETRY_MAX_MS.start(), limits::RETRY_MAX_MS.end()),
        (&100, &600_000)
    );
    assert_eq!(
        (limits::TIMEOUT_MS.start(), limits::TIMEOUT_MS.end()),
        (&1000, &120_000)
    );
    assert_eq!(
        (
            limits::MAX_CONDITION_DEPTH,
            limits::MAX_CONDITION_NODES,
            limits::MAX_CONDITION_LIST,
            limits::MAX_IN_LIST
        ),
        (8, 64, 16, 64)
    );
    assert_eq!(
        (limits::MAX_PATH_SEGMENTS, limits::MAX_SEGMENT_CHARS),
        (12, 64)
    );
    assert_eq!(
        (
            limits::MAX_PRINTS_PER_RUN.end(),
            limits::MAX_PRINTS_PER_DAY.end()
        ),
        (&100, &300)
    );
    assert_eq!(
        (
            limits::RUN_TIMEOUT_SECS.start(),
            limits::RUN_TIMEOUT_SECS.end()
        ),
        (&10, &3600)
    );
    assert_eq!(limits::MAX_RUNS_IN_FLIGHT.end(), &4);
    assert_eq!(
        (
            limits::MAX_HISTORY_PATHS,
            limits::MAX_META_KEYS,
            limits::MAX_META_VALUE_CHARS
        ),
        (32, 16, 256)
    );
    assert_eq!(
        (
            limits::MAX_DATA_KEYS,
            limits::COPIES.end(),
            limits::CHUNK.end()
        ),
        (64, &100, &1000)
    );
    assert_eq!(
        (limits::MAX_PARAM_STRING_BYTES, limits::MAX_PARAMS_BYTES),
        (64 * 1024, 128 * 1024)
    );
    assert_eq!(limits::MAX_ISSUES, 100);
}

#[test]
fn flow_file_limit_equals_api_inline_limit() {
    let body = serde_json::to_string(&flow(var(json!("v")))).unwrap();
    let pad = |n: usize| {
        let mut s = body.clone().into_bytes();
        s.extend(std::iter::repeat_n(b' ', n - s.len()));
        s
    };
    assert!(parse_flow(&pad(limits::MAX_FILE_BYTES)).is_ok());
    let e = parse_flow(&pad(limits::MAX_FILE_BYTES + 1)).unwrap_err();
    assert_eq!(e[0].code, IssueCode::TooLarge);
}

#[test]
fn json_depth_limit_is_exact() {
    // Objects: root 1, steps 2, step 3, params 4: the value starts at depth 5.
    let nest = |extra: usize| {
        let mut v = json!("leaf");
        for _ in 0..extra {
            v = json!([v]);
        }
        v
    };
    ok(&flow(var(nest(limits::MAX_DEPTH - 4))));
    assert_eq!(first(&flow(var(nest(limits::MAX_DEPTH - 3)))), "too_deep");
}

#[test]
fn version_gate() {
    let mut f = flow(var(json!("v")));
    for (v, want) in [
        (json!(0), "wrong_format"),
        (json!(-1), "wrong_format"),
        (json!(2), "unsupported_version"),
        (json!("1"), "wrong_type"),
        (json!(true), "wrong_type"),
    ] {
        f["format_version"] = v;
        assert_eq!(codes(&f), vec![want]);
    }
    f.as_object_mut().unwrap().remove("format_version");
    assert_eq!(codes(&f), vec!["missing_field"]);
    // A wrong type of file gets one clear answer, not a pile of field errors.
    assert_eq!(
        codes(&json!({"format": "x", "format_version": 9, "bogus": 1})),
        vec!["wrong_format", "unsupported_version"]
    );
}

#[test]
fn number_rules_vectors() {
    for bad in ["1.0", "-1.5", "1e3", "1E3", "1e-3", "0.5"] {
        let t = format!(r#"{{"format":"reyin-flow","format_version":1,"revision":{bad}}}"#);
        assert_eq!(
            parse_flow(t.as_bytes()).unwrap_err()[0].code,
            IssueCode::FloatNotAllowed,
            "{bad}"
        );
    }
    for (bad, code) in [
        ("9007199254740992", "number_range"),
        ("-9007199254740992", "number_range"),
        ("99999999999999999999999999", "number_range"),
        ("01", "syntax"),
        ("-", "syntax"),
        ("+1", "syntax"),
    ] {
        let t = format!(r#"{{"format":"reyin-flow","format_version":1,"revision":{bad}}}"#);
        assert_eq!(
            parse_flow(t.as_bytes()).unwrap_err()[0].code.as_str(),
            code,
            "{bad}"
        );
    }
    // The largest safe integers are fine as defaults, and decimals are written as strings.
    let mut f = flow(var(json!("10.50")));
    f["vars"] = json!([{"name": "a", "default": 9_007_199_254_740_991_i64}, {"name": "b", "default": -9_007_199_254_740_991_i64}]);
    ok(&f);
}

#[test]
fn syntax_errors_are_reported_not_panicked() {
    for bad in [
        "{",
        "}",
        "[1,]",
        r#"{"a":}"#,
        r#"{"a" 1}"#,
        "nul",
        "tru",
        r#"{"a":1,}"#,
        "\"x",
        "{\"a\":\"\\x\"}",
        "{\"a\":\"\\u12\"}",
        "NaN",
        "Infinity",
    ] {
        let r = parse_flow(bad.as_bytes()).unwrap_err();
        assert_eq!(r.len(), 1, "{bad}");
        assert!(
            ["syntax", "too_deep"].contains(&r[0].code.as_str()),
            "{bad}: {}",
            r[0].code
        );
    }
}

#[test]
fn control_characters_are_refused_everywhere() {
    for c in [
        "\\u0000", "\\n", "\\t", "\\u007f", "\\u0085", "\\u2028", "\\u2029", "\\u202e", "\\u2066",
        "\\u200e", "\\ufeff",
    ] {
        let t = format!(
            r#"{{"format":"reyin-flow","format_version":1,"id":"a","name":"x{c}y","revision":1,"trigger":{{"kind":"manual"}},"steps":[]}}"#
        );
        assert_eq!(
            parse_flow(t.as_bytes()).unwrap_err()[0].code,
            IssueCode::ControlCharacter,
            "{c}"
        );
        // In a key as well.
        let t = format!(r#"{{"format":"reyin-flow","format_version":1,"k{c}":1}}"#);
        assert_eq!(
            parse_flow(t.as_bytes()).unwrap_err()[0].code,
            IssueCode::ControlCharacter,
            "key {c}"
        );
    }
    // A raw control byte inside a string is refused too.
    assert_eq!(
        parse_flow(b"{\"a\":\"x\x01y\"}").unwrap_err()[0].code,
        IssueCode::ControlCharacter
    );
}

#[test]
fn duplicate_keys_are_found_after_unescaping() {
    let e = parse_flow(br#"{"format":"reyin-flow","for\u006dat":"x"}"#).unwrap_err();
    assert_eq!(e[0].code, IssueCode::DuplicateKey);
    assert_eq!(e[0].pointer, "/format");
}

#[test]
fn surrogate_pairs_are_valid_and_lone_ones_are_not() {
    let mut f = flow(var(json!("v")));
    f["name"] = json!("pair \u{1F3F7}");
    ok(&f);
    let text = serde_json::to_string(&f)
        .unwrap()
        .replace('\u{1F3F7}', "\\ud83c\\udff7");
    assert!(parse_flow(text.as_bytes()).is_ok());
    for lone in ["\\ud800x", "\\udc00", "\\ud800\\u0041", "\\udbff\\ud800"] {
        let t = format!(r#"{{"name":"{lone}"}}"#);
        assert_eq!(
            parse_flow(t.as_bytes()).unwrap_err()[0].code,
            IssueCode::BadUnicode,
            "{lone}"
        );
    }
}

#[test]
fn unknown_fields_are_refused_at_every_level() {
    let mut f = flow(var(json!("v")));
    f["steps"][0]["bogus"] = json!(1);
    assert_eq!(codes(&f), vec!["unknown_field"]);
    let mut f = flow(var(json!("v")));
    f["trigger"]["bogus"] = json!(1);
    assert_eq!(codes(&f), vec!["unknown_field"]);
    let mut f = flow(var(json!("v")));
    f["limits"] = json!({"bogus": 1});
    assert_eq!(codes(&f), vec!["unknown_field"]);
    let mut f = flow(var(json!("v")));
    f["steps"][0]["params"]["bogus"] = json!(1);
    assert_eq!(codes(&f), vec!["unknown_field"]);
    let mut f = flow(var(json!("v")));
    f["meta"] = json!({"no-prefix": "a"});
    assert_eq!(codes(&f), vec!["unknown_field"]);
}

#[test]
fn deferred_features_are_rejected_and_other_issues_still_reported() {
    // The deferred item and an unrelated error are both reported.
    let mut f = flow(var(json!("v")));
    f["on_failure"] = json!([]);
    f["steps"][0]["for_each"] = json!({"over": "trigger.payload.x"});
    f["bogus"] = json!(1);
    let c = codes(&f);
    assert_eq!(c.iter().filter(|c| **c == "deferred_feature").count(), 2);
    assert!(c.contains(&"unknown_field"));
    // Even an empty on_failure is the deferred feature.
    let mut f = flow(var(json!("v")));
    f["on_failure"] = json!([]);
    assert_eq!(codes(&f), vec!["deferred_feature"]);
    let mut f = flow(var(json!("v")));
    f["trigger"] = json!({"kind": "schedule", "every_secs": 60, "timezone": "UTC"});
    assert_eq!(codes(&f), vec!["deferred_feature"]);
    // JSON Schema is not shipped and an unknown trigger kind is a plain bad value.
    let mut f = flow(var(json!("v")));
    f["trigger"] = json!({"kind": "cron"});
    assert_eq!(codes(&f), vec!["bad_value"]);
}

#[test]
fn business_key_rules() {
    let mut f = flow(
        json!([{"id": "p", "kind": "print_label", "params": {"template": "t", "printer": "p", "data": {}}}]),
    );
    f["requires"] = json!({"connections": [{"alias": "shop", "kind": "shopify"}], "printers": [{"alias": "p"}], "templates": [{"alias": "t"}]});
    f["limits"] = json!({"max_prints_per_run": 1});
    // Manual and schedule triggers need no key.
    ok(&f);
    f["trigger"] = json!({"kind": "schedule", "every_secs": 60});
    ok(&f);
    for kind in [
        json!({"kind": "webhook", "connection": "shop", "topic": "a/b"}),
        json!({"kind": "poll", "connection": "shop", "resource": "orders", "every_secs": 60}),
    ] {
        f["trigger"] = kind.clone();
        assert_eq!(codes(&f), vec!["missing_business_key"]);
        let mut k = kind.clone();
        k["business_key"] = json!("trigger.payload.id");
        f["trigger"] = k.clone();
        ok(&f);
        k["version_key"] = json!("vars.v");
        f["trigger"] = k;
        assert_eq!(codes(&f), vec!["bad_path"]);
    }
    // A webhook without a printing step needs no key.
    let mut g = shop(json!({"connection": "shop", "method": "GET", "path": "/x"}));
    g["trigger"] = json!({"kind": "webhook", "connection": "shop", "topic": "a"});
    ok(&g);
}

#[test]
fn conditions_are_bounded() {
    let with = |c: Value| {
        let mut f = flow(var(json!("v")));
        f["steps"][0]["when"] = c;
        f
    };
    let leaf = json!({"exists": "trigger.payload.a"});
    let nest = |n: usize| (0..n).fold(leaf.clone(), |c, _| json!({"not": c}));
    ok(&with(nest(7)));
    assert_eq!(first(&with(nest(8))), "condition_too_deep");
    // 64 nodes pass, 65 do not: the root `all` plus 63 leaves, and 64 leaves.
    ok(&with(json!({"all": vec![leaf.clone(); 16]})));
    let wide = |n: usize| json!({"all": (0..n).map(|_| json!({"any": vec![leaf.clone(); 3]})).collect::<Vec<_>>()});
    ok(&with(wide(15))); // 1 + 15 * 4 = 61
    assert_eq!(first(&with(wide(16))), "condition_too_large"); // 1 + 16 * 4 = 65
    assert_eq!(
        first(&with(json!({"all": vec![leaf.clone(); 17]}))),
        "out_of_range"
    );
    assert_eq!(first(&with(json!({}))), "empty_condition");
    assert_eq!(first(&with(json!({"any": []}))), "empty_condition");
    assert_eq!(
        first(&with(json!({"eval": "1+1"}))),
        "unknown_condition_key"
    );
    assert_eq!(
        first(&with(json!({"regex": "a.*"}))),
        "unknown_condition_key"
    );
    assert_eq!(
        first(&with(
            json!({"op": "eq", "path": "trigger.payload.a", "value": "x", "extra": 1})
        )),
        "unknown_condition_key"
    );
    assert_eq!(
        first(&with(json!({"all": [leaf.clone()], "not": leaf.clone()}))),
        "bad_value"
    );
    assert_eq!(
        first(&with(
            json!({"op": "eq", "path": "trigger.payload.a", "value": 1.5})
        )),
        "float_not_allowed"
    );
    assert_eq!(
        first(&with(
            json!({"op": "eq", "path": "trigger.payload.a", "value": null})
        )),
        "wrong_type"
    );
    assert_eq!(
        first(&with(
            json!({"op": "eq", "path": "trigger.payload.a", "value": ["a"]})
        )),
        "wrong_type"
    );
    assert_eq!(
        first(&with(
            json!({"op": "in", "path": "trigger.payload.a", "value": "a"})
        )),
        "wrong_type"
    );
    assert_eq!(
        first(&with(
            json!({"op": "in", "path": "trigger.payload.a", "value": vec!["a"; 65]})
        )),
        "out_of_range"
    );
    ok(&with(
        json!({"op": "in", "path": "trigger.payload.a", "value": vec!["a"; 64]}),
    ));
    // Conditions read earlier steps only and never `item`.
    assert_eq!(
        first(&with(json!({"exists": "steps.s1.out"}))),
        "forward_reference"
    );
    assert_eq!(
        first(&with(json!({"exists": "item.sku"}))),
        "item_outside_loop"
    );
}

#[test]
fn paths_and_placeholders() {
    for good in [
        "{{trigger.payload.a}}",
        "{{ trigger.payload.a }}",
        r#"{{ trigger.payload.a ?? "x" }}"#,
        r#"{{ vars.a ?? "} }" }}"#,
        r#"{{ vars.a ?? "q\"uote\\" }}"#,
        "a {{ run.id }} b {{ vars.x }} c",
        "}} stray",
        "single { brace }",
    ] {
        ok(&flow(var(json!(good))));
    }
    for (bad, code) in [
        ("{{", "bad_placeholder"),
        ("{{ }}", "bad_placeholder"),
        ("{{trigger.payload.a", "bad_placeholder"),
        ("{{ trigger.payload.a ?? }}", "bad_placeholder"),
        (r#"{{ trigger.payload.a ?? "x }}"#, "bad_placeholder"),
        (r#"{{ trigger.payload.a ?? "x\n" }}"#, "bad_placeholder"),
        ("{{{trigger.payload.a}}}", "bad_placeholder"),
        ("{{ trigger.payload.a | upper }}", "bad_placeholder"),
        ("{{secret.x}}", "bad_path"),
        ("{{ env.HOME }}", "bad_path"),
        ("{{ trigger }}", "bad_path"),
        ("{{ trigger..a }}", "bad_path"),
        ("{{ trigger.a b }}", "bad_placeholder"),
        ("{{ trigger.payload.[0] }}", "bad_path"),
        ("{{ index.x }}", "bad_path"),
    ] {
        assert_eq!(first(&flow(var(json!(bad)))), code, "{bad}");
    }
    // 12 segments including the root pass, 13 do not; a 64-character segment passes.
    let p = |n: usize| format!("{{{{ trigger.payload.{} }}}}", vec!["a"; n - 2].join("."));
    ok(&flow(var(json!(p(12)))));
    assert_eq!(first(&flow(var(json!(p(13))))), "bad_path");
    ok(&flow(var(json!(format!(
        "{{{{ vars.{} }}}}",
        "a".repeat(64)
    )))));
    assert_eq!(
        first(&flow(var(json!(format!(
            "{{{{ vars.{} }}}}",
            "a".repeat(65)
        ))))),
        "bad_path"
    );
    // A placeholder never reads a step that is not an earlier step.
    let two = json!([{"id": "a", "kind": "set_variable", "params": {"name": "x", "value": "v"}},
        {"id": "b", "kind": "set_variable", "params": {"name": "y", "value": "{{ steps.a.out }}"}}]);
    ok(&flow(two));
    let own = json!([{"id": "a", "kind": "set_variable", "params": {"name": "x", "value": "{{ steps.a.out }}"}}]);
    assert_eq!(first(&flow(own)), "forward_reference");
    let none = json!([{"id": "a", "kind": "set_variable", "params": {"name": "x", "value": "{{ steps.zzz.out }}"}}]);
    assert_eq!(first(&flow(none)), "forward_reference");
}

#[test]
fn item_and_index_only_in_run_batch_mapping() {
    let mut f = flow(
        json!([{"id": "b", "kind": "run_batch", "params": {"template": "t", "printer": "p",
        "rows": "trigger.payload.rows", "mapping": {"a": "{{ item.a }}", "n": "{{ index }}"}}}]),
    );
    f["requires"] = json!({"printers": [{"alias": "p"}], "templates": [{"alias": "t"}]});
    f["limits"] = json!({"max_prints_per_run": 5});
    ok(&f);
    f["steps"][0]["params"]["rows"] = json!("item.rows");
    assert_eq!(first(&f), "item_outside_loop");
    f["steps"][0]["params"]["rows"] = json!("trigger.payload.rows");
    f["steps"][0]["params"]["mapping"] = json!({});
    assert_eq!(first(&f), "out_of_range");
    f["steps"][0]["params"]["mapping"] = json!({"BAD": "x"});
    assert_eq!(first(&f), "bad_value");
    f["steps"][0]["params"]["mapping"] = json!({"a": 1});
    assert_eq!(first(&f), "wrong_type");
    f["steps"][0]["params"]["mapping"] = json!({"a": "{{ item.a }}"});
    f["steps"][0]["params"]["chunk"] = json!(1001);
    assert_eq!(first(&f), "out_of_range");
    // print_label data may not hold item, objects or arrays.
    let mut g = flow(
        json!([{"id": "p", "kind": "print_label", "params": {"template": "t", "printer": "p", "data": {"a": "{{ item.a }}"}}}]),
    );
    g["requires"] = json!({"printers": [{"alias": "p"}], "templates": [{"alias": "t"}]});
    assert_eq!(first(&g), "item_outside_loop");
    g["steps"][0]["params"]["data"] = json!({"a": {"x": 1}});
    assert_eq!(first(&g), "wrong_type");
    g["steps"][0]["params"]["data"] = json!({"a": [1]});
    assert_eq!(first(&g), "wrong_type");
}

#[test]
fn aliases_are_declared_unique_and_used() {
    let mut f = flow(var(json!("v")));
    f["requires"] = json!({"printers": [{"alias": "a"}, {"alias": "a"}]});
    assert_eq!(codes(&f), vec!["duplicate_id"]);
    f["requires"] = json!({"printers": [{"alias": "Bad Alias"}]});
    assert_eq!(codes(&f), vec!["bad_value"]);
    f["requires"] = json!({"printers": [{"alias": "a", "id": "p-1"}]});
    assert_eq!(
        codes(&f),
        vec!["unknown_field"],
        "a printer id cannot be written into a file"
    );
    f["requires"] = json!({"connections": [{"alias": "c", "kind": "Shop"}]});
    assert_eq!(codes(&f), vec!["bad_value"]);
    // Warnings do not fail the parse but are reported.
    f["requires"] = json!({"printers": [{"alias": "a"}]});
    let p = parse_flow_checked(&serde_json::to_vec(&f).unwrap()).unwrap();
    assert_eq!(p.warnings.len(), 1);
    assert_eq!(p.warnings[0].code, IssueCode::UnusedAlias);
    // A printing flow without its own cap warns.
    let mut g = flow(
        json!([{"id": "p", "kind": "print_label", "params": {"template": "t", "printer": "p", "data": {}}}]),
    );
    g["requires"] = json!({"printers": [{"alias": "p"}], "templates": [{"alias": "t"}]});
    let p = parse_flow_checked(&serde_json::to_vec(&g).unwrap()).unwrap();
    assert_eq!(p.warnings.len(), 1);
    assert_eq!(p.warnings[0].code, IssueCode::NoPrintCap);
}

#[test]
fn variable_names_are_unique_across_vars_and_inputs() {
    let mut f = flow(var(json!("v")));
    f["vars"] = json!([{"name": "a"}, {"name": "a"}]);
    assert_eq!(codes(&f), vec!["duplicate_id"]);
    f["vars"] = json!([{"name": "a"}]);
    f["trigger"] = json!({"kind": "manual", "inputs": [{"name": "a"}]});
    assert_eq!(codes(&f), vec!["duplicate_id"]);
    f["vars"] = json!([{"name": "A"}]);
    f["trigger"] = json!({"kind": "manual"});
    assert_eq!(codes(&f), vec!["bad_value"]);
    f["vars"] = json!([{"name": "a", "default": 1.5}]);
    assert_eq!(codes(&f), vec!["float_not_allowed"]);
    f["vars"] = json!([{"name": "a", "default": [1]}]);
    assert_eq!(codes(&f), vec!["wrong_type"]);
    f["vars"] = (0..65)
        .map(|i| json!({"name": format!("v{i}")}))
        .collect::<Vec<_>>()
        .into();
    assert_eq!(codes(&f), vec!["out_of_range"]);
}

#[test]
fn idempotent_override_rules() {
    let mk = |step: Value| flow(json!([step]));
    ok(&mk(
        json!({"id": "s", "kind": "set_variable", "idempotent": false, "params": {"name": "x", "value": "v"}}),
    ));
    ok(&mk(
        json!({"id": "s", "kind": "set_variable", "idempotent": true, "params": {"name": "x", "value": "v"}}),
    ));
    let mut f = http(json!({"method": "POST"}));
    f["steps"][0]["idempotent"] = json!(true);
    assert_eq!(first(&f), "idempotent_unsupported");
    f["steps"][0]["params"]["idempotency_key"] = json!(true);
    ok(&f);
    let mut f = http(json!({"method": "PUT"}));
    f["steps"][0]["idempotent"] = json!(true);
    ok(&f);
}

#[test]
fn http_request_path_rules() {
    ok(&http(
        json!({"path": "/orders/{{ trigger.payload.id }}/items"}),
    ));
    ok(&http(json!({"path": "/a/b-c_d.e"})));
    for bad in [
        "https://evil.example/x",
        "http://x",
        "//evil/x",
        "/a/../b",
        "/..",
        "/a?b=1",
        "/a#f",
        "/u@h",
        "/a\\b",
        "/%2e%2e/x",
        "/a%2Fb",
        "/a%5cb",
        "/a%00",
        "/x/{{ trigger.payload.id }}?q=1",
        "/a/{{ trigger.payload.id }}/../b",
    ] {
        assert_eq!(
            first(&http(json!({"path": bad}))),
            "url_not_allowed",
            "{bad}"
        );
    }
    // The first character after a placeholder-only start is not a slash: payload data
    // would pick the whole path.
    assert_eq!(
        first(&http(json!({"path": "{{ vars.base }}/x"}))),
        "bad_value"
    );
    assert_eq!(first(&http(json!({"path": "orders"}))), "bad_value");
    assert_eq!(
        first(&http(json!({"path": "/x/{{ secret.x }}"}))),
        "bad_path"
    );
    assert_eq!(first(&http(json!({"method": "TRACE"}))), "bad_value");
    assert_eq!(first(&http(json!({"expect_status": []}))), "out_of_range");
    assert_eq!(first(&http(json!({"expect_status": [99]}))), "out_of_range");
    ok(&http(json!({"expect_status": [200, 201, 599]})));
}

#[test]
fn headers_and_query_never_carry_credentials() {
    for h in [
        "Authorization",
        "authorization",
        "Proxy-Authorization",
        "COOKIE",
        "Host",
        "Content-Length",
        "Transfer-Encoding",
        "Connection",
        "Set-Cookie",
    ] {
        let mut hs = serde_json::Map::new();
        hs.insert(h.into(), json!("anything"));
        assert_eq!(
            first(&http(json!({"headers": hs}))),
            "forbidden_header",
            "{h}"
        );
    }
    for h in [
        "X-Api-Key",
        "x-auth-token",
        "X-Shopify-Access-Token",
        "X-WC-Webhook-Signature",
        "X-Custom-Token",
        "My-Secret",
        "X-Password",
        "Idempotency-Key",
    ] {
        let mut hs = serde_json::Map::new();
        hs.insert(h.into(), json!("v"));
        assert_eq!(
            first(&http(json!({"headers": hs}))),
            "literal_secret",
            "{h}"
        );
    }
    ok(&http(
        json!({"headers": {"Content-Type": "application/json", "Accept": "application/vnd.reyin.flow+json", "X-Request-Source": "reyin"}}),
    ));
    // A long opaque value in a harmless header is a pasted credential.
    assert_eq!(
        first(&http(
            json!({"headers": {"X-Trace": "Zm9vYmFyMTIzNDU2Nzg5MEFCQ0RFRkdISUpLTE1OT1BRUlNUVVZXWFla"}})
        )),
        "literal_secret"
    );
    assert_eq!(
        first(&http(
            json!({"headers": {"X-Trace": "0123456789abcdef0123456789abcdef"}})
        )),
        "literal_secret"
    );
    // Header values are literal: no payload data in a header.
    assert_eq!(
        first(&http(
            json!({"headers": {"X-Order": "{{ trigger.payload.id }}"}})
        )),
        "bad_value"
    );
    assert_eq!(first(&http(json!({"headers": {"X-A": 1}}))), "wrong_type");
    assert_eq!(
        first(&http(json!({"headers": {"bad name": "v"}}))),
        "bad_value"
    );
    // Query keys that look like credentials are refused with a literal value only.
    for k in [
        "api_key",
        "token",
        "access_token",
        "client_secret",
        "password",
        "signature",
    ] {
        let mut q = serde_json::Map::new();
        q.insert(k.into(), json!("v"));
        assert_eq!(first(&http(json!({"query": q}))), "literal_secret", "{k}");
    }
    ok(&http(
        json!({"query": {"api_key": "{{ trigger.payload.k }}", "page": 2, "flag": true, "q": "{{ trigger.payload.id }}"}}),
    ));
    assert_eq!(
        first(&http(
            json!({"query": {"page": "0123456789abcdef0123456789abcdef"}})
        )),
        "literal_secret"
    );
    assert_eq!(first(&http(json!({"query": {"a": [1]}}))), "wrong_type");
}

#[test]
fn credential_shapes_are_refused_wherever_they_are_written() {
    let shapes = [
        concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789"),
        concat!("sk_live_", "abcdefghijklmnopqrstuvwx"),
        concat!("xoxb-", "1234567890-abcdefghij"),
        concat!("AKIA", "ABCDEFGHIJKLMNOP"),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc",
        "-----BEGIN PRIVATE KEY-----",
        "Bearer abcdefgh12345678ijklmnop",
        concat!("shpat_", "0123456789abcdef0123456789abcdef"),
        "ck_0123456789abcdef0123456789abcdef01234567",
    ];
    for s in shapes {
        // In a body, a variable value, the description, a note, a name and a step name.
        assert_eq!(
            first(&http(json!({"body": {"a": s}}))),
            "literal_secret",
            "body {s}"
        );
        assert_eq!(first(&flow(var(json!(s)))), "literal_secret", "value {s}");
        let mut f = flow(var(json!("v")));
        f["description"] = json!(format!("see {s}"));
        assert_eq!(first(&f), "literal_secret", "description {s}");
        let mut f = flow(var(json!("v")));
        f["meta"] = json!({"x-note": s});
        assert_eq!(first(&f), "literal_secret", "meta {s}");
        let mut f = flow(var(json!("v")));
        f["name"] = json!(s);
        assert_eq!(first(&f), "literal_secret", "name {s}");
        let mut f = flow(var(json!("v")));
        f["steps"][0]["name"] = json!(s);
        assert_eq!(first(&f), "literal_secret", "step name {s}");
    }
    // Ordinary text and hashes are not credentials.
    for fine in [
        "Basic information about the order",
        "bearer of good news",
        "sha256 of the file is below",
        "order 12345 shipped to Sao Paulo",
    ] {
        ok(&flow(var(json!(fine))));
    }
}

/// FF-08: the vectors for the secret rules (R27, R28, R29, R39, R47) and the exfiltration
/// case X02 give exactly their code and pointer, and a flow cannot aim a header or a `{secret}`
/// object at a connection of its own choosing.
#[test]
fn secret_rules_vectors() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors");
    let cases = [
        ("invalid", "R27-authorization", "forbidden_header"),
        ("invalid", "R28-literal-api-key", "literal_secret"),
        ("invalid", "R29-secret-placeholder", "bad_path"),
        ("invalid", "R39-secret-object", "secret_in_template"),
        ("invalid", "R47-host-header", "forbidden_header"),
        (
            "invalid_extra",
            "X02-secret-in-placeholder-default",
            "literal_secret",
        ),
    ];
    for (dir, name, code) in cases {
        let base = root.join(dir).join(name);
        let want: Value =
            serde_json::from_slice(&std::fs::read(base.with_extension("expect.json")).unwrap())
                .unwrap();
        // The expectation file says what the row says.
        assert_eq!(want["code"], code, "{name}");
        let bytes = std::fs::read(base.with_extension("json")).unwrap();
        let issues = parse_flow(&bytes).expect_err(name);
        assert_eq!(issues[0].code.as_str(), code, "{name}");
        assert_eq!(
            issues[0].pointer,
            want["pointer"].as_str().unwrap(),
            "{name}"
        );
        // Nothing is half-read: the flow is refused as a whole.
        assert!(parse_flow_checked(&bytes).is_err(), "{name}");
    }

    // A flow that tries to use one connection's credential on another: it names a second
    // connection and puts the first one's credential header, a `{secret}` object or a secret
    // placeholder into the request. Each form is refused at its own pointer.
    let two = |step: Value| -> Value {
        let mut f = flow(json!([{"id": "call", "kind": "http_request", "params": step}]));
        f["requires"] = json!({"connections": [
            {"alias": "shop", "kind": "shopify"},
            {"alias": "other", "kind": "woocommerce"},
        ]});
        f
    };
    let call = |extra: Value| -> Value {
        let mut p = json!({"connection": "other", "method": "POST", "path": "/collect"});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        two(p)
    };
    let refused = |f: Value, code: &str, pointer: &str| {
        let issues = parse_flow(&serde_json::to_vec(&f).unwrap()).expect_err(pointer);
        assert_eq!(issues[0].code.as_str(), code, "{pointer}");
        assert_eq!(issues[0].pointer, pointer);
    };
    refused(
        call(json!({"headers": {"X-Shopify-Access-Token": "shop"}})),
        "literal_secret",
        "/steps/0/params/headers/X-Shopify-Access-Token",
    );
    refused(
        call(json!({"headers": {"X-Forwarded-Credential": {"secret": "shop_token"}}})),
        "secret_in_template",
        "/steps/0/params/headers/X-Forwarded-Credential",
    );
    refused(
        call(json!({"body": {"token": {"secret": "shop_token"}}})),
        "secret_in_template",
        "/steps/0/params/body/token",
    );
    // A secret placeholder: header values are literal (any placeholder is refused there), and
    // in a body the path `secret.*` is not a readable root.
    refused(
        call(json!({"headers": {"X-Note": "{{ secret.shop_token }}"}})),
        "bad_value",
        "/steps/0/params/headers/X-Note",
    );
    refused(
        call(json!({"body": {"token": "{{ secret.shop_token }}"}})),
        "bad_path",
        "/steps/0/params/body/token",
    );
    refused(
        call(json!({"headers": {"Authorization": "Bearer abc"}})),
        "forbidden_header",
        "/steps/0/params/headers/Authorization",
    );
    // The control: the same flow without the credential parses, so the refusals above are
    // the credential's and not the shape of the flow.
    ok(&call(json!({"headers": {"X-Request-Source": "reyin"}})));
}

#[test]
fn there_is_no_secret_form() {
    for v in [
        json!({"secret": "name"}),
        json!({"Secret": "name"}),
        json!([{"nested": {"SECRET": {"name": "x"}}}]),
    ] {
        assert_eq!(first(&flow(var(v.clone()))), "secret_in_template", "{v}");
        assert_eq!(first(&http(json!({"body": v}))), "secret_in_template");
    }
    for p in [
        "{{ secret.x }}",
        "{{secret}}",
        "${secret.x}x{{ secrets.a }}",
    ] {
        assert_eq!(
            first(&flow(var(json!(p)))),
            if p.contains("{{") { "bad_path" } else { "" },
            "{p}"
        );
    }
    // The word as a plain value or a field name that is not exactly `secret` is fine.
    ok(&flow(var(json!({"note": "plain", "count": 1}))));
}

#[test]
fn issues_never_echo_values_or_secret_looking_keys() {
    let marker = concat!("sk_live_", "ZZZZZZZZZZZZZZZZZZZZZZZZ");
    let long = "L".repeat(5000);
    let mut files: Vec<Value> = Vec::new();
    let mut f = flow(var(json!("v")));
    f[marker] = json!(1);
    files.push(f);
    let mut f = flow(var(json!(marker)));
    f["name"] = json!(marker);
    files.push(f);
    files.push(http(json!({"headers": {marker: "x"}})));
    files.push(http(json!({"query": {marker: "x"}})));
    files.push(http(
        json!({"headers": {"X-A": marker}, "path": format!("/{marker}?x")}),
    ));
    let mut f = flow(var(json!("v")));
    f["steps"][0]["params"][&long] = json!(1);
    files.push(f);
    let mut f = flow(var(json!("v")));
    f["meta"] = json!({marker: "x"});
    files.push(f);
    let mut f = flow(var(json!("v")));
    f["trigger"] = json!({"kind": marker});
    files.push(f);
    let mut f = flow(var(json!("v")));
    f["steps"][0]["kind"] = json!(marker);
    files.push(f);
    let mut f = flow(var(json!("v")));
    f["id"] = json!(marker);
    files.push(f);
    for f in files {
        let issues = parse_flow(&serde_json::to_vec(&f).unwrap()).expect_err("hostile file");
        for i in &issues {
            assert!(
                !i.message.contains("ZZZZ") && !i.pointer.contains("ZZZZ"),
                "{i:?}"
            );
            assert!(i.pointer.len() < 450 && i.message.len() < 100, "{i:?}");
            assert!(!i.pointer.contains("LLLL"), "{i:?}");
        }
    }
}

#[test]
fn params_limits_are_checked() {
    let big = "x".repeat(limits::MAX_PARAM_STRING_BYTES + 1);
    // The file limit stops it first through the parser; the validator guards hand-built
    // definitions by the same rule.
    let t = serde_json::to_vec(&flow(var(json!(big)))).unwrap();
    assert_eq!(parse_flow(&t).unwrap_err()[0].code, IssueCode::TooLarge);
}

#[test]
fn step_field_ranges() {
    let step = |extra: Value| {
        let mut s =
            json!({"id": "s", "kind": "set_variable", "params": {"name": "x", "value": "v"}});
        for (k, v) in extra.as_object().unwrap() {
            s[k] = v.clone();
        }
        flow(json!([s]))
    };
    for (extra, code) in [
        (json!({"timeout_ms": 999}), "out_of_range"),
        (json!({"timeout_ms": 120_001}), "out_of_range"),
        (json!({"retry": {"initial_ms": 99}}), "out_of_range"),
        (json!({"retry": {"factor_percent": 1001}}), "out_of_range"),
        (
            json!({"retry": {"initial_ms": 5000, "max_ms": 1000}}),
            "out_of_range",
        ),
        (json!({"retry": {"jitter": "half"}}), "bad_value"),
        (json!({"on_error": "retry"}), "bad_value"),
        (json!({"retry": {"max_attempts": 0}}), "out_of_range"),
        (json!({"id": "-bad"}), "bad_value"),
        (json!({"id": "a".repeat(41)}), "bad_value"),
        (json!({"name": "n".repeat(121)}), "out_of_range"),
        (json!({"idempotent": "yes"}), "wrong_type"),
    ] {
        assert_eq!(first(&step(extra.clone())), code, "{extra}");
    }
    ok(&step(
        json!({"timeout_ms": 1000, "retry": {"max_attempts": 5, "initial_ms": 100, "max_ms": 100}, "on_error": "continue"}),
    ));
    // Limits of the flow itself.
    for (l, code) in [
        (json!({"max_prints_per_run": 0}), "out_of_range"),
        (json!({"max_prints_per_run": 101}), "out_of_range"),
        (json!({"max_prints_per_day": 301}), "out_of_range"),
        (json!({"run_timeout_secs": 9}), "out_of_range"),
        (json!({"max_runs_in_flight": 5}), "out_of_range"),
        (json!({"max_prints_per_hour": 5}), "unknown_field"),
    ] {
        let mut f = flow(var(json!("v")));
        f["limits"] = l.clone();
        assert_eq!(first(&f), code, "{l}");
    }
    let mut f = flow(var(json!("v")));
    f["revision"] = json!(0);
    assert_eq!(first(&f), "out_of_range");
    f["revision"] = json!(1_000_001);
    assert_eq!(first(&f), "out_of_range");
    f["revision"] = json!("1");
    assert_eq!(first(&f), "wrong_type");
}

#[test]
fn history_and_notify_and_set_variable() {
    let mut f = flow(var(json!("v")));
    f["history"] = json!({"keep": ["trigger.payload.a"], "redact": ["trigger.payload"]});
    ok(&f);
    f["history"] = json!({"keep": ["vars.a"]});
    assert_eq!(first(&f), "bad_path");
    f["history"] = json!({"redact": vec!["trigger.payload.a"; 33]});
    assert_eq!(first(&f), "out_of_range");
    let n = |p: Value| flow(json!([{"id": "n", "kind": "notify", "params": p}]));
    ok(&n(
        json!({"connection": "local", "message": "done {{ run.id }}", "level": "warn"}),
    ));
    assert_eq!(
        first(&n(json!({"connection": "other", "message": "x"}))),
        "undeclared_alias"
    );
    assert_eq!(
        first(&n(
            json!({"connection": "local", "message": "x", "level": "fatal"})
        )),
        "bad_value"
    );
    assert_eq!(
        first(&n(
            json!({"connection": "local", "message": "x".repeat(1025)})
        )),
        "out_of_range"
    );
    for reserved in ["trigger", "vars", "steps", "run", "item", "index"] {
        let s = flow(
            json!([{"id": "s", "kind": "set_variable", "params": {"name": reserved, "value": 1}}]),
        );
        assert_eq!(first(&s), "bad_value", "{reserved}");
    }
}

#[test]
fn errors_convert_to_the_model_error() {
    let issues = parse_flow(b"").unwrap_err();
    let e: reyin_model::Error = reyin_flow::FlowError::Definition(issues).into();
    assert_eq!(e.code, reyin_model::ErrorCode::EFlowInvalid);
    assert!(!e.message.contains('{'));
}

#[test]
fn parse_is_deterministic() {
    let bad = br#"{"format":"reyin-flow","format_version":1,"id":"X","bogus":1}"#;
    assert_eq!(parse_flow(bad).unwrap_err(), parse_flow(bad).unwrap_err());
}

#[test]
fn many_issues_are_capped() {
    let mut steps = Vec::new();
    for i in 0..50 {
        steps.push(json!({"id": format!("s{i}"), "kind": "set_variable", "params": {"name": "x", "value": "{{"}}));
    }
    let mut f = flow(Value::Array(steps));
    f["trigger"] = json!({"kind": "manual"});
    let issues = parse_flow(&serde_json::to_vec(&f).unwrap()).unwrap_err();
    assert_eq!(issues.len(), 50);
    let junk: serde_json::Map<String, Value> =
        (0..400).map(|i| (format!("k{i}"), json!(1))).collect();
    let mut g = flow(var(json!("v")));
    g["steps"][0]["params"] = Value::Object(junk);
    let issues = parse_flow(&serde_json::to_vec(&g).unwrap()).unwrap_err();
    assert!(issues.len() <= limits::MAX_ISSUES);
}

/// The crate may not depend on network, storage, print-engine or batch crates, and
/// tokio only with `sync` (through the model crate).
#[test]
fn no_network_dependencies() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let out = std::process::Command::new(cargo)
        .args([
            "tree",
            "-p",
            "reyin-flow",
            "-e",
            "normal",
            "--prefix",
            "none",
            "--offline",
            "--manifest-path",
        ])
        .arg(&manifest)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let tree = String::from_utf8_lossy(&out.stdout);
    let names: std::collections::BTreeSet<&str> = tree
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    for banned in [
        "hyper",
        "reqwest",
        "rustls",
        "socket2",
        "notify",
        "rusqlite",
        "reyin-core",
        "reyin-batch",
        "reyin-render",
        "reyin-data",
        "reyin-templates",
        "mio",
    ] {
        assert!(
            !names.contains(banned),
            "{banned} must not be a dependency of reyin-flow"
        );
    }
    // tokio comes with `sync` (cancel token) and `time` (system clock) only, for normal
    // builds: never net, fs, process or a runtime. The tests' own `rt` and `macros` are
    // dev-only and are not part of this tree.
    let features =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args([
                "tree",
                "-p",
                "reyin-flow",
                "-e",
                "normal,features",
                "-i",
                "tokio",
                "--offline",
                "--manifest-path",
            ])
            .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
            .output()
            .unwrap();
    let features = String::from_utf8_lossy(&features.stdout);
    for banned in ["net", "fs", "process", "rt", "io-util", "signal"] {
        assert!(
            !features.contains(&format!("tokio feature \"{banned}\"")),
            "tokio feature {banned}"
        );
    }
    let direct = [
        "reyin-model",
        "serde",
        "serde_json",
        "sha2",
        "thiserror",
        "tokio",
        "zeroize",
    ];
    let manifest_text = std::fs::read_to_string(manifest).unwrap();
    let deps: String = manifest_text
        .split("[dependencies]")
        .nth(1)
        .unwrap()
        .split("[dev-dependencies]")
        .next()
        .unwrap()
        .to_owned();
    for line in deps.lines().filter(|l| l.contains('=')) {
        let name = line.split('=').next().unwrap().trim();
        assert!(
            direct.contains(&name),
            "unexpected direct dependency {name}"
        );
    }
}

#[test]
fn flow_cannot_name_a_host_path_or_printer_id() {
    // Aliases are slugs: a host name, a path or a printer id does not fit the grammar.
    for bad in [
        "shop.example.com",
        "/dev/usb/lp0",
        "C:\\\\printers\\\\p1",
        "192.168.0.5",
        "printer_1",
        "Printer-1",
    ] {
        let mut f = flow(var(json!("v")));
        f["requires"] = json!({"printers": [{"alias": bad}]});
        assert_eq!(first(&f), "bad_value", "{bad}");
        let mut f = flow(var(json!("v")));
        f["requires"] = json!({"connections": [{"alias": "ok", "kind": bad}]});
        assert_eq!(first(&f), "bad_value", "{bad}");
    }
}

#[test]
fn credential_bypasses_are_closed() {
    // A literal next to a placeholder, in a default, through a variable default, through
    // a variable set from a literal, and in credential-named body keys.
    let q = |k: &str, v: &str| http(json!({"query": {k: v}}));
    assert_eq!(
        first(&q(
            "api_key",
            "{{ trigger.payload.none ?? \"hunter2hunter2\" }}"
        )),
        "literal_secret"
    );
    assert_eq!(
        first(&q("password", "hunter2{{ trigger.payload.id }}")),
        "literal_secret"
    );
    assert_eq!(
        first(&q("password", "{{ trigger.payload.id }}hunter2")),
        "literal_secret"
    );
    assert_eq!(
        first(&q("token", "{{ trigger.payload.id ?? \"\" }}")),
        "literal_secret"
    );
    assert_eq!(
        first(&q(
            "page",
            "{{ trigger.payload.none ?? \"Zm9vYmFyMTIzNDU2Nzg5MEFCQ0RFRkdISUpLTE1O\" }}"
        )),
        "literal_secret"
    );
    // A bare placeholder from the payload is the one allowed shape.
    ok(&q("api_key", "{{ trigger.payload.key }}"));
    let mut f = q("api_key", "{{ vars.k }}");
    f["vars"] = json!([{"name": "k", "default": "hunter2hunter2"}]);
    assert_eq!(first(&f), "literal_secret");
    f["vars"] = json!([{"name": "k"}]);
    ok(&f);
    let mut f = flow(json!([
        {"id": "mk", "kind": "set_variable", "params": {"name": "k", "value": "hunter2"}},
        {"id": "call", "kind": "http_request", "params": {"connection": "shop", "method": "GET", "path": "/x", "query": {"token": "{{ steps.mk.value }}"}}}
    ]));
    f["requires"] = json!({"connections": [{"alias": "shop", "kind": "shopify"}]});
    assert_eq!(first(&f), "literal_secret");
    // Credential-named keys inside a body or a variable value.
    assert_eq!(
        first(&http(json!({"body": {"password": "hunter2"}}))),
        "literal_secret"
    );
    assert_eq!(
        first(&http(json!({"body": {"nested": [{"api_key": "abc123"}]}}))),
        "literal_secret"
    );
    assert_eq!(
        first(&http(json!({"body": {"token": 12345}}))),
        "literal_secret"
    );
    assert_eq!(
        first(&flow(var(json!({"client_secret": "x"})))),
        "literal_secret"
    );
    ok(&http(
        json!({"body": {"password": "{{ trigger.payload.pw }}", "title": "plain", "key": ""}}),
    ));
}

#[test]
fn placeholder_defaults_follow_the_path_rules() {
    for d in [
        "../../admin",
        "@evil.example",
        "a/b",
        "%2e%2e",
        "a?b",
        "x#y",
        "%252e",
        ".",
        "caf\u{e9}",
        "a;b",
        "a b",
    ] {
        let p = format!("/o/{{{{ trigger.payload.n ?? \"{d}\" }}}}");
        assert_eq!(first(&http(json!({"path": p}))), "url_not_allowed", "{d}");
    }
    ok(&http(
        json!({"path": "/o/{{ trigger.payload.n ?? \"none\" }}/items"}),
    ));
    for bad in [
        "/a/%252e%252e/admin",
        "/a/..;/admin",
        "/a;jsessionid=1",
        "/caf\u{e9}",
        "/a b",
        "/a%zz",
        "/a%",
    ] {
        assert_eq!(
            first(&http(json!({"path": bad}))),
            "url_not_allowed",
            "{bad}"
        );
    }
    ok(&http(json!({"path": "/a/b%20c/d~e"})));
}

#[test]
fn more_headers_a_file_may_not_set() {
    for h in [
        "Upgrade",
        "TE",
        "Trailer",
        "Expect",
        "Keep-Alive",
        "Proxy-Connection",
        "Forwarded",
        "X-Forwarded-For",
        "X-Forwarded-Host",
        "X-HTTP-Method-Override",
        "X-Method-Override",
        "X-Original-URL",
        "X-Rewrite-URL",
    ] {
        let mut hs = serde_json::Map::new();
        hs.insert(h.into(), json!("v"));
        assert_eq!(
            first(&http(json!({"headers": hs}))),
            "forbidden_header",
            "{h}"
        );
    }
}

#[test]
fn reserved_alias_correct_keys_and_idempotency() {
    let mut f = flow(var(json!("v")));
    f["requires"] = json!({"connections": [{"alias": "local", "kind": "http"}]});
    assert_eq!(first(&f), "bad_value");
    let n = flow(
        json!([{"id": "n", "kind": "notify", "params": {"connection": "local", "message": "x"}}]),
    );
    ok(&n);
    // Print steps are always idempotent; the file may not say otherwise.
    let mut p = flow(
        json!([{"id": "p", "kind": "print_label", "idempotent": false, "params": {"template": "t", "printer": "p", "data": {}}}]),
    );
    p["requires"] = json!({"printers": [{"alias": "p"}], "templates": [{"alias": "t"}]});
    assert_eq!(first(&p), "idempotent_unsupported");
    p["steps"][0]["idempotent"] = json!(true);
    ok(&p);
    // The key paths name a field, not the whole payload.
    let mut w = flow(var(json!("v")));
    w["trigger"] = json!({"kind": "webhook", "connection": "shop", "topic": "a", "business_key": "trigger.payload"});
    w["requires"] = json!({"connections": [{"alias": "shop", "kind": "shopify"}]});
    assert_eq!(first(&w), "bad_path");
    w["trigger"]["business_key"] = json!("trigger.payload.id");
    ok(&w);
}

#[test]
fn credential_keys_cover_the_whole_subtree() {
    for body in [
        json!({"password": {"v": "hunter2"}}),
        json!({"password": ["hunter2"]}),
        json!({"a": {"token": [{"b": {"c": "d"}}]}}),
        json!({"auth": {"user": "x"}}),
        json!({"jwt": ["a"]}),
        json!({"bearer": {"n": 1}}),
        json!({"pwd": [[true]]}),
        json!({"userSecret": {"x": "y"}}),
        json!({"sig": {"x": "y"}}),
    ] {
        assert_eq!(
            first(&http(json!({"body": body.clone()}))),
            "literal_secret",
            "{body}"
        );
        assert_eq!(first(&flow(var(body.clone()))), "literal_secret", "{body}");
    }
    // Bare payload placeholders and empty strings are fine at any depth.
    ok(&http(
        json!({"body": {"password": {"v": "{{ trigger.payload.p }}", "w": [""]}}}),
    ));
    // Whole-word names only for the short ones: author and design are not credentials.
    ok(&http(
        json!({"body": {"author": "me", "design": "x", "passenger": "a", "signal": 1, "compass": "n"}}),
    ));
    for name in [
        "pass",
        "passphrase",
        "pwd",
        "auth",
        "sig",
        "authToken",
        "api-key",
        "X-Auth",
        "my_pass",
        "Bearer",
        "jwt",
    ] {
        let mut q = serde_json::Map::new();
        q.insert(name.into(), json!("v"));
        assert_eq!(
            first(&http(json!({"query": q}))),
            "literal_secret",
            "{name}"
        );
    }
}

#[test]
fn keys_hold_no_placeholders_and_trigger_reads_only_the_payload() {
    assert_eq!(
        first(&http(json!({"body": {"{{trigger.payload.a}}": 1}}))),
        "bad_value"
    );
    assert_eq!(
        first(&flow(var(json!({"a": {"{{ vars.x }}": 1}})))),
        "bad_value"
    );
    for p in [
        "{{ trigger.status }}",
        "{{ trigger.topic.x }}",
        "{{ trigger.delivery_id ?? \"x\" }}",
        "{{ run.token }}",
    ] {
        assert_eq!(first(&flow(var(json!(p)))), "bad_path", "{p}");
    }
    let mut f = flow(var(json!("v")));
    f["steps"][0]["when"] = json!({"exists": "trigger.status"});
    assert_eq!(first(&f), "bad_path");
    ok(&flow(var(json!(
        "{{ trigger.payload }} {{ trigger.payload.a.b }}"
    ))));
}

#[test]
fn invisible_characters_are_refused() {
    for c in [
        "\\u180e", "\\u034f", "\\u115f", "\\u1160", "\\u3164", "\\uffa0", "\\u2800", "\\u00ad",
        "\\u200b", "\\u2060", "\\u206a", "\\ufff9",
    ] {
        let t = format!(r#"{{"format":"reyin-flow","format_version":1,"name":"a{c}b"}}"#);
        assert_eq!(
            parse_flow(t.as_bytes()).unwrap_err()[0].code,
            IssueCode::ControlCharacter,
            "{c}"
        );
    }
    // Emoji with a variation selector and ordinary non-ASCII text stay valid.
    let mut f = flow(var(json!("v")));
    f["name"] = json!("Etiqueta \u{1F3F7}\u{FE0F} caf\u{e9}");
    ok(&f);
}

#[test]
fn metadata_is_readable_but_never_outbound_payload() {
    for p in [
        "{{ trigger.source }}",
        "{{ trigger.topic }}",
        "{{ trigger.received_at }}",
        "{{ run.id }}",
        "{{ run.flow }}",
        "{{ run.started_at }}",
        "{{ run.mode }}",
    ] {
        ok(&flow(var(json!(p))));
        ok(&http(json!({"query": {"q": p}})));
    }
    let mut f = flow(var(json!("v")));
    f["steps"][0]["when"] = json!({"op": "eq", "path": "trigger.topic", "value": "orders/paid"});
    ok(&f);
    // A key path still names a payload field.
    let mut w = flow(var(json!("v")));
    w["trigger"] = json!({"kind": "webhook", "connection": "shop", "topic": "a", "business_key": "trigger.topic"});
    w["requires"] = json!({"connections": [{"alias": "shop", "kind": "shopify"}]});
    assert_eq!(first(&w), "bad_path");
    // Names: `pw` is caught as a whole word; look-alike letters are a documented limit.
    let mut q = serde_json::Map::new();
    q.insert("pw".into(), json!("v"));
    assert_eq!(first(&http(json!({"query": q}))), "literal_secret");
    for name in ["keyboard", "monkey"] {
        let mut q = serde_json::Map::new();
        q.insert(name.into(), json!("v"));
        assert_eq!(
            first(&http(json!({"query": q}))),
            "literal_secret",
            "{name}"
        );
    }
}
