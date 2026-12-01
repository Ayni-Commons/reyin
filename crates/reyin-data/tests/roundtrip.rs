//! Mapped output goes through the template engine unchanged
//! (`map_output_round_trips_through_resolve`, C1-081, acceptance 23).
#![allow(clippy::unwrap_used)]

mod common;

use common::{by_header, decl, number, table, text};
use reyin_data::{LocaleTag, ValidateOptions, map};
use reyin_model::geometry::Rect;
use reyin_model::label::{Element, ElementCommon, LabelDocument, TextElement, VariableKind};
use reyin_model::units::Um;
use reyin_templates::{Engine, RenderContext};

fn text_el(id: &str, body: &str) -> Element {
    Element::Text(TextElement {
        common: ElementCommon {
            id: id.to_string(),
            frame: Rect {
                x: Um(0),
                y: Um(0),
                w: Um(50_000),
                h: Um(10_000),
            },
            rotation: Default::default(),
            locked: false,
            hidden: false,
            print_if: None,
        },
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

fn base() -> LabelDocument {
    serde_json::from_str(include_str!(
        "../../reyin-templates/templates/samples/hello.json"
    ))
    .expect("hello.json parses")
}

#[test]
fn map_output_round_trips_through_resolve() {
    let dates = [
        "2026-01-31",
        "31/01/2026",
        "2026-01-31 12:30:15",
        "2026-01-31T12:30:15.5",
        "2026-01-31T12:30:15.123456",
        "2026-01-31T12:30:15Z",
        "2026-01-31T12:30:15+02:00",
        "29/02/2028",
    ];
    let rows: Vec<Vec<String>> = dates
        .iter()
        .enumerate()
        .map(|(i, d)| {
            vec![
                format!("Item {i}"),
                format!("{}", i * 10 + 1),
                (*d).to_owned(),
                if i % 2 == 0 { "Red" } else { "green" }.to_owned(),
                if i % 2 == 0 { "yes" } else { "0" }.to_owned(),
                "line one\nline two".to_owned(),
                "pa55word".to_owned(),
            ]
        })
        .collect();
    let refs: Vec<Vec<&str>> = rows
        .iter()
        .map(|r| r.iter().map(String::as_str).collect())
        .collect();
    let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
    let keys = ["name", "qty", "ship", "color", "flag", "note", "pw"];
    let t = table(&keys, &slices);
    let decls = vec![
        decl("name", text(Some(40))),
        decl("qty", number()),
        decl("ship", VariableKind::Date { rule: None }),
        decl(
            "color",
            VariableKind::Choice {
                options: vec!["Red".into(), "Green".into()],
            },
        ),
        decl("flag", VariableKind::Boolean),
        decl("note", VariableKind::Multiline { max_len: None }),
        decl("pw", VariableKind::Secret { multiline: false }),
    ];
    let mut o = ValidateOptions::default();
    o.locale = Some(LocaleTag::PtBr);
    let out = map(&t, &by_header(&keys), &decls, &o).unwrap();
    assert_eq!(out.records.len(), dates.len(), "{:?}", out.report.records);
    assert!(out.contains_secrets);

    let tpl = LabelDocument {
        variables: decls,
        elements: vec![text_el(
            "t",
            "{{name}} {{qty}} {{date ship \"yyyy-MM-dd\"}} {{color}}",
        )],
        ..base()
    };
    let mut ctx = RenderContext::fixed();
    let outcome = Engine::new()
        .resolve_records(&tpl, &out.records, &mut ctx)
        .unwrap();
    assert_eq!(outcome.outcomes.len(), dates.len());
    for (i, r) in outcome.outcomes.iter().enumerate() {
        let label = r
            .result
            .as_ref()
            .unwrap_or_else(|e| panic!("{}: {e}", dates[i]));
        assert!(
            label
                .text_of("t")
                .unwrap()
                .starts_with(&format!("Item {i} {}", i * 10 + 1))
        );
    }
    assert!(outcome.contains_secrets);
    // The converted date of the `+02:00` value keeps its offset and date.
    assert_eq!(out.records[6]["ship"], "2026-01-31T12:30:15+02:00");
}

#[test]
fn an_empty_optional_cell_lets_the_declaration_default_apply() {
    let t = table(&["name"], &[&[""]]);
    let mut d = decl("name", text(None));
    d.default = Some(serde_json::json!("anonymous"));
    let mut o = ValidateOptions::default();
    o.untrusted = false;
    let out = map(&t, &by_header(&["name"]), std::slice::from_ref(&d), &o).unwrap();
    let tpl = LabelDocument {
        variables: vec![d],
        elements: vec![text_el("t", "{{name}}")],
        ..base()
    };
    let mut ctx = RenderContext::fixed();
    let r = Engine::new()
        .resolve_records(&tpl, &out.records, &mut ctx)
        .unwrap();
    assert_eq!(
        r.outcomes[0].result.as_ref().unwrap().text_of("t").unwrap(),
        "anonymous"
    );
}
