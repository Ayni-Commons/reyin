#![allow(clippy::unwrap_used)]

//! End-to-end resolution tests: variable kinds, `print_if`, counters, dates, secrets,
//! QR payload substitution, limits and determinism.

use reyin_model::label::{Element, LabelDocument, VariableDecl, VariableKind};
use reyin_model::units::Um;
#[cfg(feature = "import-compat")]
use reyin_templates::{CellKind, ColumnBinding, ColumnMapping, ColumnRef};
use reyin_templates::{
    CounterBlock, CounterSource, Engine, Record, RenderContext, ResolvedLabel, Severity,
    TemplateError,
};

fn common(id: &str, print_if: Option<&str>) -> reyin_model::label::ElementCommon {
    reyin_model::label::ElementCommon {
        id: id.to_string(),
        frame: reyin_model::geometry::Rect {
            x: Um(0),
            y: Um(0),
            w: Um(50_000),
            h: Um(10_000),
        },
        rotation: Default::default(),
        locked: false,
        hidden: false,
        print_if: print_if.map(|s| s.to_string()),
    }
}

fn text_el(id: &str, body: &str, print_if: Option<&str>) -> Element {
    Element::Text(reyin_model::label::TextElement {
        common: common(id, print_if),
        text: body.to_string(),
        font: None,
        size_pt: 10.0,
        weight: 400,
        italic: false,
        underline: false,
        strikethrough: false,
        align: Default::default(),
        valign: Default::default(),
        line_spacing: 1.0,
        fit: Default::default(),
        invert: false,
        runs: Vec::new(),
    })
}

fn decl(key: &str, kind: VariableKind, required: bool) -> VariableDecl {
    VariableDecl {
        key: key.to_string(),
        kind,
        label: key.to_string(),
        required,
        default: None,
    }
}

fn base() -> LabelDocument {
    let json = include_str!("../templates/samples/hello.json");
    serde_json::from_str(json).expect("hello.json parses")
}

fn with(tpl: LabelDocument, vars: Vec<VariableDecl>, els: Vec<Element>) -> LabelDocument {
    LabelDocument {
        variables: vars,
        elements: els,
        ..tpl
    }
}

