//! Tests of the drawing of the selected pack entry in the host: the layout drawing
//! from the engine's sampled text, outlines in place of symbols, the mask box, the entries outside
//! the sample, the newest-wins ticket and the corpus. This file reads values on purpose (it plants
//! canaries and looks for them), so the exposure gate's scan does not cover it.

use super::exposure::{LayoutText, layout_drawable};
use super::pack_tests::{Rig, csv, pack, plain, rig_with, run};
use reyin_editor_core::screens::batch::preview_step::{
    DrawingAnswer, DrawingReason, MASK, RowDrawing,
};
use reyin_editor_core::screens::corpus::{LONG_RUN, XSS_CORPUS};
use reyin_editor_core::screens::pack::api::{PackApi, PackPlanHandle};
use reyin_editor_core::screens::pack::check::{EntryRow, EntryStateView};
use reyin_editor_core::screens::{ApiErrorKind, PageRequest};
use reyin_model::label::{Element, LabelDocument};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Duration;

fn frame(x: i32, y: i32, w: i32, h: i32) -> Value {
    json!({"x": x, "y": y, "w": w, "h": h})
}

/// A label with two texts, a QR code, a barcode, a 2D code, a date and a picture: everything the
/// layout drawing must turn into text or an outline.
fn rich_document() -> LabelDocument {
    let mut doc = serde_json::to_value(super::pack_tests::document(false)).expect("value");
    doc["media"]["size"] = json!({"width": 100_000, "length": 60_000});
    doc["elements"] = json!([
        {"type": "text", "id": "who", "frame": frame(500, 500, 45000, 4000),
            "text": "{{name}}", "sizePt": 9, "weight": 400},
        {"type": "text", "id": "post", "frame": frame(500, 5000, 45000, 4000),
            "text": "Post {{postcode}}", "sizePt": 9, "weight": 400},
        {"type": "text", "id": "fixed", "frame": frame(500, 9000, 45000, 4000),
            "text": "Ship to", "sizePt": 9, "weight": 400},
        {"type": "barcode", "id": "bar", "frame": frame(500, 14000, 45000, 6000),
            "symbology": "code128", "data": "{{postcode}}", "moduleUm": 200, "heightUm": 5000,
            "humanReadable": "none"},
        {"type": "matrix2d", "id": "dm", "frame": frame(500, 25000, 8000, 8000),
            "symbology": "datamatrix", "data": "{{name}}", "moduleUm": 250},
        {"type": "qr", "id": "qr", "frame": frame(52000, 500, 22000, 22000),
            "payload": {"format": "url", "url": "https://e.test/{{postcode}}"}, "minModuleUm": 400},
    ]);
    serde_json::from_value(doc).expect("document")
}

/// The rig with the rich label and `rows` entries, planned.
fn planned(rows: usize) -> (Rig, PackPlanHandle) {
    let mut data = String::from("Name,Postcode,Code\n");
    for n in 0..rows {
        data.push_str(&format!("\"Name {n}\",\"{:05}\",\"x{n}\"\n", n + 1000));
    }
    planned_from(&data)
}

fn planned_from(data: &str) -> (Rig, PackPlanHandle) {
    let p = pack(
        "orders",
        "Order pack",
        "Shipping label",
        &["default"],
        false,
    );
    let rig = rig_with(data, &[p], 1, false);
    *rig.doc.borrow_mut() = rich_document();
    let summary = rig.plan();
    let plan = summary.plan;
    (rig, plan)
}

fn entries(rig: &Rig, plan: PackPlanHandle) -> Vec<EntryRow> {
    let groups = run(rig.api.pack_groups(plan, 0, PageRequest::plan_rows(100))).expect("groups");
    let mut out = Vec::new();
    for g in groups.items() {
        let page = run(rig
            .api
            .pack_entries(plan, g.group, 0, PageRequest::plan_rows(100)))
        .expect("entries");
        out.extend(page.items().iter().cloned());
    }
    out
}

