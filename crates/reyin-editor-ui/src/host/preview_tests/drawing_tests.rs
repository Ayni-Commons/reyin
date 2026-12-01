//! Tests of the drawing of the selected row in the host: the label the gate makes from
//! the plan's record, the masks, the hidden boxes, the caps, the newest-wins ticket and the corpus.
//! This file reads values on purpose (it plants canaries and looks for them), so the exposure gate's
//! scan does not cover it.

use super::*;
use crate::host::exposure::{Drawable, WIPED_LABELS};
use reyin_editor_core::screens::batch::preview_step::{
    DRAWING_MAX_DOTS, DRAWING_PNG_CAP, DRAWING_TEXT_CAP, DrawingAnswer, DrawingReason, MASK,
    RowDrawing,
};
use reyin_editor_core::screens::corpus::{LONG_RUN, REQUIRED_CLASSES, XSS_CORPUS, class_of};
use reyin_model::label::Element;
use std::sync::atomic::Ordering;

/// Variable positions of `variables()`: name 0, street 1, city 2, postcode 3, order 4, code 5.
const CODE: u32 = 5;
const ORDER: u32 = 4;
const CODE_COLUMN: u32 = 6;

fn frame(x: i32, y: i32, w: i32, h: i32) -> Value {
    json!({"x": x, "y": y, "w": w, "h": h})
}

/// The label of these tests: plain text, a masked text, an open QR code and barcode (they read
/// the order), and a secret QR code and 2D code (they read the code). The engine refuses a secret
/// in a barcode, so a barcode reads a secret only through a variable bound to its column.
fn drawing_document(extra: Vec<Value>) -> LabelDocument {
    let mut doc = serde_json::to_value(document(false)).expect("value");
    doc["media"]["size"] = json!({"width": 100_000, "length": 60_000});
    let mut elements = vec![
        json!({"type": "text", "id": "who", "frame": frame(500, 500, 45000, 4000),
            "text": "{{name}} {{postcode}}", "sizePt": 9, "weight": 400}),
        json!({"type": "text", "id": "pickup", "frame": frame(500, 5000, 45000, 4000),
            "text": "Code {{code}}", "sizePt": 9, "weight": 400}),
        json!({"type": "barcode", "id": "bar-open", "frame": frame(500, 10000, 45000, 6000),
            "symbology": "code128", "data": "{{order}}", "moduleUm": 200, "heightUm": 5000,
            "humanReadable": "none"}),
        json!({"type": "matrix2d", "id": "dm-secret", "frame": frame(500, 25000, 8000, 8000),
            "symbology": "datamatrix", "data": "{{code}}", "moduleUm": 250}),
        json!({"type": "qr", "id": "qr-open", "frame": frame(52000, 500, 22000, 22000),
            "payload": {"format": "url", "url": "https://e.test/{{order}}"}, "minModuleUm": 400}),
        json!({"type": "qr", "id": "qr-secret", "frame": frame(52000, 25000, 22000, 22000),
            "payload": {"format": "url", "url": "https://e.test/{{code}}"}, "minModuleUm": 400}),
    ];
    elements.extend(extra);
    doc["elements"] = Value::Array(elements);
    serde_json::from_value(doc).expect("document")
}

/// Seven rows; row 7 has no code (an empty secret cell).
fn csv() -> String {
    let mut s = small();
    s.push_str("Name 7,7 Sample Street,Anytown,07000,A-7,2,\n");
    s
}

fn secret_edits() -> [EditView; 1] {
    [EditView::Bind {
        variable: CODE as usize,
        column: CODE_COLUMN as usize,
    }]
}

fn rig_for(doc: LabelDocument, edits: &[EditView]) -> Rig {
    rig_with(&csv(), doc, true, edits, true)
}

fn drawable(rig: &Rig, row: u64) -> Result<Drawable, DrawingReason> {
    let held = rig.api.preview().held.borrow();
    let held = held.as_ref().expect("a plan is held");
    held.set.drawing_of(row, &held.document)
}

