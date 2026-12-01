#![allow(clippy::unwrap_used)]

//! CUR-01 / MD-16: raw printer-command elements are never template-expanded, and are
//! refused outright when the record values come from an untrusted source.
//!
//! Mitigated threats: printer-language injection, second-order template
//! injection. Hostile values carry ZPL, EPL, CPCL, TSPL, ESC/POS control bytes and
//! template syntax.

use reyin_model::ErrorCode;
use reyin_model::document::Language;
use reyin_model::label::{
    Element, ElementCommon, GroupElement, LabelDocument, RawElement, TextElement, VariableDecl,
    VariableKind,
};
use reyin_model::units::Um;
use reyin_templates::{Engine, Record, RenderContext, Severity, TemplateError};

fn common(id: &str, print_if: Option<&str>) -> ElementCommon {
    ElementCommon {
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
        print_if: print_if.map(str::to_string),
    }
}

fn text_el(id: &str, body: &str) -> Element {
    Element::Text(TextElement {
        common: common(id, None),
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

fn raw_el(id: &str, language: Language, data: &str) -> Element {
    raw_el_with(id, language, data, None, false)
}

fn raw_el_with(
    id: &str,
    language: Language,
    data: &str,
    print_if: Option<&str>,
    hidden: bool,
) -> Element {
    let mut common = common(id, print_if);
    common.hidden = hidden;
    Element::RawPassthrough(RawElement {
        common,
        language,
        data: data.to_string(),
    })
}

fn group_el(id: &str, children: Vec<Element>) -> Element {
    Element::Group(GroupElement {
        common: common(id, None),
        children,
    })
}

fn doc(elements: Vec<Element>) -> LabelDocument {
    let json = include_str!("../templates/samples/hello.json");
    let base: LabelDocument = serde_json::from_str(json).unwrap();
    LabelDocument {
        variables: vec![VariableDecl {
            key: "name".to_string(),
            kind: VariableKind::Text { max_len: None },
            label: "name".to_string(),
            required: false,
            default: None,
        }],
        elements,
        ..base
    }
}

fn record(name: &str) -> Record {
    let mut r = Record::new();
    r.insert("name".into(), serde_json::Value::String(name.to_string()));
    r
}

fn raw_data(label: &reyin_templates::ResolvedLabel, id: &str) -> Option<String> {
    fn find(els: &[Element], id: &str) -> Option<String> {
        for el in els {
            match el {
                Element::RawPassthrough(r) if r.common.id == id => return Some(r.data.clone()),
                Element::Group(g) => {
                    if let Some(d) = find(&g.children, id) {
                        return Some(d);
                    }
                }
                _ => {}
            }
        }
        None
    }
    find(&label.document.elements, id)
}

/// Hostile values per printer language, plus template syntax. Each is data and must
/// never reach a raw element.
fn hostile_values() -> Vec<(&'static str, String)> {
    vec![
        ("zpl", "^XA^FO10,10^FDpwned^FS^PQ9999^XZ".to_string()),
        ("zpl-tilde", "~JR~DGR:X.GRF,1,1,00^FS~SD30".to_string()),
        ("zpl-hex", "_5EXA_5ECC_7E".to_string()),
        ("epl", "\nN\nA10,10,0,1,1,1,N,\"x\"\nP9999\n".to_string()),
        (
            "cpcl",
            "\r\n! 0 200 200 210 1\r\nTEXT 4 0 0 0 x\r\nPRINT\r\n".to_string(),
        ),
        (
            "tspl",
            "\"\r\nCLS\r\nTEXT 10,10,\"1\",0,1,1,\"x\"\r\nPRINT 9999\r\n".to_string(),
        ),
        (
            "escpos",
            "\u{1b}p\u{0}\u{19}\u{fa}\u{1d}V\u{41}\u{0}\u{10}\u{14}\u{1}\u{0}\u{5}\u{1c}\u{18}"
                .to_string(),
        ),
        ("nul", "a\u{0}b".to_string()),
        ("template-var", "{{name}}".to_string()),
        ("template-block", "{{#if name}}x{{/if}}".to_string()),
        ("template-secret", "{{secret.x}}${x}".to_string()),
        ("template-unterminated", "{{".to_string()),
    ]
}

const LANGUAGES: [Language; 5] = [
    Language::Zpl,
    Language::Epl,
    Language::Cpcl,
    Language::Tspl,
    Language::EscPos,
];

/// A plain raw element per language (no variables), with every control form the
/// languages use. Passes through verbatim in trusted mode.
const PLAIN_RAW: [&str; 5] = [
    "^XA^FO50,50^FDX^FS^XZ",
    "N\nA10,10,0,1,1,1,N,\"x\"\nP1\n",
    "! 0 200 200 210 1\r\nTEXT 4 0 0 0 x\r\nPRINT\r\n",
    "CLS\r\nTEXT 10,10,\"1\",0,1,1,\"x\"\r\nPRINT 1\r\n",
    "\u{1b}@\u{1d}V\u{0}",
];

// ---- trusted mode ----------------------------------------------------------

#[test]
fn plain_raw_passes_verbatim_in_trusted_mode() {
    for (language, data) in LANGUAGES.iter().zip(PLAIN_RAW) {
        let tpl = doc(vec![
            text_el("t", "Hello {{name}}"),
            raw_el("r", language.clone(), data),
        ]);
        let engine = Engine::new();
        assert!(engine.check(&tpl).is_empty(), "{language:?}");
        let mut ctx = RenderContext::fixed();
        assert!(!ctx.untrusted_values, "the default is trusted");
        let out = engine.resolve(&tpl, &[record("Reyin")], &mut ctx).unwrap();
        assert_eq!(raw_data(&out.labels[0], "r").as_deref(), Some(data));
        assert_eq!(out.labels[0].text_of("t"), Some("Hello Reyin"));

        let outcome = engine
            .resolve_records(&tpl, &[record("Reyin")], &mut RenderContext::fixed())
            .unwrap();
        let label = outcome.outcomes[0].result.as_ref().unwrap();
        assert_eq!(raw_data(label, "r").as_deref(), Some(data));
    }
}

#[test]
fn raw_next_to_hostile_values_is_unchanged_and_values_stay_literal_text() {
    for (name, value) in hostile_values() {
        // Template syntax in a value is data too: it comes out literally in the text.
        let tpl = doc(vec![
            text_el("t", "{{name}}"),
            raw_el("r", Language::Zpl, "^XA^FDfixed^FS^XZ"),
            group_el("g", vec![raw_el("gr", Language::Epl, "N\nP1\n")]),
        ]);
        let out = Engine::new()
            .resolve(&tpl, &[record(&value)], &mut RenderContext::fixed())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(out.labels[0].text_of("t"), Some(value.as_str()), "{name}");
        assert_eq!(
            raw_data(&out.labels[0], "r").as_deref(),
            Some("^XA^FDfixed^FS^XZ"),
            "{name}"
        );
        assert_eq!(
            raw_data(&out.labels[0], "gr").as_deref(),
            Some("N\nP1\n"),
            "{name}"
        );
    }
}

#[test]
fn variables_in_raw_are_refused_at_resolve() {
    for template_syntax in [
        "^FD{{name}}^FS",
        "{{#if name}}^PQ9{{/if}}",
        "x{{",
        "{{ upper name }}",
    ] {
        let tpl = doc(vec![raw_el("r", Language::Zpl, template_syntax)]);
        let engine = Engine::new();
        let err = engine
            .resolve(&tpl, &[record("v")], &mut RenderContext::fixed())
            .unwrap_err();
        assert!(
            matches!(&err, TemplateError::RawElementVariables { element } if element == "r"),
            "{template_syntax}: {err:?}"
        );
        // The message names the element, never a value.
        assert!(!err.to_string().contains("\"v\""));
        // Whole-call failure from `resolve_records` too: it is structural.
        let err = engine
            .resolve_records(&tpl, &[record("v")], &mut RenderContext::fixed())
            .unwrap_err();
        assert!(
            matches!(err, TemplateError::RawElementVariables { .. }),
            "{template_syntax}: {err:?}"
        );
        let mapped: reyin_model::Error = err.into();
        assert_eq!(mapped.code, ErrorCode::EInvalidDocument);
    }
}

#[test]
fn variables_in_raw_are_refused_when_nested_hidden_or_conditional() {
    let cases = [
        group_el("g", vec![raw_el("r", Language::Zpl, "^FD{{name}}^FS")]),
        raw_el_with("r", Language::Zpl, "^FD{{name}}^FS", None, true),
        raw_el_with("r", Language::Zpl, "^FD{{name}}^FS", Some("false"), false),
    ];
    for el in cases {
        let tpl = doc(vec![el]);
        let err = Engine::new()
            .resolve(&tpl, &[record("v")], &mut RenderContext::fixed())
            .unwrap_err();
        assert!(
            matches!(err, TemplateError::RawElementVariables { .. }),
            "{err:?}"
        );
    }
}

#[test]
fn check_reports_variables_in_raw_as_an_error() {
    let tpl = doc(vec![
        raw_el("ok", Language::Zpl, "^XA^XZ"),
        group_el("g", vec![raw_el("bad", Language::Zpl, "^FD{{name}}^FS")]),
    ]);
    let issues = Engine::new().check(&tpl);
    let errors: Vec<_> = issues
        .iter()
        .filter(|i| i.severity == Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "{issues:?}");
    assert_eq!(errors[0].path, "bad");
}

// ---- untrusted mode --------------------------------------------------------

#[test]
fn any_raw_element_is_refused_in_untrusted_mode() {
    let engine = Engine::new();
    let mut elements = vec![
        raw_el("plain", Language::Zpl, "^XA^XZ"),
        group_el("g", vec![raw_el("plain", Language::Epl, "N\nP1\n")]),
        raw_el_with("hidden", Language::Tspl, "CLS\r\n", None, true),
        raw_el_with("cond", Language::Cpcl, "PRINT\r\n", Some("false"), false),
    ];
    // A group element id must be unique in a valid document: rename the nested one.
    if let Element::Group(g) = &mut elements[1] {
        g.children = vec![raw_el("nested", Language::Epl, "N\nP1\n")];
    }
    for el in elements {
        let id = el.common().id.clone();
        let tpl = doc(vec![text_el("t", "{{name}}"), el]);
        let mut ctx = RenderContext::fixed().with_untrusted_values(true);
        let err = engine.resolve(&tpl, &[record("v")], &mut ctx).unwrap_err();
        assert!(
            matches!(err, TemplateError::RawElementUntrusted { .. }),
            "{id}: {err:?}"
        );
        let mut ctx = RenderContext::fixed().with_untrusted_values(true);
        let err = engine
            .resolve_records(&tpl, &[record("v")], &mut ctx)
            .unwrap_err();
        assert!(
            matches!(err, TemplateError::RawElementUntrusted { .. }),
            "{id}: {err:?}"
        );
        let mapped: reyin_model::Error = err.into();
        assert_eq!(mapped.code, ErrorCode::EUnsupportedOption);
    }
}

#[test]
fn untrusted_hostile_values_resolve_as_literal_text_without_raw() {
    let engine = Engine::new();
    for (name, value) in hostile_values() {
        let tpl = doc(vec![text_el("t", "{{name}}")]);
        let mut ctx = RenderContext::fixed().with_untrusted_values(true);
        let out = engine
            .resolve(&tpl, &[record(&value)], &mut ctx)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(out.labels[0].text_of("t"), Some(value.as_str()), "{name}");
        assert!(
            out.labels[0]
                .document
                .elements
                .iter()
                .all(|e| !matches!(e, Element::RawPassthrough(_))),
            "{name}"
        );
    }
}

#[test]
fn untrusted_refusal_wins_over_variable_refusal_and_leaks_no_value() {
    let tpl = doc(vec![raw_el("r", Language::Zpl, "^FD{{name}}^FS")]);
    let secret_looking = "^XA^PQ9999^XZ-hostile";
    let mut ctx = RenderContext::fixed().with_untrusted_values(true);
    let err = Engine::new()
        .resolve(&tpl, &[record(secret_looking)], &mut ctx)
        .unwrap_err();
    assert!(matches!(err, TemplateError::RawElementUntrusted { .. }));
    assert!(!err.to_string().contains("hostile"));
}
