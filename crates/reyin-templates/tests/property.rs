#![allow(clippy::unwrap_used)]

//! Property test: resolution never panics and never exceeds limits on arbitrary
//! template text and arbitrary records.

use proptest::prelude::*;
use reyin_model::label::LabelDocument;
use reyin_templates::{Engine, Record, RenderContext};

fn base() -> LabelDocument {
    serde_json::from_str(include_str!("../templates/samples/hello.json")).unwrap()
}

fn record_strategy() -> impl Strategy<Value = Record> {
    // Arbitrary JSON values, shallow, with printable-ish keys matching the template's
    // declared variables plus extras that must be ignored.
    let leaf = prop_oneof![
        any::<bool>().prop_map(serde_json::Value::from),
        any::<i64>().prop_map(serde_json::Value::from),
        any::<u32>().prop_map(serde_json::Value::from),
        any::<f64>().prop_map(|f| serde_json::Number::from_f64(f)
            .map_or(serde_json::Value::Null, serde_json::Value::Number)),
        "[a-zA-Z0-9 \\t\\n\\r{},]{0,200}".prop_map(serde_json::Value::from),
    ];
    let value = leaf.prop_recursive(2, 8, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(serde_json::Value::Array),
            prop::collection::hash_map("[a-z]{1,8}", inner, 0..4)
                .prop_map(|m| serde_json::Value::Object(m.into_iter().collect())),
        ]
    });
    prop::collection::hash_map("name|extra|unknown", value, 0..4)
        .prop_map(|m| m.into_iter().collect())
}

fn template_text_strategy() -> impl Strategy<Value = String> {
    // Expression-ish soup: literals, variables, functions, blocks — occasionally valid.
    prop_oneof![
        Just("plain text only".to_string()),
        "[a-z ]{0,80}".prop_map(|s| s),
        prop::collection::vec(
            prop_oneof![
                Just("{{name}}".to_string()),
                Just("{{upper name}}".to_string()),
                Just("{{#if extra}}E{{/if}}".to_string()),
                Just("{{#unless extra}}U{{/unless}}".to_string()),
                Just("{{default name \"-\"}}".to_string()),
                Just("{{concat name \" \" name}}".to_string()),
                Just("{{pad name 6 \"0\"}}".to_string()),
                Just("{{truncate name 2}}".to_string()),
                Just("{{unknown}}".to_string()),
                Just("{{broken".to_string()),
                Just("{{#if}}{{/if}}".to_string()),
                Just("{{{}}}".to_string()),
                "x{0,20}".prop_map(|s| s),
            ],
            0..12,
        )
        .prop_map(|parts| parts.concat()),
    ]
}

/// A template text built only from parts that parse and resolve, with multi-byte
/// literal text between them.
fn valid_template_text_strategy() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            Just("{{name}}".to_string()),
            Just("{{ upper name }}".to_string()),
            Just("{{#if extra}}É{{name}}!{{/if}}".to_string()),
            Just("{{#unless extra}}U{{#if name}}漢{{/if}}{{/unless}}".to_string()),
            Just("{{default name \"-\"}}".to_string()),
            Just("{{concat name \"é\" extra}}".to_string()),
            Just("{{pad name 6 \"0\"}}".to_string()),
            Just("{{truncate name 2}}".to_string()),
            "[a-zé漢👍 ]{0,6}".prop_map(|s| s),
        ],
        0..10,
    )
    .prop_map(|parts| parts.concat())
}

/// Valid styled runs for a text of `chars` characters, from arbitrary seeds: sorted,
/// not overlapping, inside the text, each with at least one override. A boundary may
/// fall anywhere, inside a `{{…}}` tag included.
fn runs_from(seeds: &[(u8, u8, u8)], chars: u32) -> Vec<reyin_model::label::TextRun> {
    let mut runs = Vec::new();
    let mut cursor = 0u32;
    for (gap, len, style) in seeds {
        let start = cursor + u32::from(gap % 7);
        let len = 1 + u32::from(len % 9);
        if start + len > chars {
            break;
        }
        cursor = start + len;
        runs.push(reyin_model::label::TextRun {
            start,
            len,
            weight: (style & 1 != 0 || style & 0b1110 == 0).then_some(700),
            italic: (style & 2 != 0).then_some(style & 16 != 0),
            underline: (style & 4 != 0).then_some(style & 32 != 0),
            strikethrough: (style & 8 != 0).then_some(style & 64 != 0),
        });
    }
    runs
}