fn texts_of(elements: &[Element], out: &mut Vec<(String, String)>) {
    for e in elements {
        match e {
            Element::Text(t) => out.push((t.common.id.clone(), t.text.clone())),
            Element::Group(g) => texts_of(&g.children, out),
            _ => {}
        }
    }
}

fn kinds_of(elements: &[Element], out: &mut Vec<&'static str>) {
    for e in elements {
        let kind = match e {
            Element::Text(_) => "text",
            Element::Qr(_) => "qr",
            Element::Barcode(_) => "barcode",
            Element::Matrix2d(_) => "matrix2d",
            Element::Image(_) => "image",
            Element::Table(_) => "table",
            Element::Rect(_) => "rect",
            Element::Group(g) => {
                kinds_of(&g.children, out);
                "group"
            }
            _ => "other",
        };
        out.push(kind);
    }
}

/// Every element of `elements`, groups opened (a group comes before its children).
fn flat_of<'a>(elements: &'a [Element], out: &mut Vec<&'a Element>) {
    for e in elements {
        out.push(e);
        if let Element::Group(g) = e {
            flat_of(&g.children, out);
        }
    }
}

/// The words an outline carries, and the mask: the only text a drawing holds that is not a sample.
const FIXED_WORDS: [&str; 7] = [
    "QR code", "barcode", "2D code", "table", "date", "counter", "image",
];

/// The document the renderer is given holds `value` in sampled text at most: no outline, shape or
/// symbol element carries it (a symbol would hold it as its data), and the word of an outline is
/// one of the fixed words or the mask. Only the first sixteen characters of the value are looked
/// for, and only when there are at least eight (a shorter run could match a field name of the
/// element's own JSON).
fn assert_only_sampled_text_holds(doc: &LabelDocument, value: &str) {
    let probe: String = value.chars().take(16).collect();
    let escaped = serde_json::to_string(&probe).expect("json");
    let needle = &escaped[1..escaped.len() - 1];
    let mut all = Vec::new();
    flat_of(&doc.elements, &mut all);
    for e in all {
        let id = e.common().id.as_str();
        match e {
            Element::Text(t) if id.ends_with("~word") => assert!(
                FIXED_WORDS.contains(&t.text.as_str()) || t.text == MASK,
                "{id} says {:?}",
                t.text
            ),
            // A sampled text, and a group (its children are looked at one by one).
            Element::Text(_) | Element::Group(_) => {}
            other => {
                assert!(
                    probe.chars().count() < 8
                        || !serde_json::to_string(other).expect("json").contains(needle),
                    "{id} holds the value"
                );
                assert!(
                    !matches!(
                        other,
                        Element::Qr(_)
                            | Element::Barcode(_)
                            | Element::Matrix2d(_)
                            | Element::Table(_)
                            | Element::Image(_)
                    ),
                    "{id} is a symbol"
                );
            }
        }
    }
}

fn drawn(answer: Result<DrawingAnswer, reyin_editor_core::screens::ApiError>) -> RowDrawing {
    match answer.expect("an answer") {
        DrawingAnswer::Drawn(d) => d,
        other => panic!("not drawn: {other:?}"),
    }
}

#[test]
fn entry_drawing_uses_the_sampled_text_of_the_table() {
    let (rig, plan) = planned(5);
    let listed = entries(&rig, plan);
    assert_eq!(listed.len(), 5);
    for (i, entry) in listed.iter().enumerate() {
        let made = rig
            .api
            .packs
            .entry_drawable(plan, entry.number)
            .expect("known entry")
            .expect("a drawing is made");
        let mut texts = Vec::new();
        texts_of(&made.label.document.elements, &mut texts);
        // Every text of the table is a text of the drawing, with the same value.
        assert!(!entry.texts.is_empty());
        for shown in &entry.texts {
            let id = shown.name.as_str();
            let drawn_text = texts
                .iter()
                .find(|(drawn_id, _)| drawn_id == id)
                .unwrap_or_else(|| panic!("{id} is drawn: {texts:?}"));
            assert_eq!(drawn_text.1, shown.value.as_str(), "entry {i}, {id}");
        }
        // And nothing else of the label's text is drawn: no unresolved placeholder.
        assert!(texts.iter().all(|(_, t)| !t.contains("{{")), "{texts:?}");
    }
    let picture = drawn(run(rig.api.entry_drawing(plan, listed[0].number, 1)));
    assert!(picture.png.starts_with(b"\x89PNG"));
    assert!(picture.width_px > 0 && picture.height_px > 0);
}