fn record(pairs: &[(&str, serde_json::Value)]) -> Record {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn resolve_one(
    tpl: &LabelDocument,
    records: &[Record],
    ctx: &mut RenderContext,
) -> reyin_templates::ResolveOutcome {
    Engine::new()
        .resolve(tpl, records, ctx)
        .expect("resolve succeeds")
}

#[test]
fn text_substitution_with_functions() {
    let tpl = with(
        base(),
        vec![decl("name", VariableKind::Text { max_len: None }, true)],
        vec![text_el(
            "t",
            "Hello, {{upper name}} ({{trim pad_me}})",
            None,
        )],
    );
    // Unknown `pad_me` is a check error; use declared vars only.
    let tpl = with(
        tpl,
        vec![
            decl("name", VariableKind::Text { max_len: None }, true),
            decl("pad_me", VariableKind::Text { max_len: None }, false),
        ],
        vec![text_el(
            "t",
            "Hello, {{upper name}} ({{trim pad_me}})",
            None,
        )],
    );
    let mut ctx = RenderContext::fixed();
    let outcome = resolve_one(
        &tpl,
        &[record(&[
            ("name", "reyin".into()),
            ("pad_me", "  x ".into()),
        ])],
        &mut ctx,
    );
    assert_eq!(outcome.labels[0].text_of("t").unwrap(), "Hello, REYIN (x)");
}

#[cfg(feature = "import-compat")]
#[test]
fn imported_datetime_merges_into_a_date_variable() {
    // The XLSX importer emits offset-less ISO date-times; mapping and resolution
    // must accept them in the context time zone.
    let table = reyin_templates::import::Table {
        headers: vec!["ship".into()],
        rows: vec![vec!["2024-01-01T12:30:00".into()]],
    };
    let mapping = ColumnMapping {
        columns: vec![ColumnBinding {
            key: "ship".into(),
            column: ColumnRef::Index(0),
            kind: CellKind::Text,
        }],
    };
    let records = reyin_templates::import::map(&table, &mapping).unwrap();
    let tpl = with(
        base(),
        vec![decl("ship", VariableKind::Date { rule: None }, false)],
        vec![text_el("t", "{{date ship \"dd/MM/yyyy HH:mm\"}}", None)],
    );
    let mut ctx = RenderContext::fixed(); // UTC
    let outcome = resolve_one(&tpl, &records, &mut ctx);
    assert_eq!(outcome.labels[0].text_of("t").unwrap(), "01/01/2024 12:30");
}

#[test]
fn per_record_results_isolate_bad_rows() {
    let tpl = with(
        base(),
        vec![decl("must", VariableKind::Text { max_len: None }, true)],
        vec![text_el("t", "{{must}}", None)],
    );
    let records = vec![
        record(&[("must", serde_json::json!("a"))]),
        record(&[]),
        record(&[("must", serde_json::json!("c"))]),
    ];
    let mut ctx = RenderContext::fixed();
    let outcome = Engine::new()
        .resolve_records(&tpl, &records, &mut ctx)
        .expect("structural template is valid");
    assert_eq!(outcome.outcomes.len(), 3);
    assert_eq!(outcome.outcomes[0].index, 0);
    assert_eq!(
        outcome.outcomes[0]
            .result
            .as_ref()
            .unwrap()
            .text_of("t")
            .unwrap(),
        "a"
    );
    assert!(
        matches!(
            outcome.outcomes[1].result,
            Err(TemplateError::MissingRequired { .. })
        ),
        "{:?}",
        outcome.outcomes[1].result
    );
    assert_eq!(
        outcome.outcomes[2]
            .result
            .as_ref()
            .unwrap()
            .text_of("t")
            .unwrap(),
        "c"
    );
    assert!(!outcome.contains_secrets);
    // The all-or-nothing API is unchanged: the same batch fails.
    let mut ctx = RenderContext::fixed();
    assert!(matches!(
        Engine::new().resolve(&tpl, &records, &mut ctx),
        Err(TemplateError::MissingRequired { .. })
    ));
    // Structural problems still fail the batch (nothing can be resolved).
    let bad = with(base(), vec![], vec![]);
    let mut bad = bad;
    bad.variables.push(VariableDecl {
        key: "Bad-Key".into(),
        kind: VariableKind::Boolean,
        label: "x".into(),
        required: false,
        default: None,
    });
    let mut ctx = RenderContext::fixed();
    assert!(matches!(
        Engine::new().resolve_records(&bad, &records, &mut ctx),
        Err(TemplateError::InvalidDocument(_))
    ));
}

#[test]
fn per_record_counters_roll_back_failed_records() {
    let tpl = with(
        base(),
        vec![
            decl(
                "seq",
                VariableKind::Counter {
                    start: 1,
                    step: 1,
                    pad: 3,
                },
                false,
            ),
            decl("must", VariableKind::Text { max_len: None }, true),
        ],
        vec![text_el("t", "{{seq}}", None)],
    );
    let records = vec![
        record(&[("must", serde_json::json!("ok"))]),
        record(&[]),
        record(&[("must", serde_json::json!("ok2"))]),
    ];
    let mut ctx = RenderContext::fixed();
    let outcome = Engine::new()
        .resolve_records(&tpl, &records, &mut ctx)
        .unwrap();
    assert_eq!(
        outcome.outcomes[0]
            .result
            .as_ref()
            .unwrap()
            .text_of("t")
            .unwrap(),
        "001"
    );
    assert!(matches!(
        outcome.outcomes[1].result,
        Err(TemplateError::MissingRequired { .. })
    ));
    assert_eq!(
        outcome.outcomes[2]
            .result
            .as_ref()
            .unwrap()
            .text_of("t")
            .unwrap(),
        "002",
        "a failed record must not burn a serial"
    );
    assert_eq!(outcome.counters_next.get("seq"), Some(&3));
}

#[test]
fn per_record_results_flag_secrets_and_eval_errors() {
    let tpl = with(
        base(),
        vec![
            decl("secret", VariableKind::Secret { multiline: false }, false),
            decl("n", VariableKind::Number { pattern: None }, false),
        ],
        vec![text_el("t", "{{secret}} {{n}}", None)],
    );
    let records = vec![
        record(&[
            ("secret", serde_json::json!("hunter2")),
            ("n", serde_json::json!(1)),
        ]),
        record(&[
            ("secret", serde_json::json!("x")),
            ("n", serde_json::json!("no")),
        ]),
    ];
    let mut ctx = RenderContext::fixed();
    let outcome = Engine::new()
        .resolve_records(&tpl, &records, &mut ctx)
        .unwrap();
    assert!(outcome.contains_secrets);
    assert!(outcome.outcomes[0].result.is_ok());
    assert!(outcome.outcomes[1].result.is_err());
    // The 1-based error record is one more than the 0-based outcome index.
    if let Err(TemplateError::InvalidValue { record, .. }) = &outcome.outcomes[1].result {
        assert_eq!(*record, 2);
    } else {
        panic!("expected an invalid value on the second record");
    }
    // Empty input is a valid empty batch.
    let mut ctx = RenderContext::fixed();
    let empty = Engine::new().resolve_records(&tpl, &[], &mut ctx).unwrap();
    assert!(empty.outcomes.is_empty());
}

#[test]
fn per_record_resolve_rejects_template_syntax_errors_as_a_batch() {
    let tpl = with(base(), vec![], vec![text_el("t", "{{1 + }}", None)]);
    let records = vec![record(&[])];
    let mut ctx = RenderContext::fixed();
    assert!(matches!(
        Engine::new().resolve_records(&tpl, &records, &mut ctx),
        Err(TemplateError::InvalidDocument(_))
    ));
}

#[test]
fn required_variable_missing_is_error() {
    let tpl = with(
        base(),
        vec![decl("must", VariableKind::Text { max_len: None }, true)],
        vec![text_el("t", "{{must}}", None)],
    );
    let mut ctx = RenderContext::fixed();
    let err = Engine::new()
        .resolve(&tpl, &[Record::new()], &mut ctx)
        .unwrap_err();
    assert!(
        matches!(err, TemplateError::MissingRequired { .. }),
        "{err}"
    );
}

#[test]
fn choice_rejects_unknown_option() {
    let tpl = with(
        base(),
        vec![decl(
            "size",
            VariableKind::Choice {
                options: vec!["S".into(), "M".into()],
            },
            true,
        )],
        vec![text_el("t", "{{size}}", None)],
    );
    let mut ctx = RenderContext::fixed();
    let err = Engine::new()
        .resolve(&tpl, &[record(&[("size", "XL".into())])], &mut ctx)
        .unwrap_err();
    assert!(matches!(err, TemplateError::InvalidValue { .. }), "{err}");
}

#[test]
fn print_if_drops_elements_and_groups() {
    let group = Element::Group(reyin_model::label::GroupElement {
        common: common("g", Some("show")),
        children: vec![
            text_el("inner", "inside", None),
            text_el("inner_cond", "C", Some("show")),
        ],
    });
    let tpl = with(
        base(),
        vec![decl("show", VariableKind::Boolean, false)],
        vec![
            text_el("always", "A", None),
            group,
            text_el("never", "N", Some("show")),
        ],
    );
    let mut ctx = RenderContext::fixed();
    let off = resolve_one(&tpl, &[record(&[("show", false.into())])], &mut ctx);
    assert_eq!(off.labels[0].text_of("always").unwrap(), "A");
    assert!(off.labels[0].text_of("inner").is_none());
    assert!(off.labels[0].text_of("never").is_none());
    // print_if evaluates to true with a non-empty string too.
    let on = resolve_one(&tpl, &[record(&[("show", "yes".into())])], &mut ctx);
    assert_eq!(on.labels[0].text_of("inner").unwrap(), "inside");
    assert_eq!(on.labels[0].text_of("inner_cond").unwrap(), "C");
    // A settled condition is cleared on the group and on its children, or the
    // renderer would drop them.
    let group = on.labels[0]
        .document
        .elements
        .iter()
        .find(|e| e.common().id == "g")
        .unwrap();
    assert_eq!(group.common().print_if, None);
    let Element::Group(g) = group else {
        panic!("group")
    };
    assert!(g.children.iter().all(|c| c.common().print_if.is_none()));
}

#[test]
fn if_unless_blocks() {
    let tpl = with(
        base(),
        vec![decl("fragile", VariableKind::Boolean, false)],
        vec![text_el(
            "t",
            "{{#if fragile}}F{{/if}}{{#unless fragile}}S{{/unless}}",
            None,
        )],
    );
    let mut ctx = RenderContext::fixed();
    let yes = resolve_one(&tpl, &[record(&[("fragile", true.into())])], &mut ctx);
    assert_eq!(yes.labels[0].text_of("t").unwrap(), "F");
    let no = resolve_one(&tpl, &[record(&[("fragile", false.into())])], &mut ctx);
    assert_eq!(no.labels[0].text_of("t").unwrap(), "S");
}

#[test]
fn counters_advance_per_record_and_report_last() {
    let tpl = with(
        base(),
        vec![decl(
            "serial",
            VariableKind::Counter {
                start: 100,
                step: 5,
                pad: 6,
            },
            false,
        )],
        vec![text_el("t", "{{serial}}", None)],
    );
    let mut ctx = RenderContext::fixed();
    let outcome = resolve_one(&tpl, &[record(&[]), record(&[]), record(&[])], &mut ctx);
    assert_eq!(outcome.labels[0].text_of("t").unwrap(), "000100");
    assert_eq!(outcome.labels[1].text_of("t").unwrap(), "000105");
    assert_eq!(outcome.labels[2].text_of("t").unwrap(), "000110");
    assert_eq!(outcome.counters_used, vec![("serial".to_string(), 110)]);
    assert_eq!(outcome.counters_next.get("serial"), Some(&115));
}

#[test]
fn counters_continue_from_local_journal() {
    let tpl = with(
        base(),
        vec![decl(
            "serial",
            VariableKind::Counter {
                start: 1,
                step: 1,
                pad: 0,
            },
            false,
        )],
        vec![text_el("t", "{{serial}}", None)],
    );
    let mut ctx = RenderContext::fixed();
    ctx.counters = CounterSource::Local([("serial".to_string(), 500)].into_iter().collect());
    let outcome = resolve_one(&tpl, &[record(&[]), record(&[])], &mut ctx);
    assert_eq!(outcome.labels[0].text_of("t").unwrap(), "500");
    assert_eq!(outcome.counters_used, vec![("serial".to_string(), 501)]);
}

#[test]
fn allocated_block_exhaustion_is_error() {
    let tpl = with(
        base(),
        vec![decl(
            "serial",
            VariableKind::Counter {
                start: 1,
                step: 1,
                pad: 0,
            },
            false,
        )],
        vec![text_el("t", "{{serial}}", None)],
    );
    let mut ctx = RenderContext::fixed();
    ctx.counters = CounterSource::Allocated(
        [(
            "serial".to_string(),
            CounterBlock {
                start: 10,
                step: 1,
                count: 2,
            },
        )]
        .into_iter()
        .collect(),
    );
    let outcome = resolve_one(&tpl, &[record(&[]), record(&[])], &mut ctx);
    assert_eq!(outcome.labels[1].text_of("t").unwrap(), "11");
    let err = Engine::new()
        .resolve(&tpl, &[record(&[]), record(&[]), record(&[])], &mut ctx)
        .unwrap_err();
    assert!(
        matches!(err, TemplateError::CounterExhausted { .. }),
        "{err}"
    );
}

#[test]
fn counter_element_rewrites_to_text() {
    let el = Element::Counter(reyin_model::label::CounterElement {
        common: common("c", None),
        name: "serials".to_string(),
        start: 7,
        step: 3,
        pad: 4,
        prefix: "SN-".to_string(),
        suffix: "!".to_string(),
        style: Default::default(),
    });
    let tpl = with(base(), vec![], vec![el]);
    let mut ctx = RenderContext::fixed();
    let outcome = resolve_one(&tpl, &[record(&[]), record(&[])], &mut ctx);
    assert_eq!(outcome.labels[0].text_of("c").unwrap(), "SN-0007!");
    assert_eq!(outcome.labels[1].text_of("c").unwrap(), "SN-0010!");
    assert_eq!(outcome.counters_used, vec![("serials".to_string(), 10)]);
}

#[test]
fn date_variable_with_rule_uses_pinned_now() {
    let tpl = with(
        base(),
        vec![decl(
            "ship",
            VariableKind::Date {
                rule: Some("today+3d".to_string()),
            },
            false,
        )],
        vec![text_el("t", "{{date ship \"dd/MM/yyyy\"}}", None)],
    );
    let mut ctx = RenderContext::fixed(); // 2024-01-01T00:00:00Z, UTC
    let outcome = resolve_one(&tpl, &[record(&[])], &mut ctx);
    assert_eq!(outcome.labels[0].text_of("t").unwrap(), "04/01/2024");
}

#[test]
fn a_bound_date_value_wins_over_a_rule() {
    // A data column bound to a `today` rule is used; the rule is only the fallback.
    let tpl = with(
        base(),
        vec![decl(
            "ship",
            VariableKind::Date {
                rule: Some("today+3d".to_string()),
            },
            false,
        )],
        vec![text_el("t", "{{date ship \"dd/MM/yyyy\"}}", None)],
    );
    let mut ctx = RenderContext::fixed(); // 2024-01-01T00:00:00Z, UTC
    let outcome = resolve_one(
        &tpl,
        &[record(&[("ship", serde_json::json!("2024-02-02"))])],
        &mut ctx,
    );
    assert_eq!(outcome.labels[0].text_of("t").unwrap(), "02/02/2024");
}

#[test]
fn a_bound_date_value_fills_a_rule_less_variable() {
    let tpl = with(
        base(),
        vec![decl("ship", VariableKind::Date { rule: None }, false)],
        vec![text_el("t", "{{date ship \"dd/MM/yyyy\"}}", None)],
    );
    let mut ctx = RenderContext::fixed();
    let outcome = resolve_one(
        &tpl,
        &[record(&[("ship", serde_json::json!("2024-02-02"))])],
        &mut ctx,
    );
    assert_eq!(outcome.labels[0].text_of("t").unwrap(), "02/02/2024");
}

#[test]
fn a_null_date_default_is_absent() {
    let mut ship = decl(
        "ship",
        VariableKind::Date {
            rule: Some("today+3d".to_string()),
        },
        false,
    );
    ship.default = Some(serde_json::Value::Null);
    let tpl = with(
        base(),
        vec![ship],
        vec![text_el("t", "{{date ship \"dd/MM/yyyy\"}}", None)],
    );
    let mut ctx = RenderContext::fixed(); // 2024-01-01T00:00:00Z, UTC
    let outcome = resolve_one(&tpl, &[record(&[])], &mut ctx);
    assert_eq!(outcome.labels[0].text_of("t").unwrap(), "04/01/2024");
}

#[test]
fn date_element_rewrites_to_text_with_offset() {
    let el = Element::Date(reyin_model::label::DateElement {
        common: common("d", None),
        format: "dd/MM/yyyy".to_string(),
        offset: Some("+1d".to_string()),
        timezone: None,
        style: Default::default(),
    });
    let tpl = with(base(), vec![], vec![el]);
    let mut ctx = RenderContext::fixed();
    let outcome = resolve_one(&tpl, &[record(&[])], &mut ctx);
    assert_eq!(outcome.labels[0].text_of("d").unwrap(), "02/01/2024");
}

#[test]
fn number_variable_formats_with_pattern() {
    let tpl = with(
        base(),
        vec![decl(
            "price",
            VariableKind::Number {
                pattern: Some("#,##0.00".to_string()),
            },
            true,
        )],
        vec![text_el("t", "{{number price \"#,##0.00\"}}", None)],
    );
    let mut ctx = RenderContext::fixed();
    let outcome = resolve_one(&tpl, &[record(&[("price", 1234.5.into())])], &mut ctx);
    assert_eq!(outcome.labels[0].text_of("t").unwrap(), "1,234.50");
}

#[test]
fn secret_substitutes_and_flags_without_leaking() {
    let tpl = with(
        base(),
        vec![decl(
            "wifi_key",
            VariableKind::Secret { multiline: false },
            true,
        )],
        vec![text_el("t", "Key: {{wifi_key}}", None)],
    );
    let mut ctx = RenderContext::fixed();
    let outcome = resolve_one(&tpl, &[record(&[("wifi_key", "s3cret!".into())])], &mut ctx);
    let label = &outcome.labels[0];
    assert_eq!(label.text_of("t").unwrap(), "Key: s3cret!");
    assert!(label.contains_secrets);
    assert!(outcome.contains_secrets);
    // Debug never shows the value.
    let debug = format!("{label:?}");
    assert!(!debug.contains("s3cret"), "{debug}");
    // Errors never show the value: too-long secret reports lengths only.
    let long = "x".repeat(5000);
    let err = Engine::new()
        .resolve(&tpl, &[record(&[("wifi_key", long.into())])], &mut ctx)
        .unwrap_err();
    let msg = err.to_string();
    assert!(!msg.contains("xxxxx"), "{msg}");
    assert!(msg.contains("5000"), "{msg}");
}

#[test]
fn qr_payload_string_substitution() {
    let qr = Element::Qr(reyin_model::label::QrElement {
        common: common("q", None),
        payload: serde_json::json!({
            "format": "wifi",
            "ssid": "{{network}}",
            "security": "wpa",
            "password": "{{wifi_key}}",
            "hidden": false,
        }),
        ecc: Default::default(),
        min_module_um: Um(500),
        version: None,
        logo: None,
    });
    let tpl = with(
        base(),
        vec![
            decl("network", VariableKind::Text { max_len: None }, true),
            decl("wifi_key", VariableKind::Secret { multiline: false }, true),
        ],
        vec![qr],
    );
    let mut ctx = RenderContext::fixed();
    let outcome = resolve_one(
        &tpl,
        &[record(&[
            ("network", "Net".into()),
            ("wifi_key", "pw".into()),
        ])],
        &mut ctx,
    );
    let payload = outcome.labels[0].document.elements[0].clone();
    let Element::Qr(qr) = payload else {
        panic!("qr stays a qr element");
    };
    assert_eq!(qr.payload["ssid"], "Net");
    assert_eq!(qr.payload["password"], "pw");
    assert!(outcome.labels[0].contains_secrets);
}

#[test]
fn qr_variable_serializes_into_text() {
    let tpl = with(
        base(),
        vec![decl("wifi_qr", VariableKind::Qr, true)],
        vec![text_el("t", "{{wifi_qr}}", None)],
    );
    let mut ctx = RenderContext::fixed();
    let payload = serde_json::json!({
        "format": "wifi",
        "ssid": "Cafe",
        "security": "nopass",
        "hidden": false,
    });
    let outcome = resolve_one(&tpl, &[record(&[("wifi_qr", payload)])], &mut ctx);
    assert_eq!(
        outcome.labels[0].text_of("t").unwrap(),
        "WIFI:T:nopass;S:Cafe;P:;H:false;;"
    );
}

#[test]
fn bad_qr_payload_is_invalid_value() {
    let tpl = with(
        base(),
        vec![decl("wifi_qr", VariableKind::Qr, true)],
        vec![text_el("t", "{{wifi_qr}}", None)],
    );
    let mut ctx = RenderContext::fixed();
    let err = Engine::new()
        .resolve(
            &tpl,
            &[record(&[(
                "wifi_qr",
                serde_json::json!({"format": "nope"}),
            )])],
            &mut ctx,
        )
        .unwrap_err();
    assert!(matches!(err, TemplateError::InvalidValue { .. }), "{err}");
}

#[test]
fn output_limit_is_typed_error() {
    let tpl = with(
        base(),
        vec![decl("big", VariableKind::Text { max_len: None }, true)],
        vec![text_el("t", "{{big}}", None)],
    );
    let huge = "x".repeat(70_000);
    let mut ctx = RenderContext::fixed();
    let err = Engine::new()
        .resolve(&tpl, &[record(&[("big", huge.into())])], &mut ctx)
        .unwrap_err();
    assert!(matches!(err, TemplateError::OutputLimit { .. }), "{err}");
}

#[test]
fn resolution_is_deterministic() {
    let tpl = with(
        base(),
        vec![
            decl("a", VariableKind::Text { max_len: None }, true),
            decl(
                "n",
                VariableKind::Date {
                    rule: Some("now".to_string()),
                },
                false,
            ),
            decl(
                "c",
                VariableKind::Counter {
                    start: 1,
                    step: 2,
                    pad: 3,
                },
                false,
            ),
        ],
        vec![text_el("t", "{{a}} {{date n \"HH:mm:ss\"}} {{c}}", None)],
    );
    let records = vec![
        record(&[("a", "one".into())]),
        record(&[("a", "two".into())]),
    ];
    let mut ctx1 = RenderContext::fixed();
    let mut ctx2 = RenderContext::fixed();
    let first = Engine::new().resolve(&tpl, &records, &mut ctx1).unwrap();
    let second = Engine::new().resolve(&tpl, &records, &mut ctx2).unwrap();
    assert_eq!(first, second);
}

#[test]
fn check_reports_static_problems_with_positions() {
    let tpl = with(
        base(),
        vec![],
        vec![
            text_el("bad", "a {{unknown}} b", None),
            text_el("mis", "{{#if x}}c{{/unless}}", None),
        ],
    );
    let issues = Engine::new().check(&tpl);
    assert!(
        issues
            .iter()
            .any(|i| i.severity == Severity::Error
                && i.message.contains("unknown variable `unknown`")),
        "{issues:?}"
    );
    assert!(
        issues.iter().any(|i| i.message.contains("closed by")),
        "{issues:?}"
    );
}

#[test]
fn form_schema_mirrors_declarations() {
    let tpl = with(
        base(),
        vec![
            decl("name", VariableKind::Text { max_len: Some(40) }, true),
            decl(
                "ship",
                VariableKind::Date {
                    rule: Some("today+3d".to_string()),
                },
                false,
            ),
        ],
        vec![],
    );
    let form = Engine::new().form(&tpl);
    assert_eq!(form.fields.len(), 2);
    assert_eq!(form.fields[0].key, "name");
    assert!(form.fields[0].required);
    assert_eq!(form.fields[1].key, "ship");
}

#[test]
fn empty_records_yield_empty_outcome() {
    let tpl = base();
    let mut ctx = RenderContext::fixed();
    let outcome = Engine::new().resolve(&tpl, &[], &mut ctx).unwrap();
    assert!(outcome.labels.is_empty());
    assert!(!outcome.contains_secrets);
}

#[cfg(feature = "import-compat")]
#[test]
fn column_mapping_produces_records() {
    let table = reyin_templates::Table {
        headers: vec!["name".to_string(), "qty".to_string()],
        rows: vec![vec!["Apples".to_string(), "3".to_string()]],
    };
    let mapping = ColumnMapping {
        columns: vec![
            ColumnBinding {
                key: "name".to_string(),
                column: ColumnRef::ByHeader("name".to_string()),
                kind: CellKind::Text,
            },
            ColumnBinding {
                key: "qty".to_string(),
                column: ColumnRef::Index(1),
                kind: CellKind::Number,
            },
        ],
    };
    let records = reyin_templates::import::map(&table, &mapping).unwrap();
    assert_eq!(records[0]["qty"], 3);
}

/// ResolvedLabel derefs to the document.
#[test]
fn deref_to_document() {
    let tpl = base();
    let mut ctx = RenderContext::fixed();
    let outcome: reyin_templates::ResolveOutcome = resolve_one(&tpl, &[record(&[])], &mut ctx);
    let label: &ResolvedLabel = &outcome.labels[0];
    let _doc: &LabelDocument = label;
    assert_eq!(label.name, "Hello");
}

#[test]
fn output_budget_is_per_label_not_per_merge() {
    let text = "x".repeat(32_000);
    let tpl = with(base(), vec![], vec![text_el("body", &text, None)]);
    // Together these labels exceed 16 MiB, but each label is within its budget.
    let records = vec![Record::new(); 600];
    let outcome = resolve_one(&tpl, &records, &mut RenderContext::fixed());
    assert_eq!(outcome.labels.len(), 600);
}

#[test]
fn per_label_output_budget_still_rejects_amplification() {
    let text = "x".repeat(32_000);
    let elements = (0..600)
        .map(|i| text_el(&format!("body-{i}"), &text, None))
        .collect();
    let tpl = with(base(), vec![], elements);
    let err = Engine::new()
        .resolve(&tpl, &[Record::new()], &mut RenderContext::fixed())
        .unwrap_err();
    assert!(matches!(err, TemplateError::OutputLimit { .. }), "{err}");
}

#[test]
fn element_ids_do_not_alias_nested_field_keys() {
    let mut tpl = base();
    tpl.variables.clear();
    tpl.elements = vec![
        serde_json::from_value(serde_json::json!({
            "type":"counter", "id":"serial", "frame":{"x":0,"y":0,"w":50000,"h":10000},
            "name":"serial", "start":1, "step":1, "pad":0, "prefix":"SN-", "suffix":""
        }))
        .unwrap(),
        text_el("serial.prefix", "Customer", None),
        text_el("serial\u{1f}printIf", "Visible", None),
    ];
    let outcome = resolve_one(&tpl, &[Record::new()], &mut RenderContext::fixed());
    assert_eq!(outcome.labels[0].text_of("serial"), Some("SN-1"));
    assert_eq!(outcome.labels[0].text_of("serial.prefix"), Some("Customer"));
}

#[test]
fn a_blank_optional_qr_link_hides_the_code_instead_of_failing_the_label() {
    // The built-in shipping labels have an optional tracking link behind a QR
    // code; without it the whole label used to fail at render time.
    let tpl = reyin_templates::builtin::get("builtin:shipping-4x6").expect("builtin");
    let mut sample = reyin_templates::builtin::sample("builtin:shipping-4x6").expect("sample");
    sample.remove("tracking_url");
    let mut ctx = RenderContext::fixed();
    let resolved = Engine::new()
        .resolve(&tpl, &[sample], &mut ctx)
        .expect("a label without a tracking link resolves");
    let qr = resolved
        .labels
        .iter()
        .flat_map(|label| label.document.elements.iter())
        .find_map(|el| match el {
            Element::Qr(qr) if qr.common.id == "tracking-qr" => Some(qr.clone()),
            _ => None,
        })
        .expect("the QR element is still present");
    assert!(qr.common.hidden, "an empty QR is hidden, not drawn");
}

#[test]
fn secret_line_feed_needs_the_multiline_attribute() {
    let run = |multiline: bool| {
        let tpl = with(
            base(),
            vec![decl("k", VariableKind::Secret { multiline }, true)],
            vec![text_el("t", "{{k}}", None)],
        );
        let mut ctx = RenderContext::fixed();
        Engine::new().resolve(&tpl, &[record(&[("k", "a\nb\n".into())])], &mut ctx)
    };
    let err = run(false).unwrap_err().to_string();
    assert!(
        err.contains("single line") && !err.contains("a\nb"),
        "{err}"
    );
    let ok = run(true).unwrap();
    assert_eq!(ok.labels[0].text_of("t").unwrap(), "a\nb\n");
}

use reyin_model::label::TextRun;

fn bold(run: &mut TextRun) {
    run.weight = Some(700);
}

fn italic(run: &mut TextRun) {
    run.italic = Some(true);
}

fn underline(run: &mut TextRun) {
    run.underline = Some(true);
}

/// One run to build: first character, number of characters, style.
type RunSpec = (u32, u32, fn(&mut TextRun));

/// A text element with styled runs, counted in characters of `body`.
fn styled_el(id: &str, body: &str, runs: &[RunSpec]) -> Element {
    let Element::Text(mut text) = text_el(id, body, None) else {
        unreachable!("text_el builds a text element");
    };
    text.runs = runs
        .iter()
        .map(|(start, len, set)| {
            let mut run = TextRun {
                start: *start,
                len: *len,
                ..Default::default()
            };
            set(&mut run);
            run
        })
        .collect();
    Element::Text(text)
}

/// A run over the first occurrence of `part` in `body`, counted in characters.
fn on(body: &str, part: &str, set: fn(&mut TextRun)) -> RunSpec {
    let at = body.find(part).expect("part of the text");
    (
        body[..at].chars().count() as u32,
        part.chars().count() as u32,
        set,
    )
}

/// A template (format 4, so it may carry runs) with one text variable per key.
fn styled_tpl(keys: &[&str], els: Vec<Element>) -> LabelDocument {
    let vars = keys
        .iter()
        .map(|key| decl(key, VariableKind::Text { max_len: None }, false))
        .collect();
    let mut tpl = with(base(), vars, els);
    tpl.schema_version = reyin_model::label::TEXT_RUNS_SCHEMA_VERSION;
    assert!(tpl.validate().is_empty(), "{:?}", tpl.validate());
    tpl
}

fn find_text<'a>(elements: &'a [Element], id: &str) -> Option<&'a reyin_model::label::TextElement> {
    elements.iter().find_map(|el| match el {
        Element::Text(t) if t.common.id == id => Some(t),
        Element::Group(g) => find_text(&g.children, id),
        _ => None,
    })
}