fn element_ids(label: &Drawable) -> Vec<String> {
    fn walk(els: &[Element], out: &mut Vec<String>) {
        for e in els {
            out.push(e.common().id.clone());
            if let Element::Group(g) = e {
                walk(&g.children, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(&label.label.document.elements, &mut out);
    out
}

fn json_of(label: &Drawable) -> String {
    serde_json::to_string(&label.label.document).expect("json")
}

fn kind_of(label: &Drawable, id: &str) -> Option<&'static str> {
    fn find(els: &[Element], id: &str) -> Option<&'static str> {
        for e in els {
            if e.common().id == id {
                return Some(match e {
                    Element::Text(_) => "text",
                    Element::Qr(_) => "qr",
                    Element::Barcode(_) => "barcode",
                    Element::Matrix2d(_) => "matrix2d",
                    Element::Rect(_) => "rect",
                    Element::Image(_) => "image",
                    _ => "other",
                });
            }
            if let Element::Group(g) = e
                && let Some(found) = find(&g.children, id)
            {
                return Some(found);
            }
        }
        None
    }
    find(&label.label.document.elements, id)
}

fn text_of(label: &Drawable, id: &str) -> Option<String> {
    label.label.text_of(id).map(str::to_owned)
}

fn ask(rig: &Rig, plan: PlanHandle, row: u64, no: u64) -> DrawingAnswer {
    run(rig.api.row_drawing(plan, row, no)).expect("an answer")
}

fn drawn(answer: DrawingAnswer) -> RowDrawing {
    match answer {
        DrawingAnswer::Drawn(d) => d,
        other => panic!("not drawn: {other:?}"),
    }
}

// ---- masks --------------------------------------------------------------------------------------------

#[test]
fn masked_text_is_drawn_as_the_mask() {
    let rig = rig_for(drawing_document(vec![]), &secret_edits());
    let s = rig.plan(1, None, None);
    assert!(s.secret_present);
    let label = drawable(&rig, 2).expect("row 2 is drawn");
    assert_eq!(
        text_of(&label, "pickup").as_deref(),
        Some(&*format!("Code {MASK}"))
    );
    assert_eq!(text_of(&label, "who").as_deref(), Some("Name 2 02000"));
    let all = json_of(&label).to_lowercase();
    assert!(
        !all.contains("canary"),
        "a secret value is in the label: {all}"
    );
}

#[test]
fn secret_qr_barcode_and_2d_are_drawn_as_hidden_boxes() {
    let rig = rig_for(drawing_document(vec![]), &secret_edits());
    rig.plan(1, None, None);
    let label = drawable(&rig, 3).expect("drawn");
    for id in ["qr-secret", "dm-secret"] {
        assert_eq!(kind_of(&label, id), Some("rect"), "{id} is a box");
        assert_eq!(
            text_of(&label, &format!("{id}~word")).as_deref(),
            Some("hidden"),
            "{id} says hidden"
        );
    }
    // A symbol that reads nothing masked stays a symbol.
    assert_eq!(kind_of(&label, "qr-open"), Some("qr"));
    assert_eq!(kind_of(&label, "bar-open"), Some("barcode"));
    assert!(label.hidden && !label.images);
    assert!(!json_of(&label).to_lowercase().contains("canary"));
}

#[test]
fn variable_reading_a_secret_column_is_masked_in_the_drawing() {
    // Order is a plain text variable that reads the column the secret reads: masked too, so the
    // open QR code and barcode that read it are boxes, and so is a text that shows it.
    let edits = [
        EditView::Bind {
            variable: CODE as usize,
            column: CODE_COLUMN as usize,
        },
        EditView::BindAsText {
            variable: ORDER as usize,
            column: CODE_COLUMN as usize,
        },
    ];
    // (The engine refuses a barcode that reads a secret's column, so there is none here.)
    let mut doc = serde_json::to_value(drawing_document(vec![
        json!({"type": "text", "id": "order-text",
        "frame": frame(500, 40000, 20000, 3000), "text": "{{order}}", "sizePt": 6, "weight": 400}),
    ]))
    .expect("value");
    doc["elements"]
        .as_array_mut()
        .expect("elements")
        .retain(|e| e["id"] != "bar-open");
    let doc: LabelDocument = serde_json::from_value(doc).expect("document");
    let rig = rig_for(doc, &edits);
    rig.plan(1, None, None);
    let label = drawable(&rig, 1).expect("drawn");
    assert_eq!(text_of(&label, "order-text").as_deref(), Some(MASK));
    for id in ["qr-open", "qr-secret", "dm-secret"] {
        assert_eq!(kind_of(&label, id), Some("rect"), "{id}");
    }
    assert!(!json_of(&label).to_lowercase().contains("canary"));
}

#[test]
fn print_if_on_a_masked_variable_uses_the_mask() {
    // Row 7 has an empty code: with the real value the element would not print; the mask is
    // never empty, so it does, whatever the cell says (one bit of a secret is not drawn).
    let extra = vec![json!({"type": "text", "id": "when-code", "printIf": "code",
        "frame": frame(500, 40000, 20000, 3000), "text": "has code", "sizePt": 6, "weight": 400})];
    let rig = rig_for(drawing_document(extra), &secret_edits());
    rig.plan(1, None, None);
    for row in [1, 7] {
        let label = drawable(&rig, row).expect("drawn");
        assert_eq!(
            text_of(&label, "when-code").as_deref(),
            Some("has code"),
            "row {row}"
        );
    }
}

#[test]
fn the_resolved_label_given_to_the_renderer_holds_no_secret_value() {
    let rig = rig_for(drawing_document(vec![]), &secret_edits());
    rig.plan(1, None, None);
    for row in 1..=7 {
        let Ok(label) = drawable(&rig, row) else {
            continue;
        };
        let all = json_of(&label);
        // The secret, and any 8-character piece of it.
        for n in 1..=7 {
            let secret = format!("CANARY-code-{n}");
            assert!(!all.contains(&secret), "row {row}: {secret}");
            for piece in secret.as_bytes().windows(8) {
                let piece = std::str::from_utf8(piece).expect("ascii");
                assert!(
                    !all.contains(piece),
                    "row {row}: a piece of {secret}: {piece}"
                );
            }
        }
        // The debug form of the label redacts, the same either way.
        assert!(
            !format!("{:?}", label.label)
                .to_lowercase()
                .contains("canary")
        );
    }
}

#[test]
fn the_drawing_does_not_depend_on_a_masked_value() {
    // Rows 1 and 2 differ in their secret and in nothing else the drawing shows once the name
    // and postcode are the same: the pictures are the same bytes.
    let csv = "Name,Street,City,Postcode,Order,Qty,Code\n\
        Same,1 Street,Town,00001,A-1,1,CANARY-one\n\
        Same,1 Street,Town,00001,A-1,1,CANARY-two-longer-secret\n";
    let rig = rig_with(csv, drawing_document(vec![]), true, &secret_edits(), true);
    let s = rig.plan(1, None, None);
    let a = drawn(ask(&rig, s.handle, 1, 1));
    let b = drawn(ask(&rig, s.handle, 2, 2));
    assert_eq!(a.png, b.png, "the secret changed the picture");
    assert!(a.hidden_symbols);
}

#[test]
fn no_symbol_is_drawn_for_a_masked_value() {
    // The picture of a row whose symbols all read the secret has no symbol: its elements are
    // boxes, so no code can be scanned out of it (the layout holds no QR to check).
    let doc = {
        let mut d = serde_json::to_value(document(false)).expect("value");
        d["elements"] = json!([
            {"type": "qr", "id": "q", "frame": frame(500, 500, 22000, 22000),
             "payload": {"format": "url", "url": "https://e.test/{{code}}"}, "minModuleUm": 400},
            {"type": "matrix2d", "id": "b", "frame": frame(30000, 500, 8000, 8000),
             "symbology": "datamatrix", "data": "{{code}}", "moduleUm": 250},
        ]);
        serde_json::from_value::<LabelDocument>(d).expect("document")
    };
    let rig = rig_for(doc, &secret_edits());
    let s = rig.plan(1, None, None);
    let label = drawable(&rig, 1).expect("drawn");
    assert!(
        !element_ids(&label).is_empty()
            && ["q", "b"]
                .iter()
                .all(|id| kind_of(&label, id) == Some("rect"))
    );
    let d = drawn(ask(&rig, s.handle, 1, 1));
    assert!(d.hidden_symbols && !d.png.is_empty());
}

#[test]
fn after_the_mapping_changes_no_drawing_is_answered() {
    let rig = rig_for(drawing_document(vec![]), &[]);
    let s = rig.plan(1, None, None);
    drawn(ask(&rig, s.handle, 1, 1));
    run(rig.api.edit_mapping(&secret_edits())).expect("edit");
    let error = run(rig.api.row_drawing(s.handle, 1, 2)).expect_err("stale plan");
    assert_eq!(error.kind, ApiErrorKind::NotFound);
    assert!(!rig.api.preview().drawing.holds_a_drawing());
}

#[test]
fn the_label_is_wiped_when_it_is_dropped() {
    let rig = rig_for(drawing_document(vec![]), &secret_edits());
    rig.plan(1, None, None);
    let before = WIPED_LABELS.load(Ordering::SeqCst);
    let label = drawable(&rig, 1).expect("drawn");
    drop(label);
    assert!(WIPED_LABELS.load(Ordering::SeqCst) > before);
    // The wipe clears texts, symbol data and table cells.
    let mut doc = drawing_document(vec![]);
    crate::host::exposure::wipe_document(&mut doc);
    let all = serde_json::to_string(&doc).expect("json");
    assert!(!all.contains("{{name}}") && !all.contains("{{order}}"));
}

// ---- the same values as the table ---------------------------------------------------------------------

fn text_per_variable() -> LabelDocument {
    let mut elements = Vec::new();
    for (i, key) in ["name", "street", "city", "postcode", "order"]
        .iter()
        .enumerate()
    {
        elements.push(json!({"type": "text", "id": format!("v-{key}"),
            "frame": frame(500, 500 + 4000 * i as i32, 40000, 3500),
            "text": format!("{{{{{key}}}}}"), "sizePt": 8, "weight": 400}));
    }
    elements.push(json!({"type": "text", "id": "v-code",
        "frame": frame(500, 22000, 40000, 3500), "text": "{{code}}", "sizePt": 8, "weight": 400}));
    let mut doc = serde_json::to_value(document(false)).expect("value");
    doc["elements"] = Value::Array(elements);
    serde_json::from_value(doc).expect("document")
}

#[test]
fn the_drawing_uses_the_values_of_the_table() {
    let mut csv = String::from("Name,Street,City,Postcode,Order,Qty,Code\n");
    for n in 1..=30 {
        csv.push_str(&format!(
            "Name {n},{n} Sample Street,City {n},{n:05},A-{n},1,CANARY-code-{n}\n"
        ));
    }
    let rig = rig_with(&csv, text_per_variable(), true, &secret_edits(), true);
    let s = rig.plan(1, None, None);
    for row in 1..=30u64 {
        let detail = run(rig.api.row_detail(s.handle, row)).expect("detail");
        let label = drawable(&rig, row).expect("drawn");
        for (id, key) in [
            ("v-name", "Name"),
            ("v-street", "Street"),
            ("v-city", "City"),
            ("v-postcode", "Postcode"),
            ("v-order", "Order"),
            ("v-code", "Pickup code"),
        ] {
            let table = detail
                .texts
                .iter()
                .find(|t| t.name.as_str() == key)
                .expect(key);
            let drawn = text_of(&label, id).expect(id);
            assert_eq!(drawn, table.value.as_str(), "row {row} {key}");
            assert_eq!(
                drawn == MASK,
                table.masked,
                "row {row} {key}: mask flags differ"
            );
        }
    }
}

#[test]
fn drawing_and_table_read_the_same_record_after_a_range_or_copies_change() {
    let rig = rig_for(text_per_variable(), &secret_edits());
    // A range that leaves rows out: the rows left out have no drawing, the others the table's text.
    let s = rig.plan(2, Some(2), Some(5));
    assert!(matches!(
        ask(&rig, s.handle, 1, 1),
        DrawingAnswer::Reason(DrawingReason::NotPrinted)
    ));
    let detail = run(rig.api.row_detail(s.handle, 3)).expect("detail");
    let label = drawable(&rig, 3).expect("drawn");
    assert_eq!(
        text_of(&label, "v-name").as_deref(),
        Some(detail.texts[0].value.as_str())
    );
    // Other copies: the same row, the same drawing.
    let again = rig.plan(5, Some(2), Some(5));
    let detail = run(rig.api.row_detail(again.handle, 3)).expect("detail");
    let label = drawable(&rig, 3).expect("drawn");
    assert_eq!(
        text_of(&label, "v-name").as_deref(),
        Some(detail.texts[0].value.as_str())
    );
}

// ---- states, caps and the ticket ----------------------------------------------------------------------

#[test]
fn invalid_and_skipped_rows_have_no_drawing() {
    let rig = rig_for(drawing_document(vec![]), &secret_edits());
    let s = rig.plan(1, Some(2), Some(6));
    // Row 1 is left out by the range, row 4 has no postcode.
    for row in [1, 4, 7] {
        assert!(
            matches!(
                ask(&rig, s.handle, row, row),
                DrawingAnswer::Reason(DrawingReason::NotPrinted)
            ),
            "row {row}"
        );
    }
    let d = drawn(ask(&rig, s.handle, 2, 10));
    assert!(d.width_px > 0 && d.height_px > 0 && d.dpi > 0 && !d.png.is_empty());
    assert!(d.png.len() <= DRAWING_PNG_CAP);
    assert!(u64::from(d.width_px) * u64::from(d.height_px) <= DRAWING_MAX_DOTS);
}

#[test]
fn blocked_printer_row_with_a_record_is_drawn_with_not_checked_yet() {
    let rig = rig_with(
        &csv(),
        drawing_document(vec![]),
        false,
        &secret_edits(),
        true,
    );
    let s = rig.plan(1, None, None);
    assert!(!s.checked);
    let row = run(rig.api.row_detail(s.handle, 2)).expect("detail");
    assert_eq!(row.state, RowState::Unchecked);
    drawn(ask(&rig, s.handle, 2, 1));
}

/// A label for the tests that call the drawing without a plan: resolved as the gate would.
fn resolved(doc: LabelDocument) -> Drawable {
    Drawable {
        label: reyin::templates::ResolvedLabel {
            document: doc,
            contains_secrets: false,
        },
        images: false,
        hidden: false,
    }
}

fn drawn_at_once(rig: &Rig, drawable: Drawable) -> Result<RowDrawing, DrawingReason> {
    run(rig.api.preview().drawing.draw(drawable, &|| true)).expect("not stale")
}

#[test]
fn image_elements_do_not_fail_the_drawing() {
    // A plan cannot hold a picture without an asset, so the replacement is tried on a label made by
    // hand: the picture and a QR centre logo go, the box and the word stay, and the renderer (which
    // would fail with "missing asset" on either) draws it.
    let mut doc = serde_json::to_value(drawing_document(vec![
        json!({"type": "image", "id": "pic", "frame": frame(500, 40000, 6000, 6000),
            "source": format!("sha256:{}", "0".repeat(64))}),
    ]))
    .expect("value");
    for e in doc["elements"].as_array_mut().expect("elements") {
        if e["id"] == "qr-open" {
            e["logo"] = json!(format!("sha256:{}", "1".repeat(64)));
        }
    }
    let mut doc: LabelDocument = serde_json::from_value(doc).expect("document");
    let rig = rig_for(drawing_document(vec![]), &[]);
    let (images, hidden) = crate::host::exposure::redraw_for_test(&mut doc.clone(), &[]);
    assert!(images && !hidden);
    let (_, _) = crate::host::exposure::redraw_for_test(&mut doc, &[]);
    let label = resolved(doc);
    assert_eq!(kind_of(&label, "pic"), Some("rect"));
    assert_eq!(text_of(&label, "pic~word").as_deref(), Some("image"));
    let drawing = drawn_at_once(&rig, label).expect("the label is drawn");
    assert!(!drawing.png.is_empty());
}

#[test]
fn a_hidden_barcode_is_a_box_too() {
    let mut doc = drawing_document(vec![]);
    let (_, hidden) = crate::host::exposure::redraw_for_test(&mut doc, &["bar-open", "dm-secret"]);
    assert!(hidden);
    let label = resolved(doc);
    for id in ["bar-open", "dm-secret"] {
        assert_eq!(kind_of(&label, id), Some("rect"), "{id}");
        assert_eq!(
            text_of(&label, &format!("{id}~word")).as_deref(),
            Some("hidden")
        );
    }
    assert_eq!(kind_of(&label, "qr-open"), Some("qr"));
}

#[test]
fn over_cap_page_gives_the_reason() {
    // A label of 100 by 700 mm is 800 by 5,600 dots: above 4,000,000. The printer would refuse such
    // a length, so the label is made by hand.
    let mut doc = serde_json::to_value(drawing_document(vec![])).expect("value");
    doc["media"]["size"] = json!({"width": 100_000, "length": 700_000});
    let doc: LabelDocument = serde_json::from_value(doc).expect("document");
    let rig = rig_for(drawing_document(vec![]), &[]);
    let answer = drawn_at_once(&rig, resolved(doc));
    assert_eq!(answer.expect_err("too large"), DrawingReason::TooLarge);
}

#[test]
fn long_text_is_cut_at_the_cap_before_the_renderer() {
    let long = serde_json::Value::String("x".repeat(DRAWING_TEXT_CAP + 500));
    let cut = crate::host::exposure::cut_for_test(&long);
    assert_eq!(
        cut.as_str().expect("string").chars().count(),
        DRAWING_TEXT_CAP
    );
}

#[test]
fn renderer_error_gives_the_fixed_sentence_never_its_text() {
    // A barcode whose data its symbology cannot hold fails in the renderer (the engine would have
    // refused the row first, so the label is made by hand): the answer is the fixed reason.
    let mut doc = serde_json::to_value(drawing_document(vec![])).expect("value");
    doc["elements"] = json!([{"type": "barcode", "id": "bad", "frame": frame(500, 500, 40000, 5000),
        "symbology": "ean13", "data": "not digits", "moduleUm": 254, "heightUm": 4000,
        "humanReadable": "none"}]);
    let doc: LabelDocument = serde_json::from_value(doc).expect("document");
    let rig = rig_for(drawing_document(vec![]), &[]);
    let answer = drawn_at_once(&rig, resolved(doc));
    assert_eq!(answer, Err(DrawingReason::CouldNotDraw));
    assert_eq!(
        DrawingReason::CouldNotDraw.sentence(),
        "This label could not be drawn here. The checks above are what count."
    );
    assert!(!format!("{answer:?}").to_lowercase().contains("ean"));
}

#[test]
fn only_the_selected_row_is_drawn() {
    let rig = rig_for(drawing_document(vec![]), &secret_edits());
    let s = rig.plan(1, None, None);
    let host = rig.api.preview();
    let answers = run(async {
        futures_join5(
            rig.api.row_drawing(s.handle, 1, 1),
            rig.api.row_drawing(s.handle, 2, 2),
            rig.api.row_drawing(s.handle, 3, 3),
            rig.api.row_drawing(s.handle, 5, 4),
            rig.api.row_drawing(s.handle, 6, 5),
        )
        .await
    });
    let drawn: Vec<bool> = answers
        .iter()
        .map(|a| matches!(a, Ok(DrawingAnswer::Drawn(_))))
        .collect();
    assert_eq!(
        drawn,
        [false, false, false, false, true],
        "only the newest draws"
    );
    assert!(
        answers[..4]
            .iter()
            .all(|a| matches!(a, Ok(DrawingAnswer::Stale)))
    );
    assert_eq!(
        host.drawing.started.load(Ordering::SeqCst),
        1,
        "one render, not five"
    );
}

/// Five futures polled in turn on one thread (no extra crate).
async fn futures_join5<A, B, C, D, E>(a: A, b: B, c: C, d: D, e: E) -> [A::Output; 5]
where
    A: Future,
    B: Future<Output = A::Output>,
    C: Future<Output = A::Output>,
    D: Future<Output = A::Output>,
    E: Future<Output = A::Output>,
{
    let (a, b, c, d, e) = tokio::join!(a, b, c, d, e);
    [a, b, c, d, e]
}

#[test]
fn stale_drawing_is_dropped() {
    let rig = rig_for(drawing_document(vec![]), &secret_edits());
    let s = rig.plan(1, None, None);
    rig.api
        .preview()
        .drawing
        .slow
        .set(Duration::from_millis(150));
    let (first, second) = run(async {
        tokio::join!(rig.api.row_drawing(s.handle, 1, 1), async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            rig.api.row_drawing(s.handle, 2, 2).await
        })
    });
    assert!(matches!(first, Ok(DrawingAnswer::Stale)), "{first:?}");
    assert!(matches!(second, Ok(DrawingAnswer::Drawn(_))), "{second:?}");
}

#[test]
fn a_request_replaced_while_it_waited_for_the_turn_never_renders() {
    // One drawing is slow and holds the gate; two more arrive while it runs. The second is replaced
    // by the third before it gets the gate, so it must not render: two drawings, not three.
    let rig = rig_for(drawing_document(vec![]), &secret_edits());
    let s = rig.plan(1, None, None);
    let host = rig.api.preview();
    host.drawing.slow.set(Duration::from_millis(200));
    let (first, second, third) = run(async {
        tokio::join!(
            rig.api.row_drawing(s.handle, 1, 1),
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                rig.api.row_drawing(s.handle, 2, 2).await
            },
            async {
                tokio::time::sleep(Duration::from_millis(80)).await;
                rig.api.row_drawing(s.handle, 3, 3).await
            }
        )
    });
    assert!(matches!(first, Ok(DrawingAnswer::Stale)), "{first:?}");
    assert!(matches!(second, Ok(DrawingAnswer::Stale)), "{second:?}");
    assert!(matches!(third, Ok(DrawingAnswer::Drawn(_))), "{third:?}");
    assert_eq!(host.drawing.started.load(Ordering::SeqCst), 2);
}