#[test]
fn pack_qr_and_barcode_are_outlines_not_symbols() {
    let (rig, plan) = planned(2);
    let first = entries(&rig, plan)[0].number;
    let made = rig
        .api
        .packs
        .entry_drawable(plan, first)
        .expect("known")
        .expect("drawn");
    let mut kinds = Vec::new();
    kinds_of(&made.label.document.elements, &mut kinds);
    for symbol in ["qr", "barcode", "matrix2d", "image", "table"] {
        assert!(!kinds.contains(&symbol), "{symbol} in {kinds:?}");
    }
    let mut texts = Vec::new();
    texts_of(&made.label.document.elements, &mut texts);
    for word in ["QR code", "barcode", "2D code"] {
        assert!(texts.iter().any(|(_, t)| t == word), "{word}: {texts:?}");
    }
    // No value of the entry is in any outline: the symbols hold no data at all.
    let outlines: Vec<&Element> = made
        .label
        .document
        .elements
        .iter()
        .filter(|e| matches!(e.common().id.as_str(), "bar" | "dm" | "qr"))
        .chain(
            made.label
                .document
                .elements
                .iter()
                .filter(|e| e.common().id.ends_with("~word")),
        )
        .collect();
    assert_eq!(outlines.len(), 6);
    let json = serde_json::to_string(&outlines).expect("json");
    assert!(
        !json.contains("Name 0") && !json.contains("01000"),
        "{json}"
    );
}

#[test]
fn a_masked_sample_is_a_box_with_the_mask_and_never_the_value() {
    let template = rich_document();
    let texts = vec![
        LayoutText {
            element_id: "who".into(),
            text: "Jane Example".into(),
            masked: false,
        },
        LayoutText {
            element_id: "post".into(),
            // The engine withholds a masked text: nothing is held. A planted value must still
            // never be drawn when the flag is set.
            text: "CANARY-PLANTED-SECRET".into(),
            masked: true,
        },
    ];
    let made = layout_drawable(&template, &texts);
    let json = serde_json::to_string(&made.label.document.elements).expect("json");
    assert!(!json.contains("CANARY"), "{json}");
    let mut found = Vec::new();
    texts_of(&made.label.document.elements, &mut found);
    assert!(found.iter().any(|(_, t)| t == MASK), "{found:?}");
    assert!(found.iter().any(|(_, t)| t == "Jane Example"));
    // A text with no sample is not drawn, and no unresolved placeholder is.
    assert!(found.iter().all(|(id, _)| id != "fixed"));
    assert!(!json.contains("{{"));
}