fn runs_of(label: &ResolvedLabel, id: &str) -> Vec<TextRun> {
    find_text(&label.document.elements, id)
        .expect("text element")
        .runs
        .clone()
}

/// The style of each character of a resolved text, read the way the renderer reads
/// it (`effective_runs`): `B` bold, `I` italic, `U` underlined, `*` more than one of
/// them, `.` none. Also checks that the resolved label is a valid document.
fn style_map(label: &ResolvedLabel, id: &str) -> String {
    assert!(
        label.document.validate().is_empty(),
        "{:?}",
        label.document.validate()
    );
    let el = find_text(&label.document.elements, id).expect("text element");
    let code = |weight: u16, italic: bool, underline: bool| match (weight >= 700, italic, underline)
    {
        (false, false, false) => '.',
        (true, false, false) => 'B',
        (false, true, false) => 'I',
        (false, false, true) => 'U',
        _ => '*',
    };
    let pieces = el.effective_runs().expect("runs fit the resolved text");
    if pieces.is_empty() {
        let c = code(el.weight, el.italic, el.underline);
        return el.text.chars().map(|_| c).collect();
    }
    let mut out = String::new();
    for (range, style) in pieces {
        let c = code(style.weight, style.italic, style.underline);
        out.extend(el.text[range].chars().map(|_| c));
    }
    assert_eq!(out.chars().count(), el.text.chars().count());
    out
}