#[test]
fn a_hanging_label_costs_at_most_one_extra_thread() {
    let rig = rig_for(drawing_document(vec![]), &[]);
    let host = rig.api.preview();
    host.drawing.slow.set(Duration::from_millis(600));
    host.drawing.limit.set(Duration::from_millis(60));
    let answers = run(async {
        let mut out = Vec::new();
        for _ in 0..12 {
            out.push(
                host.drawing
                    .draw(resolved(drawing_document(vec![])), &|| true)
                    .await,
            );
        }
        // The hanging thread ends; the next request may start one.
        tokio::time::sleep(Duration::from_millis(700)).await;
        host.drawing.slow.set(Duration::ZERO);
        // The short limit only made the first drawing time out; a loaded machine must not fail the last.
        host.drawing.limit.set(Duration::from_secs(10));
        out.push(
            host.drawing
                .draw(resolved(drawing_document(vec![])), &|| true)
                .await,
        );
        out
    });
    assert_eq!(answers[0], Some(Err(DrawingReason::CouldNotDraw)));
    assert!(
        answers[1..12]
            .iter()
            .all(|a| *a == Some(Err(DrawingReason::Busy))),
        "{answers:?}"
    );
    assert_eq!(
        host.drawing.started.load(Ordering::SeqCst),
        2,
        "one hanging thread, one new after it ended"
    );
    assert!(matches!(answers[12], Some(Ok(_))), "{:?}", answers[12]);
}