/// A label whose elements print on a condition (`printIf`) and some that do not, at the top level
/// and inside two groups.
fn conditional_document() -> LabelDocument {
    let mut doc = serde_json::to_value(super::pack_tests::document(false)).expect("value");
    doc["media"]["size"] = json!({"width": 100_000, "length": 60_000});
    let text = |id: &str, y: i32, print_if: Option<&str>| {
        json!({"type": "text", "id": id, "frame": frame(500, y, 45000, 4000),
            "text": "{{name}}", "sizePt": 9, "weight": 400, "printIf": print_if})
    };
    let rect = |id: &str, y: i32, print_if: Option<&str>| {
        json!({"type": "rect", "id": id, "frame": frame(500, y, 8000, 3000),
            "strokeUm": 150, "printIf": print_if})
    };
    let qr = |id: &str, y: i32, print_if: Option<&str>| {
        json!({"type": "qr", "id": id, "frame": frame(500, y, 12000, 12000),
            "payload": {"format": "url", "url": "https://e.test/{{postcode}}"},
            "minModuleUm": 400, "printIf": print_if})
    };
    doc["elements"] = json!([
        text("who", 500, None),
        text("when-code", 5000, Some("code")),
        rect("box-plain", 9000, None),
        rect("box-if", 13000, Some("code")),
        qr("qr-plain", 17000, None),
        qr("qr-if", 30000, Some("code")),
        {"type": "barcode", "id": "bar-if", "frame": frame(500, 44000, 45000, 6000),
            "symbology": "code128", "data": "{{postcode}}", "moduleUm": 200, "heightUm": 5000,
            "humanReadable": "none", "printIf": "code"},
        {"type": "group", "id": "group-if", "frame": frame(50000, 500, 40000, 30000),
            "printIf": "code", "children": [
                text("g-text", 0, None),
                rect("g-rect", 5000, None),
            ]},
        {"type": "group", "id": "group-plain", "frame": frame(50000, 32000, 40000, 25000),
            "children": [
                text("p-text", 0, None),
                rect("p-rect-if", 5000, Some("code")),
                rect("p-rect", 9000, None),
                qr("p-qr-if", 12000, Some("code")),
                qr("p-qr", 12000, None),
            ]},
    ]);
    serde_json::from_value(doc).expect("document")
}

#[test]
fn a_sampled_text_is_drawn_without_the_templates_styled_runs() {
    // A run at the end of the template text, and samples shorter than it: the offsets do not fit
    // the sample, so the drawing carries no runs and stays a valid document.
    let mut doc = serde_json::to_value(super::pack_tests::document(false)).expect("value");
    doc["schemaVersion"] = json!(reyin_model::label::TEXT_RUNS_SCHEMA_VERSION);
    let styled = |id: &str| {
        json!({"type": "text", "id": id, "frame": frame(500, 500, 45000, 4000),
            "text": "Dear {{name}}", "runs": [{"start": 5, "len": 8, "weight": 700}]})
    };
    doc["elements"] = json!([
        styled("who"),
        {"type": "group", "id": "g", "frame": frame(500, 9000, 45000, 9000),
            "children": [styled("inner")]},
    ]);
    let template: LabelDocument = serde_json::from_value(doc).expect("document");
    assert!(template.validate().is_empty(), "{:?}", template.validate());
    let made = layout_drawable(&template, &[sampled("who", "Jo"), sampled("inner", "")]);
    let document = &made.label.document;
    assert!(document.validate().is_empty(), "{:?}", document.validate());
    let mut runs = Vec::new();
    fn collect(elements: &[Element], out: &mut Vec<usize>) {
        for element in elements {
            match element {
                Element::Text(t) => out.push(t.runs.len()),
                Element::Group(g) => collect(&g.children, out),
                _ => {}
            }
        }
    }
    collect(&document.elements, &mut runs);
    assert_eq!(runs, vec![0, 0]);
}

fn sampled(id: &str, text: &str) -> LayoutText {
    LayoutText {
        element_id: id.into(),
        text: text.into(),
        masked: false,
    }
}