/// Resolve one record of text values and return the label.
fn resolve_values(tpl: &LabelDocument, values: &[(&str, &str)]) -> ResolvedLabel {
    let rec: Vec<(&str, serde_json::Value)> =
        values.iter().map(|(k, v)| (*k, (*v).into())).collect();
    let mut ctx = RenderContext::fixed();
    resolve_one(tpl, &[record(&rec)], &mut ctx).labels.remove(0)
}

#[test]
fn styled_runs_of_a_text_without_placeholders_are_kept_as_written() {
    // The second element's run covers its whole text: valid, though a canonical
    // writer would have set the element's weight instead. Neither is rewritten.
    let tpl = styled_tpl(
        &["x"],
        vec![
            styled_el("fixed", "Hello", &[(0, 2, bold)]),
            styled_el("whole", "Hé", &[(0, 2, bold)]),
            text_el("plain", "Bye {{x}}", None),
        ],
    );
    assert!(Engine::new().check(&tpl).is_empty());
    let label = resolve_values(&tpl, &[("x", "a much longer value")]);
    for id in ["fixed", "whole"] {
        let before = find_text(&tpl.elements, id).unwrap();
        let after = find_text(&label.document.elements, id).unwrap();
        assert_eq!(after, before, "{id}");
    }
    assert_eq!(style_map(&label, "fixed"), "BB...");
    assert_eq!(style_map(&label, "whole"), "BB");
    assert_eq!(label.text_of("plain").unwrap(), "Bye a much longer value");
    assert!(runs_of(&label, "plain").is_empty());
}