#[test]
fn a_typed_use_of_a_masked_value_draws_the_mask_box_not_a_failed_drawing() {
    // The order variable reads the column the secret reads, so it is masked. A number format on it
    // cannot read the mask text: only that element becomes a box that shows the mask, and the rest
    // of the label is drawn.
    let extra = vec![
        json!({"type": "text", "id": "typed", "frame": frame(500, 40000, 20000, 3000),
            "text": "{{number order \"0.00\"}}", "sizePt": 6, "weight": 400}),
        json!({"type": "text", "id": "plain", "frame": frame(25000, 40000, 20000, 3000),
            "text": "{{name}}", "sizePt": 6, "weight": 400}),
    ];
    let edits = [
        EditView::Bind {
            variable: CODE as usize,
            column: 7,
        },
        EditView::BindAsText {
            variable: ORDER as usize,
            column: 7,
        },
    ];
    let mut data = format!("{HEADER},Num\n");
    for n in 1..=3 {
        data.push_str(&format!(
            "Name {n},{n} Sample Street,Anytown,0{n}000,A-{n},2,CANARY-code-{n},4{n}\n"
        ));
    }
    // (The engine refuses a barcode that reads a secret's column, so there is none here.)
    let mut doc = serde_json::to_value(drawing_document(extra)).expect("value");
    doc["elements"]
        .as_array_mut()
        .expect("elements")
        .retain(|e| e["id"] != "bar-open");
    let doc: LabelDocument = serde_json::from_value(doc).expect("document");
    let rig = rig_with(&data, doc, true, &edits, true);
    let s = rig.plan(1, None, None);
    let label = drawable(&rig, 1).expect("the label is made");
    assert_eq!(kind_of(&label, "typed"), Some("rect"));
    assert_eq!(text_of(&label, "typed~word").as_deref(), Some(MASK));
    assert_eq!(text_of(&label, "plain").as_deref(), Some("Name 1"));
    assert!(!json_of(&label).contains("41"), "no value of the column");
    drawn(ask(&rig, s.handle, 1, 1));
}