#[test]
fn a_conditional_item_is_left_out_and_never_drawn_without_its_condition() {
    // The sample holds resolved printed text only: it says nothing of whether a shape, a code or a
    // group printed, so one with a condition is omitted rather than shown as if it had. A text that
    // has a sample did print, and what is not conditional is kept, groups opened.
    let template = conditional_document();
    let texts = [
        sampled("who", "Jane Example"),
        sampled("when-code", "Printed on a condition"),
        sampled("g-text", "Inside a conditional group"),
        sampled("p-text", "Inside a plain group"),
    ];
    let made = layout_drawable(&template, &texts);
    let mut all = Vec::new();
    flat_of(&made.label.document.elements, &mut all);
    let ids: Vec<&str> = all.iter().map(|e| e.common().id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "who",
            "when-code",
            "box-plain",
            "qr-plain",
            "qr-plain~word",
            "group-plain",
            "p-text",
            "p-rect",
            "p-qr",
            "p-qr~word",
        ],
        "a conditional rectangle, QR code, barcode and group are left out"
    );
    // Nothing that is drawn carries a condition: the drawing shows what it holds, not a rule.
    assert!(all.iter().all(|e| e.common().print_if.is_none()));
    // A conditional QR code and rectangle leave no outline and no word; a conditional group takes
    // its children and their sampled text with it.
    let json = serde_json::to_string(&made.label.document.elements).expect("json");
    for gone in [
        "box-if",
        "qr-if",
        "bar-if",
        "group-if",
        "g-rect",
        "p-rect-if",
        "p-qr-if",
        "Inside a conditional group",
    ] {
        assert!(!json.contains(gone), "{gone} in {json}");
    }
    // The text that has a sample is drawn with it, conditional or not.
    let mut found = Vec::new();
    texts_of(&made.label.document.elements, &mut found);
    for (id, text) in [
        ("who", "Jane Example"),
        ("when-code", "Printed on a condition"),
        ("p-text", "Inside a plain group"),
    ] {
        assert!(
            found.iter().any(|(i, t)| i == id && t == text),
            "{id}: {found:?}"
        );
    }
    // No unresolved placeholder is drawn either.
    assert!(!json.contains("{{"));
}

#[test]
fn a_conditional_item_is_left_out_whatever_the_sample_holds() {
    // No record is read and no condition is evaluated: the same template with no sample at all
    // gives the same omissions (a text without a sample is left out too).
    let template = conditional_document();
    let made = layout_drawable(&template, &[]);
    let mut all = Vec::new();
    flat_of(&made.label.document.elements, &mut all);
    let ids: Vec<&str> = all.iter().map(|e| e.common().id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "box-plain",
            "qr-plain",
            "qr-plain~word",
            "group-plain",
            "p-rect",
            "p-qr",
            "p-qr~word",
        ]
    );
}

#[test]
fn a_conditional_item_of_a_planned_entry_is_left_out_of_the_drawing() {
    // Through the host: the engine's own sample of a template with conditions.
    let p = pack("orders", "Order pack", "Shipping label", &["default"], true);
    let rig = rig_with(&super::pack_tests::plain(), &[p], 1, false);
    let mut document = rich_document();
    let qr = document
        .elements
        .iter_mut()
        .find(|element| element.common().id == "qr")
        .expect("fixture QR");
    qr.common_mut().print_if = Some("code".into());
    *rig.doc.borrow_mut() = document;

    let plan = rig.plan().plan;
    let listed = entries(&rig, plan);
    let first = listed
        .iter()
        .find(|entry| entry.state == EntryStateView::Ready && !entry.texts.is_empty())
        .expect("a sampled entry");
    let made = rig
        .api
        .packs
        .entry_drawable(plan, first.number)
        .expect("known")
        .expect("drawn");
    let ids: Vec<_> = made
        .label
        .document
        .elements
        .iter()
        .map(|e| e.common().id.as_str())
        .collect();
    assert!(ids.contains(&"who"));
    assert!(ids.contains(&"bar"));
    assert!(!ids.contains(&"qr") && !ids.contains(&"qr~word"));
    assert!(matches!(
        run(rig.api.entry_drawing(plan, first.number, 1)),
        Ok(DrawingAnswer::Drawn(_))
    ));
}