#[test]
fn a_bold_placeholder_prints_its_whole_value_in_bold() {
    let body = "Name: {{x}}!";
    let tpl = styled_tpl(
        &["x"],
        vec![styled_el("t", body, &[on(body, "{{x}}", bold)])],
    );
    // Placeholders alone are no problem: the check stays quiet.
    assert!(Engine::new().check(&tpl).is_empty());
    for (value, text, styles) in [
        ("Al", "Name: Al!", "......BB."),
        (
            "a much longer value",
            "Name: a much longer value!",
            "......BBBBBBBBBBBBBBBBBBB.",
        ),
        ("", "Name: !", "......."),
        // An emoji with a skin tone (two characters) and a ZWJ family (five).
        ("👍🏽👨‍👩‍👧", "Name: 👍🏽👨‍👩‍👧!", "......BBBBBBB."),
        // "e" with two combining marks is three characters.
        ("e\u{301}\u{323}", "Name: e\u{301}\u{323}!", "......BBB."),
        ("漢字ラベル", "Name: 漢字ラベル!", "......BBBBB."),
    ] {
        let label = resolve_values(&tpl, &[("x", value)]);
        assert_eq!(label.text_of("t").unwrap(), text);
        assert_eq!(style_map(&label, "t"), styles, "value {value:?}");
    }
    // The run itself, for one value: after the six literal characters, two long.
    let label = resolve_values(&tpl, &[("x", "Al")]);
    let runs = runs_of(&label, "t");
    assert_eq!(runs.len(), 1);
    assert_eq!(
        (runs[0].start, runs[0].len, runs[0].weight),
        (6, 2, Some(700))
    );
}