#[test]
fn a_drawing_is_not_kept_after_release_leave_shutdown_or_epoch() {
    let rig = rig_for(drawing_document(vec![]), &secret_edits());
    let host = rig.api.preview();
    let s = rig.plan(1, None, None);
    drawn(ask(&rig, s.handle, 1, 1));
    assert!(host.drawing.holds_a_drawing());
    // Asking for the same row again is answered from the one kept, with no new render.
    let started = host.drawing.started.load(Ordering::SeqCst);
    drawn(ask(&rig, s.handle, 1, 2));
    assert_eq!(host.drawing.started.load(Ordering::SeqCst), started);
    rig.api.release_plan(s.handle);
    assert!(!host.drawing.holds_a_drawing(), "release");
    let s = rig.plan(1, None, None);
    drawn(ask(&rig, s.handle, 1, 1));
    host.leave();
    assert!(!host.drawing.holds_a_drawing(), "leave");
    let s = rig.plan(1, None, None);
    drawn(ask(&rig, s.handle, 1, 1));
    host.shutdown();
    assert!(!host.drawing.holds_a_drawing(), "shutdown");
}

#[test]
fn drawing_adds_no_fit_or_shrink_word() {
    use reyin_editor_core::screens::batch::preview_step::{
        DRAWING_HIDDEN_NOTE, DRAWING_IMAGES_NOTE, DRAWING_NOTE,
    };
    let mut words: Vec<&str> = DrawingReason::ALL.iter().map(|r| r.sentence()).collect();
    words.extend([DRAWING_NOTE, DRAWING_HIDDEN_NOTE, DRAWING_IMAGES_NOTE]);
    for word in words {
        let lower = word.to_lowercase();
        assert!(
            !lower.contains("fit") && !lower.contains("shrink") && !lower.contains("ok"),
            "{word}"
        );
    }
}