#[test]
fn a_key_pack_entry_is_drawn_without_a_symbol_or_a_key() {
    // The built-in key backup set, typed into the entry form: the private key is only asked for at
    // print time, and the symbols that would hold it are outlines.
    use reyin_editor_core::screens::pack::entry::EntryForm;
    let rig = rig_with(&plain(), &[], 1, false);
    let listed = run(rig.api.list_packs(0, PageRequest::plan_rows(100))).expect("packs");
    let key_pack = listed
        .items()
        .iter()
        .find(|p| p.entry_form)
        .expect("the key backup set")
        .pack;
    rig.bind_all_for(key_pack);
    let form = EntryForm::new("Backup", "Ed25519", "SHA256:abcdef", "ssh-ed25519 AAAAC3");
    let summary = run(rig.api.plan_entered(key_pack, form)).expect("plans");
    let plan = summary.plan;
    let listed = entries(&rig, plan);
    assert!(!listed.is_empty());
    let first = listed
        .iter()
        .find(|e| e.state == EntryStateView::Ready)
        .expect("a ready entry");
    let made = rig
        .api
        .packs
        .entry_drawable(plan, first.number)
        .expect("known")
        .expect("drawn or a reason");
    let mut kinds = Vec::new();
    kinds_of(&made.label.document.elements, &mut kinds);
    assert!(
        !kinds.contains(&"qr") && !kinds.contains(&"barcode") && !kinds.contains(&"matrix2d"),
        "{kinds:?}"
    );
    let picture = drawn(run(rig.api.entry_drawing(plan, first.number, 1)));
    assert!(picture.png.starts_with(b"\x89PNG"));
    // The document the renderer is given: the public key typed into the form is a symbol's data on
    // the real label, and in the drawing no outline or shape holds it.
    assert_only_sampled_text_holds(&made.label.document, "ssh-ed25519 AAAAC3");
    assert_only_sampled_text_holds(&made.label.document, "SHA256:abcdef");
    assert!(!made.label.contains_secrets);
}

#[test]
fn a_masked_text_the_engine_held_is_a_box_with_the_mask_in_the_drawing() {
    // The built-in key backup set, planned for real: its sample holds a masked text, and the
    // drawing of each of its entries shows the mask in a box, never a text element for it.
    let rig = super::pack_tests::key_rig();
    let summary = rig.plan();
    let listed = entries(&rig, summary.plan);
    let mut masked_seen = 0;
    for entry in listed.iter().filter(|e| e.state == EntryStateView::Ready) {
        let made = rig
            .api
            .packs
            .entry_drawable(summary.plan, entry.number)
            .expect("known")
            .expect("drawn");
        let mut texts = Vec::new();
        texts_of(&made.label.document.elements, &mut texts);
        for shown in entry.texts.iter().filter(|t| t.masked) {
            let id = shown.name.as_str();
            assert!(
                texts.iter().all(|(drawn_id, _)| drawn_id != id),
                "{id} is a box, not a text: {texts:?}"
            );
            let word = format!("{id}~word");
            assert!(
                texts
                    .iter()
                    .any(|(drawn_id, t)| *drawn_id == word && t == MASK),
                "{id} shows the mask: {texts:?}"
            );
            masked_seen += 1;
        }
        assert_only_sampled_text_holds(&made.label.document, "ssh-ed25519 AAAAC3Nza-public");
        assert!(!made.label.contains_secrets);
    }
    assert!(masked_seen > 0, "the key set's sample holds a masked text");
}

#[test]
fn entry_outside_the_sample_has_a_reason() {
    let (rig, plan) = planned(25);
    let listed = entries(&rig, plan);
    assert_eq!(listed.len(), 25);
    let sampled = listed.iter().filter(|e| !e.texts.is_empty()).count();
    assert_eq!(sampled, 20, "the engine samples the first 20 entries");
    let outside = listed.iter().find(|e| e.texts.is_empty()).expect("one");
    let answer = run(rig.api.entry_drawing(plan, outside.number, 1)).expect("answer");
    assert_eq!(answer, DrawingAnswer::Reason(DrawingReason::NoSample));
    assert_eq!(
        DrawingReason::NoSample.sentence(),
        "No sample of this label was made."
    );
    let inside = listed.iter().find(|e| !e.texts.is_empty()).expect("one");
    assert!(matches!(
        run(rig.api.entry_drawing(plan, inside.number, 2)),
        Ok(DrawingAnswer::Drawn(_))
    ));
}