#[test]
fn a_run_around_a_placeholder_stretches_and_shrinks_with_the_value() {
    // Multi-byte literal text on both sides: the offsets are characters, not bytes.
    let body = "áb{{x}}çd";
    let tpl = styled_tpl(
        &["x"],
        vec![styled_el("t", body, &[on(body, "b{{x}}ç", italic)])],
    );
    assert!(Engine::new().check(&tpl).is_empty());
    for (value, styles) in [("", ".II."), ("v", ".III."), ("värde 値", ".IIIIIIIII.")] {
        let label = resolve_values(&tpl, &[("x", value)]);
        assert_eq!(label.text_of("t").unwrap(), format!("áb{value}çd"));
        assert_eq!(style_map(&label, "t"), styles, "value {value:?}");
        assert_eq!(runs_of(&label, "t").len(), 1);
    }
}

#[test]
fn a_run_boundary_inside_a_tag_is_widened_and_reported() {
    let tpl = styled_tpl(
        &["x"],
        vec![
            // Ends after "a{{": inside the tag.
            styled_el("ends", "a{{x}}b", &[(0, 3, bold)]),
            // Starts at "x}}b": inside the tag.
            styled_el("starts", "a{{x}}b", &[(3, 4, bold)]),
            // One run ends inside the tag and another starts there: the tag has
            // the style in force at its opening `{{`.
            styled_el("both", "a{{x}}b", &[(0, 2, bold), (4, 3, italic)]),
            // Inside the tag only.
            styled_el("within", "a{{x}}b", &[(3, 1, underline)]),
            // On the tag's own edges: nothing to report.
            styled_el("snapped", "a{{x}}b", &[(1, 5, bold)]),
            // Inside a block tag, which prints nothing.
            styled_el("block", "a{{#if x}}b{{/if}}", &[(0, 4, bold)]),
            // Inside a group: one text with a misplaced run, one without.
            Element::Group(reyin_model::label::GroupElement {
                common: common("g", None),
                children: vec![
                    styled_el("grouped", "a{{x}}b", &[(0, 3, bold)]),
                    styled_el("grouped_ok", "a{{x}}b", &[(1, 5, bold)]),
                ],
            }),
        ],
    );
    let issues = Engine::new().check(&tpl);
    let paths: Vec<&str> = issues.iter().map(|i| i.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "block.runs",
            "both.runs",
            "ends.runs",
            "grouped.runs",
            "starts.runs",
            "within.runs"
        ],
        "{issues:?}"
    );
    for issue in &issues {
        assert_eq!(issue.severity, Severity::Warning);
        // One message for every tag: true for a placeholder and for a block tag.
        assert!(
            issue.message.contains("starts or ends inside")
                && issue
                    .message
                    .contains("whole value takes the first formatting")
                && issue.message.contains("a block tag prints nothing"),
            "{}",
            issue.message
        );
    }
    let label = resolve_values(&tpl, &[("x", "val")]);
    for id in ["ends", "starts", "both", "within", "snapped"] {
        assert_eq!(label.text_of(id).unwrap(), "avalb");
    }
    assert_eq!(style_map(&label, "ends"), "BBBB.");
    assert_eq!(style_map(&label, "starts"), ".BBBB");
    assert_eq!(style_map(&label, "both"), "BBBBI");
    assert_eq!(style_map(&label, "within"), ".UUU.");
    assert_eq!(style_map(&label, "snapped"), ".BBB.");
    assert_eq!(style_map(&label, "grouped"), "BBBB.");
    assert_eq!(style_map(&label, "grouped_ok"), ".BBB.");
    assert_eq!(label.text_of("block").unwrap(), "ab");
    assert_eq!(style_map(&label, "block"), "B.");
}