// ---- the corpus ---------------------------------------------------------------------------------------

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

#[test]
fn drawing_corpus_covers_every_class() {
    let seen: std::collections::HashSet<&str> =
        XSS_CORPUS.iter().filter_map(|s| class_of(s)).collect();
    for class in REQUIRED_CLASSES {
        assert!(seen.contains(class), "the corpus has no {class}");
    }
    assert!(XSS_CORPUS.contains(&LONG_RUN));
}

#[test]
fn every_corpus_string_through_the_drawing_is_inert() {
    // Each string is a text value (Name), a QR and barcode value (Order) and a masked value (Code,
    // with the secret edit). The file is read by the data layer, which refuses some of them (a row
    // is then invalid and has no drawing); every row the drawing is asked for answers within the caps.
    let mut csv = String::from("Name,Street,City,Postcode,Order,Qty,Code\n");
    let mut count = 0;
    // A NUL byte is refused when the file is read (E-NUL), so no row of it can reach a drawing.
    for hostile in XSS_CORPUS
        .iter()
        .chain(std::iter::once(&LONG_RUN))
        .filter(|h| !h.contains('\0'))
    {
        let h = quoted(hostile);
        csv.push_str(&format!("{h},1 Street,Town,00001,A-1,1,CANARY-a\n"));
        csv.push_str(&format!("Name,1 Street,Town,00001,{h},1,CANARY-b\n"));
        csv.push_str(&format!("Name,1 Street,Town,00001,A-1,1,{h}\n"));
        count += 3;
    }
    let rig = rig_with(&csv, drawing_document(vec![]), true, &secret_edits(), true);
    let s = rig.plan(1, None, None);
    let mut drawn_rows = 0;
    let started = Instant::now();
    for row in 1..=count as u64 {
        let answer = ask(&rig, s.handle, row, row);
        let text = format!("{answer:?}");
        match answer {
            DrawingAnswer::Drawn(d) => {
                drawn_rows += 1;
                assert!(d.png.len() <= DRAWING_PNG_CAP, "row {row}");
                assert!(u64::from(d.width_px) * u64::from(d.height_px) <= DRAWING_MAX_DOTS);
                assert_eq!(&d.png[1..4], b"PNG");
            }
            DrawingAnswer::Reason(_) | DrawingAnswer::Stale => {}
        }
        // The answer holds sizes and a reason, never text.
        for hostile in XSS_CORPUS.iter().filter(|h| h.chars().count() >= 6) {
            assert!(
                !text.contains(hostile),
                "row {row}: the answer holds a corpus string"
            );
        }
    }
    assert!(drawn_rows >= 10, "only {drawn_rows} rows were drawn");
    assert!(
        started.elapsed() < Duration::from_secs(120),
        "{:?}",
        started.elapsed()
    );
    // A secret value is never in what the page is given.
    assert!(!format!("{s:?}").to_lowercase().contains("canary"));
}