#[test]
fn invalid_and_skipped_entries_have_no_drawing() {
    let data = csv(&[("Ana", "01000", "x"), ("Bo", "", "x")]);
    let mut p = pack(
        "orders",
        "Order pack",
        "Shipping label",
        &["default"],
        false,
    );
    p.data.on_invalid = reyin::data::pack::OnInvalid::SkipEntry;
    let rig = rig_with(&data, &[p], 1, false);
    *rig.doc.borrow_mut() = rich_document();
    let plan = rig.plan().plan;
    let mut all = entries(&rig, plan);
    all.extend(
        run(rig
            .api
            .pack_problem_entries(plan, 0, PageRequest::plan_rows(100)))
        .expect("problems")
        .items()
        .iter()
        .cloned(),
    );
    let bad = all
        .iter()
        .find(|e| e.state != EntryStateView::Ready)
        .expect("an entry with a problem");
    assert_eq!(
        run(rig.api.entry_drawing(plan, bad.number, 1)).expect("answer"),
        DrawingAnswer::Reason(DrawingReason::EntryNotPrinted)
    );
}

#[test]
fn an_unknown_entry_or_plan_is_not_found() {
    let (rig, plan) = planned(2);
    let error = run(rig.api.entry_drawing(plan, 9_999, 1)).expect_err("unknown entry");
    assert_eq!(error.kind, ApiErrorKind::NotFound);
    let other = PackPlanHandle::issue(plan.id() + 100);
    let error = run(rig.api.entry_drawing(other, 1, 2)).expect_err("unknown plan");
    assert_eq!(error.kind, ApiErrorKind::NotFound);
}

#[test]
fn only_the_selected_entry_is_drawn() {
    let (rig, plan) = planned(8);
    let numbers: Vec<u32> = entries(&rig, plan).iter().map(|e| e.number).collect();
    let host = rig.api.preview();
    let answers = run(async {
        tokio::join!(
            rig.api.entry_drawing(plan, numbers[0], 1),
            rig.api.entry_drawing(plan, numbers[1], 2),
            rig.api.entry_drawing(plan, numbers[2], 3),
            rig.api.entry_drawing(plan, numbers[3], 4),
            rig.api.entry_drawing(plan, numbers[4], 5),
        )
    });
    let all = [answers.0, answers.1, answers.2, answers.3, answers.4];
    assert!(
        all[..4]
            .iter()
            .all(|a| matches!(a, Ok(DrawingAnswer::Stale))),
        "{all:?}"
    );
    assert!(matches!(all[4], Ok(DrawingAnswer::Drawn(_))));
    assert_eq!(host.drawing.started.load(Ordering::SeqCst), 1);
}

#[test]
fn a_stale_entry_drawing_is_dropped() {
    let (rig, plan) = planned(4);
    let numbers: Vec<u32> = entries(&rig, plan).iter().map(|e| e.number).collect();
    rig.api
        .preview()
        .drawing
        .slow
        .set(Duration::from_millis(150));
    let (first, second) = run(async {
        tokio::join!(rig.api.entry_drawing(plan, numbers[0], 1), async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            rig.api.entry_drawing(plan, numbers[1], 2).await
        })
    });
    assert!(matches!(first, Ok(DrawingAnswer::Stale)), "{first:?}");
    assert!(matches!(second, Ok(DrawingAnswer::Drawn(_))), "{second:?}");
}

#[test]
fn the_drawing_is_kept_for_the_same_entry_and_dropped_on_release_and_leave() {
    use reyin_editor_core::screens::BatchApi;
    let (rig, plan) = planned(3);
    let first = entries(&rig, plan)[0].number;
    let host = rig.api.preview();
    let picture = drawn(run(rig.api.entry_drawing(plan, first, 1)));
    assert!(host.drawing.holds_a_drawing());
    // The same entry again asks the renderer nothing.
    let again = drawn(run(rig.api.entry_drawing(plan, first, 2)));
    assert_eq!(again, picture);
    assert_eq!(host.drawing.started.load(Ordering::SeqCst), 1);
    rig.api.release_pack_plan(plan);
    assert!(!host.drawing.holds_a_drawing(), "release");
    // Leaving drops it too.
    let (rig, plan) = planned(3);
    let first = entries(&rig, plan)[0].number;
    drawn(run(rig.api.entry_drawing(plan, first, 1)));
    assert!(rig.api.preview().drawing.holds_a_drawing());
    rig.api.release_engine();
    assert!(!rig.api.preview().drawing.holds_a_drawing(), "leave");
    let error = run(rig.api.entry_drawing(plan, first, 2)).expect_err("plan is gone");
    assert_eq!(error.kind, ApiErrorKind::NotFound);
}