fn text_decl(key: &str) -> reyin_model::label::VariableDecl {
    reyin_model::label::VariableDecl {
        key: key.to_string(),
        kind: reyin_model::label::VariableKind::Text { max_len: None },
        label: key.to_string(),
        required: false,
        default: None,
    }
}

fn first_text(doc: &LabelDocument) -> &reyin_model::label::TextElement {
    match &doc.elements[0] {
        reyin_model::label::Element::Text(t) => t,
        other => panic!("expected a text element, got {other:?}"),
    }
}

/// Template parts for the literal-style oracle, as (text, kind) stretches. Kind 0
/// is tag text; the others are literal text that is printed always (1), only when
/// `extra` is set (2), only when it is not (3), or only when it is not and `name`
/// has a value (4, a nested block). Literal text uses characters no
/// value and no function output can contain, so the literal characters of a
/// resolved text can be told apart from the values.
fn marked_part_strategy() -> impl Strategy<Value = Vec<(String, u8)>> {
    let lit = || "[A-Z É漢👍]{1,4}";
    let tag = |s: &str| Just(vec![(s.to_string(), 0u8)]);
    prop_oneof![
        lit().prop_map(|s| vec![(s, 1)]),
        tag("{{name}}"),
        tag("{{truncate name 2}}"),
        tag("{{pad name 6 \"0\"}}"),
        tag("{{concat name \"-\" extra}}"),
        lit().prop_map(|s| vec![
            ("{{#if extra}}".to_string(), 0),
            (s, 2),
            ("{{name}}{{/if}}".to_string(), 0),
        ]),
        (lit(), lit()).prop_map(|(a, b)| vec![
            ("{{#unless extra}}".to_string(), 0),
            (a, 3),
            ("{{#if name}}".to_string(), 0),
            (b, 4),
            ("{{/if}}{{/unless}}".to_string(), 0),
        ]),
    ]
}