#[test]
fn runs_inside_around_and_across_a_block() {
    let body = "A{{#if on}}B{{x}}C{{/if}}D{{#unless on}}E{{/unless}}";
    let tpl = styled_tpl(
        &["on", "x"],
        vec![
            styled_el("inside", body, &[on(body, "B{{x}}", bold)]),
            styled_el(
                "around",
                body,
                &[on(body, "{{#if on}}B{{x}}C{{/if}}", italic)],
            ),
            styled_el("across", body, &[on(body, "A{{#if on}}B", bold)]),
            styled_el(
                "tail",
                body,
                &[
                    on(body, "C{{/if}}D", underline),
                    on(body, "{{#unless on}}E{{/unless}}", bold),
                ],
            ),
        ],
    );
    assert!(Engine::new().check(&tpl).is_empty());
    // Taken: the block's text is there, and the `unless` block is not.
    let taken = resolve_values(&tpl, &[("on", "yes"), ("x", "vv")]);
    assert_eq!(taken.text_of("inside").unwrap(), "ABvvCD");
    assert_eq!(style_map(&taken, "inside"), ".BBB..");
    assert_eq!(style_map(&taken, "around"), ".IIII.");
    assert_eq!(style_map(&taken, "across"), "BB....");
    assert_eq!(style_map(&taken, "tail"), "....UU");
    // Not taken: the block is gone and the runs over it shrink or go with it.
    let skipped = resolve_values(&tpl, &[("on", ""), ("x", "vv")]);
    assert_eq!(skipped.text_of("inside").unwrap(), "ADE");
    assert_eq!(style_map(&skipped, "inside"), "...");
    assert!(runs_of(&skipped, "inside").is_empty());
    assert_eq!(style_map(&skipped, "around"), "...");
    assert_eq!(style_map(&skipped, "across"), "B..");
    assert_eq!(style_map(&skipped, "tail"), ".UB");
}