#[test]
fn letting_go_of_a_batch_plan_does_not_drop_a_pack_drawing() {
    let (rig, plan) = planned(3);
    let first = entries(&rig, plan)[0].number;
    drawn(run(rig.api.entry_drawing(plan, first, 1)));
    let host = rig.api.preview();
    host.drawing.drop_batch();
    assert!(host.drawing.holds_a_drawing(), "the pack drawing stays");
    host.drawing.drop_pack();
    assert!(!host.drawing.holds_a_drawing());
}

#[test]
fn every_corpus_string_through_the_entry_drawing_is_inert() {
    let mut strings: Vec<String> = XSS_CORPUS.iter().map(|s| (*s).to_owned()).collect();
    strings.push(LONG_RUN.to_owned());
    for (i, hostile) in strings.iter().enumerate() {
        // The data layer refuses a NUL before any plan exists.
        if hostile.contains('\0') {
            continue;
        }
        let data = csv(&[(hostile.as_str(), "01000", "x")]);
        let p = pack(
            "orders",
            "Order pack",
            "Shipping label",
            &["default"],
            false,
        );
        let rig = rig_with(&data, &[p], 1, false);
        *rig.doc.borrow_mut() = rich_document();
        let Ok(summary) = run(rig
            .api
            .plan_pack(reyin_editor_core::screens::pack::PackRequest {
                pack: rig.pack,
                table: rig.table,
            }))
        else {
            // A string the data layer refuses never reaches a plan.
            continue;
        };
        let listed = entries(&rig, summary.plan);
        let Some(entry) = listed.first() else {
            continue;
        };
        let started = std::time::Instant::now();
        let answer = run(rig.api.entry_drawing(summary.plan, entry.number, 1));
        assert!(started.elapsed() < Duration::from_secs(11), "string {i}");
        match answer.expect("an answer") {
            DrawingAnswer::Drawn(picture) => {
                assert!(picture.png.len() <= 1024 * 1024);
                // The hostile text is data: it is a sampled text, and no outline, shape or
                // symbol of the document the renderer is given holds it.
                let made = rig
                    .api
                    .packs
                    .entry_drawable(summary.plan, entry.number)
                    .expect("known")
                    .expect("drawn");
                assert_only_sampled_text_holds(&made.label.document, hostile);
            }
            DrawingAnswer::Reason(reason) => {
                // A reason is one of the fixed sentences, never the renderer's text.
                assert!(DrawingReason::ALL.contains(&reason));
            }
            DrawingAnswer::Stale => panic!("one request is never stale"),
        }
    }
}

#[test]
fn an_entry_request_replaced_while_it_waited_for_the_turn_never_renders() {
    // One drawing is slow and holds the gate; two more arrive while it runs. The second is replaced
    // by the third before it gets the gate, so it must not render: two drawings, not three.
    let (rig, plan) = planned(4);
    let numbers: Vec<u32> = entries(&rig, plan).iter().map(|e| e.number).collect();
    let host = rig.api.preview();
    host.drawing.slow.set(Duration::from_millis(200));
    let (first, second, third) = run(async {
        tokio::join!(
            rig.api.entry_drawing(plan, numbers[0], 1),
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                rig.api.entry_drawing(plan, numbers[1], 2).await
            },
            async {
                tokio::time::sleep(Duration::from_millis(80)).await;
                rig.api.entry_drawing(plan, numbers[2], 3).await
            }
        )
    });
    assert!(matches!(first, Ok(DrawingAnswer::Stale)), "{first:?}");
    assert!(matches!(second, Ok(DrawingAnswer::Stale)), "{second:?}");
    assert!(matches!(third, Ok(DrawingAnswer::Drawn(_))), "{third:?}");
    assert_eq!(host.drawing.started.load(Ordering::SeqCst), 2);
}