/// The style of every character of a text element, read through `effective_runs`.
fn char_styles(el: &reyin_model::label::TextElement) -> Vec<reyin_model::label::ResolvedStyle> {
    let pieces = el.effective_runs().unwrap();
    if pieces.is_empty() {
        let base = reyin_model::label::ResolvedStyle {
            weight: el.weight,
            italic: el.italic,
            underline: el.underline,
            strikethrough: el.strikethrough,
        };
        return el.text.chars().map(|_| base).collect();
    }
    pieces
        .into_iter()
        .flat_map(|(range, style)| el.text[range].chars().map(move |_| style))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Oracle for literal text: every literal character that is printed keeps
    /// exactly the style it has in the template, whatever the values do around it
    /// and wherever the run boundaries fall.
    #[test]
    fn literal_characters_keep_their_exact_style(
        parts in prop::collection::vec(marked_part_strategy(), 0..8),
        seeds in prop::collection::vec(any::<(u8, u8, u8)>(), 0..12),
        name in "[a-z0-9{}é\u{301}ß]{0,8}",
        extra_on in any::<bool>(),
    ) {
        let mut tpl = base();
        tpl.schema_version = reyin_model::label::TEXT_RUNS_SCHEMA_VERSION;
        tpl.variables = vec![text_decl("name"), text_decl("extra")];
        let mut styled = first_text(&tpl).clone();
        styled.text = parts.iter().flatten().map(|(s, _)| s.as_str()).collect();
        styled.runs = runs_from(&seeds, styled.text.chars().count() as u32);
        // What the template says about each literal character that is printed.
        let source = char_styles(&styled);
        let printed = |kind: u8| match kind {
            1 => true,
            2 => extra_on,
            3 => !extra_on,
            4 => !extra_on && !name.is_empty(),
            _ => false,
        };
        let expected: Vec<_> = parts
            .iter()
            .flatten()
            .flat_map(|(s, kind)| s.chars().map(move |c| (c, *kind)))
            .zip(&source)
            .filter(|((_, kind), _)| printed(*kind))
            .map(|((c, _), style)| (c, *style))
            .collect();
        tpl.elements[0] = reyin_model::label::Element::Text(styled);
        prop_assert!(tpl.validate().is_empty(), "{:?}", tpl.validate());
        let record: Record = [("name", name.as_str()), ("extra", if extra_on { "y" } else { "" })]
            .into_iter()
            .map(|(k, v)| (k.to_string(), serde_json::Value::from(v)))
            .collect();
        let mut ctx = RenderContext::fixed();
        let outcome = Engine::new().resolve(&tpl, &[record], &mut ctx);
        prop_assert!(outcome.is_ok(), "{:?}", outcome.err());
        let doc = outcome.unwrap().labels.remove(0).document;
        let resolved = first_text(&doc);
        let is_literal = |c: char| c.is_ascii_uppercase() || " É漢👍".contains(c);
        let got: Vec<_> = resolved
            .text
            .chars()
            .zip(char_styles(resolved))
            .filter(|(c, _)| is_literal(*c))
            .collect();
        prop_assert_eq!(got, expected);
    }

    /// Whatever the template, the values and the (valid) runs: the resolved element
    /// is a valid document the renderer can read, the runs never change the text,
    /// and a text without runs comes out with the style it was written with.
    #[test]
    fn resolved_runs_are_always_valid(
        text in valid_template_text_strategy(),
        seeds in prop::collection::vec(any::<(u8, u8, u8)>(), 0..12),
        name in "[a-zA-Z0-9 {}é漢👍\u{301}]{0,12}",
        extra in prop_oneof![Just(String::new()), Just("y".to_string()), Just("{{name}}".to_string())],
    ) {
        let mut tpl = base();
        tpl.schema_version = reyin_model::label::TEXT_RUNS_SCHEMA_VERSION;
        tpl.variables = vec![text_decl("name"), text_decl("extra")];
        let mut plain = first_text(&tpl).clone();
        plain.text = text;
        let mut styled = plain.clone();
        styled.runs = runs_from(&seeds, styled.text.chars().count() as u32);
        prop_assert!(styled.validate_runs().is_ok());
        let record: Record = [("name", name), ("extra", extra)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), serde_json::Value::from(v)))
            .collect();
        let engine = Engine::new();
        let resolve = |el: &reyin_model::label::TextElement| {
            let mut tpl = tpl.clone();
            tpl.elements[0] = reyin_model::label::Element::Text(el.clone());
            prop_assert!(tpl.validate().is_empty(), "{:?}", tpl.validate());
            // `check` only ever adds a warning about a boundary inside a tag.
            for issue in engine.check(&tpl) {
                prop_assert_eq!(&issue.path, "greeting.runs");
                prop_assert_eq!(issue.severity, reyin_templates::Severity::Warning);
            }
            let mut ctx = RenderContext::fixed();
            let outcome = engine.resolve(&tpl, std::slice::from_ref(&record), &mut ctx);
            prop_assert!(outcome.is_ok(), "{:?}", outcome.err());
            Ok(outcome.unwrap().labels.remove(0).document)
        };
        let without = resolve(&plain)?;
        let with = resolve(&styled)?;
        prop_assert!(with.validate().is_empty(), "{:?}", with.validate());
        let (without, with) = (first_text(&without), first_text(&with));
        let pieces = with.effective_runs();
        prop_assert!(pieces.is_ok(), "{:?}", pieces);
        // The pieces cover the resolved text, in order, on character boundaries.
        let mut at = 0;
        for (range, _) in pieces.unwrap() {
            prop_assert_eq!(range.start, at);
            prop_assert!(with.text.get(range.clone()).is_some());
            at = range.end;
        }
        prop_assert!(at == 0 || at == with.text.len());
        // Runs never change the text, and a text without runs is resolved as before:
        // only its text is replaced.
        prop_assert_eq!(&with.text, &without.text);
        let mut expected = plain.clone();
        expected.text = without.text.clone();
        prop_assert_eq!(without, &expected);
        // No style comes from nowhere: a text whose runs only make parts bold can
        // only come out regular or bold, never italic or decorated.
        if styled.runs.iter().all(|r| r.italic.is_none() && r.underline.is_none() && r.strikethrough.is_none()) {
            prop_assert!(!with.italic && !with.underline && !with.strikethrough);
            prop_assert!(with.runs.iter().all(|r| r.weight == Some(700) || r.weight == Some(plain.weight)));
        }
    }

    #[test]
    fn resolve_never_panics(records in prop::collection::vec(record_strategy(), 0..8)) {
        let engine = Engine::new();
        let tpl = base();
        let mut ctx = RenderContext::fixed();
        // Err is fine (typed errors are the design); panics and hangs are not.
        let _ = engine.resolve(&tpl, &records, &mut ctx);
    }

    #[test]
    fn check_never_panics(text in template_text_strategy()) {
        let engine = Engine::new();
        let mut tpl = base();
        tpl.elements[0] = match &tpl.elements[0] {
            reyin_model::label::Element::Text(t) => {
                reyin_model::label::Element::Text(reyin_model::label::TextElement {
                    text,
                    ..t.clone()
                })
            }
            other => other.clone(),
        };
        let _ = engine.check(&tpl);
    }
}