#[test]
fn neighbouring_placeholders_keep_their_own_styles() {
    let body = "{{a}}{{b}}";
    let tpl = styled_tpl(
        &["a", "b"],
        vec![styled_el(
            "t",
            body,
            &[on(body, "{{a}}", bold), on(body, "{{b}}", italic)],
        )],
    );
    assert!(Engine::new().check(&tpl).is_empty());
    for (a, b, styles) in [
        ("one", "two", "BBBIII"),
        ("", "two", "III"),
        ("one", "", "BBB"),
        ("", "", ""),
        ("é", "漢漢", "BII"),
    ] {
        let label = resolve_values(&tpl, &[("a", a), ("b", b)]);
        assert_eq!(label.text_of("t").unwrap(), format!("{a}{b}"));
        assert_eq!(style_map(&label, "t"), styles, "{a:?} {b:?}");
    }
}

#[test]
fn a_value_with_braces_is_not_read_as_a_template() {
    let body = "[{{x}}] {{y}}";
    let tpl = styled_tpl(
        &["x", "y"],
        vec![styled_el(
            "t",
            body,
            &[on(body, "{{x}}", bold), on(body, "{{y}}", italic)],
        )],
    );
    let label = resolve_values(&tpl, &[("x", "{{y}} {{#if"), ("y", "}}")]);
    assert_eq!(label.text_of("t").unwrap(), "[{{y}} {{#if] }}");
    assert_eq!(style_map(&label, "t"), ".BBBBBBBBBBB..II");
    // A text that resolves to its own source is still mapped piece by piece.
    let same = styled_tpl(&["x"], vec![styled_el("t", "{{x}}", &[(0, 2, bold)])]);
    let label = resolve_values(&same, &[("x", "{{x}}")]);
    assert_eq!(label.text_of("t").unwrap(), "{{x}}");
    assert_eq!(style_map(&label, "t"), "BBBBB");
}

#[test]
fn functions_that_change_the_length_keep_the_styles_in_place() {
    let body = "<{{pad x 6 \"0\"}}|{{truncate x 2}}|{{upper x}}|{{concat x \"-\" x}}>";
    let tpl = styled_tpl(
        &["x"],
        vec![styled_el(
            "t",
            body,
            &[
                on(body, "{{pad x 6 \"0\"}}", bold),
                on(body, "{{truncate x 2}}|", italic),
                on(body, "{{concat x \"-\" x}}", underline),
            ],
        )],
    );
    assert!(Engine::new().check(&tpl).is_empty());
    let label = resolve_values(&tpl, &[("x", "abc")]);
    assert_eq!(label.text_of("t").unwrap(), "<000abc|ab|ABC|abc-abc>");
    assert_eq!(style_map(&label, "t"), ".BBBBBB.III....UUUUUUU.");
    let label = resolve_values(&tpl, &[("x", "ß")]);
    let text = label.text_of("t").unwrap().to_string();
    assert!(text.starts_with("<00000ß|ß|"), "{text}");
    assert!(text.ends_with("|ß-ß>"), "{text}");
    let styles = style_map(&label, "t");
    assert!(styles.starts_with(".BBBBBB.II."), "{styles}");
    assert!(styles.ends_with(".UUU."), "{styles}");
}

#[test]
fn styled_runs_are_resolved_inside_a_group_and_for_every_record() {
    let group = |children: Vec<Element>| {
        Element::Group(reyin_model::label::GroupElement {
            common: common("g", None),
            children,
        })
    };
    let tpl = styled_tpl(
        &["x"],
        vec![group(vec![
            styled_el("inner", "{{x}} tail", &[(0, 5, bold)]),
            styled_el("kept", "Hello", &[(0, 2, bold)]),
        ])],
    );
    assert!(Engine::new().check(&tpl).is_empty());
    let mut ctx = RenderContext::fixed();
    let records = [
        record(&[("x", "v".into())]),
        record(&[("x", "longer".into())]),
        record(&[("x", "".into())]),
    ];
    let outcome = resolve_one(&tpl, &records, &mut ctx);
    let maps: Vec<String> = outcome
        .labels
        .iter()
        .map(|label| style_map(label, "inner"))
        .collect();
    assert_eq!(maps, ["B.....", "BBBBBB.....", "....."]);
    for label in &outcome.labels {
        assert_eq!(style_map(label, "kept"), "BB...");
    }
}