#[test]
fn the_page_shows_only_fixed_text_for_a_drawing() {
    // The alt text and the note are constants: a detector for a drawing that echoes a value into the
    // alt text finds the planted one and passes the real one (the screen test renders the real one).
    fn alts(html: &str) -> Vec<String> {
        html.split("alt=\"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next().map(str::to_owned))
            .collect()
    }
    let fixed = "Drawing of the selected label";
    let good = format!("<img alt=\"{fixed}\" src=\"data:image/png;base64,AAAA\">");
    let planted = format!(
        "<img alt=\"{}\" src=\"data:image/png;base64,AAAA\">",
        XSS_CORPUS[0]
    );
    assert!(alts(&good).iter().all(|a| a == fixed));
    assert!(
        !alts(&planted).iter().all(|a| a == fixed),
        "the planted echo was not found"
    );
}

// ---- the pinned pictures ------------------------------------------------------------------------------

/// The 1-bit pixels of a PNG: size and one byte per dot.
fn pixels_of(png: &[u8]) -> (u32, u32, Vec<u8>) {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .expect("a PNG")
        .to_luma8();
    (image.width(), image.height(), image.into_raw())
}

/// Compare a drawing with the pinned picture, dot by dot (not byte by byte: the encoder may change).
/// `REYIN_BLESS=1` writes the picture.
fn pinned(name: &str, png: &[u8]) {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/drawings")
        .join(format!("{name}.png"));
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().expect("dir")).expect("create dir");
        std::fs::write(&path, png).expect("write the picture");
        return;
    }
    let want = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("missing picture {name}: {e}; run with REYIN_BLESS=1"));
    let (w, h, got) = pixels_of(png);
    let (ww, wh, want) = pixels_of(&want);
    assert_eq!((w, h), (ww, wh), "picture {name}: the size changed");
    let different = got.iter().zip(&want).filter(|(a, b)| a != b).count();
    assert_eq!(different, 0, "picture {name}: {different} dots changed");
}

/// A label with only the elements named, from the test label.
fn only(ids: &[&str]) -> LabelDocument {
    let mut doc = serde_json::to_value(drawing_document(vec![])).expect("value");
    doc["elements"]
        .as_array_mut()
        .expect("elements")
        .retain(|e| ids.iter().any(|id| e["id"] == *id));
    serde_json::from_value(doc).expect("document")
}

#[test]
fn golden_row_drawings() {
    let cases = [
        ("drawing-plain-text", only(&["who"]), false),
        (
            "drawing-text-qr-barcode",
            only(&["who", "bar-open", "qr-open"]),
            false,
        ),
        (
            "drawing-masked-text-and-qr",
            only(&["who", "pickup", "qr-secret"]),
            true,
        ),
    ];
    for (name, doc, secret) in cases {
        let edits = if secret {
            secret_edits().to_vec()
        } else {
            Vec::new()
        };
        let rig = rig_for(doc, &edits);
        let s = rig.plan(1, None, None);
        let drawing = drawn(ask(&rig, s.handle, 2, 1));
        pinned(name, &drawing.png);
        assert_eq!(drawing.hidden_symbols, secret, "{name}");
    }
}
