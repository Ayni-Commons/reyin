//! A saved label keeps the values typed in the editor (`editorValues`, revision 5), and
//! nothing else changes: secrets never reach the file, a label without values writes the
//! same bytes as before, and the model ignores the key, so every other reader prints the
//! same.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use reyin_editor_core::store::{
    MAX_FILE_BYTES, NotKeptReason, StoreError, label_file_json, label_to_json, open_label_file,
    storable_values,
};
use reyin_editor_core::{DataRecord, DateClock, Editor};
use reyin_model::label::{EDITOR_VALUES_SCHEMA_VERSION, LabelDocument};
use serde_json::{Value, json};

fn product_price() -> (LabelDocument, DataRecord) {
    let doc = reyin_templates::builtin::get("builtin:product-price").expect("built-in template");
    let sample = reyin_templates::builtin::sample("builtin:product-price").expect("its sample");
    (doc, sample)
}

/// An editor at a fixed clock, so dates resolve the same in every run.
fn editor(doc: LabelDocument, values: DataRecord) -> Editor {
    let clock = DateClock::utc(time::macros::datetime!(2026-12-01 10:00 UTC));
    Editor::with_values(doc, values).with_date_clock(clock)
}

fn record(value: Value) -> DataRecord {
    value.as_object().expect("an object").clone()
}

fn schema_version(text: &str) -> u64 {
    serde_json::from_str::<Value>(text).expect("JSON")["schemaVersion"]
        .as_u64()
        .expect("a number")
}

/// A document with one variable of each kind, as a person would type them.
fn every_kind() -> LabelDocument {
    serde_json::from_value(json!({
        "schemaVersion": 1,
        "id": "01J8PK2R0V0A1B2C3D4E5FGH6J",
        "name": "kinds",
        "media": {"size": {"width": 50000, "length": 30000}, "kind": "die-cut", "dpi": "use-printer"},
        "variables": [
            {"key": "title", "kind": {"type": "text", "maxLen": 8}, "label": "Title"},
            {"key": "notes", "kind": {"type": "multiline"}, "label": "Notes"},
            {"key": "price", "kind": {"type": "number"}, "label": "Price"},
            {"key": "size", "kind": {"type": "choice", "options": ["S", "M"]}, "label": "Size"},
            {"key": "promo", "kind": {"type": "boolean"}, "label": "Promo"},
            {"key": "made", "kind": {"type": "date"}, "label": "Made"},
            {"key": "best", "kind": {"type": "date", "rule": "today+3d"}, "label": "Best before"},
            {"key": "code", "kind": {"type": "secret"}, "label": "Code"},
            {"key": "serial", "kind": {"type": "counter", "start": 1, "step": 1}, "label": "Serial"},
            {"key": "wifi", "kind": {"type": "qr"}, "label": "Wi-Fi"},
            {"key": "logo", "kind": {"type": "image"}, "label": "Logo"}
        ],
        "meta": {"created": "2026-01-01T00:00:00Z", "modified": "2026-01-01T00:00:00Z"}
    }))
    .expect("document")
}

fn typed() -> DataRecord {
    record(json!({
        "title": "Tea", "notes": "two\nlines", "price": 8.99, "size": "M", "promo": true,
        "made": "2026-11-01", "best": "2027-01-31", "code": "hunter2-secret",
        "serial": "7", "wifi": "WIFI:S:home;T:WPA;P:pass-in-qr;;",
        "logo": "sha256:0000000000000000000000000000000000000000000000000000000000000000"
    }))
}

#[test]
fn a_label_saved_with_values_opens_with_the_same_values_and_picture() {
    let (doc, sample) = product_price();
    let before = editor(doc.clone(), sample.clone());
    let text = label_file_json(before.document(), before.variables()).expect("saves");
    assert_eq!(
        schema_version(&text),
        u64::from(EDITOR_VALUES_SCHEMA_VERSION)
    );
    let (opened, values) = open_label_file(&text).expect("opens");
    assert_eq!(values, sample, "the typed values come back");
    assert_eq!(
        opened, doc,
        "the document comes back as it was, revision 1 included"
    );
    let after = editor(opened, values);
    assert_eq!(
        after.resolve(&DataRecord::new()).expect("draws"),
        before.resolve(&DataRecord::new()).expect("draws"),
        "the same picture"
    );
}

#[test]
fn clearing_the_values_writes_the_original_file_again() {
    let (doc, sample) = product_price();
    let original = label_to_json(&doc);
    let with_values = label_file_json(&doc, &sample).expect("saves");
    let (opened, _) = open_label_file(&with_values).expect("opens");
    let cleared = label_file_json(&opened, &DataRecord::new()).expect("saves");
    assert_eq!(schema_version(&cleared), 1);
    assert_eq!(cleared, original, "byte for byte");
}

#[test]
fn a_label_without_values_is_written_exactly_as_before() {
    let (doc, _) = product_price();
    assert_eq!(
        label_file_json(&doc, &DataRecord::new()).expect("saves"),
        label_to_json(&doc)
    );
    // Values no rule keeps (a secret, a counter) leave the file as it was too.
    let values = record(json!({"code": "hunter2-secret", "serial": "7"}));
    assert_eq!(
        label_file_json(&every_kind(), &values).expect("saves"),
        label_to_json(&every_kind())
    );
}

#[test]
fn the_document_keeps_its_field_order_and_the_values_come_last() {
    let (doc, sample) = product_price();
    let text = label_file_json(&doc, &sample).expect("saves");
    let plain = label_to_json(&doc);
    let head = plain.trim_end().trim_end_matches('}').trim_end();
    assert!(
        text.starts_with(&head.replace("\"schemaVersion\": 1", "\"schemaVersion\": 5")),
        "{text}"
    );
    assert!(text.trim_end().ends_with("}\n}") || text.trim_end().ends_with('}'));
    let last_key = text.rfind("\"editorValues\"").expect("the key");
    assert!(last_key > text.rfind("\"meta\"").expect("meta"));
}

#[test]
fn every_kind_is_kept_or_named_and_no_secret_reaches_the_file() {
    let doc = every_kind();
    let (kept, not_kept) = storable_values(&doc, &typed());
    assert_eq!(
        kept.keys().map(String::as_str).collect::<Vec<_>>(),
        ["best", "made", "notes", "price", "promo", "size", "title"]
    );
    let reasons: Vec<_> = not_kept
        .iter()
        .map(|n| (n.key.as_str(), n.reason))
        .collect();
    assert_eq!(
        reasons,
        [
            ("code", NotKeptReason::Secret),
            ("serial", NotKeptReason::Counter),
            ("wifi", NotKeptReason::Qr),
            ("logo", NotKeptReason::Image),
        ]
    );
    let text = label_file_json(&doc, &typed()).expect("saves");
    for absent in [
        "hunter2-secret",
        "pass-in-qr",
        "sha256:0000",
        "\"serial\": \"7\"",
    ] {
        assert!(!text.contains(absent), "{absent} reached the file");
    }
}

#[test]
fn a_file_cannot_plant_a_secret_or_any_value_the_rules_refuse() {
    let mut file: Value = serde_json::from_str(&label_to_json(&every_kind())).expect("JSON");
    file["schemaVersion"] = 5.into();
    file["editorValues"] = json!({
        "code": "planted", "serial": "99", "wifi": "WIFI:S:x;;", "logo": "sha256:00",
        "title": "far too long for eight", "price": "8.99", "size": "XL", "promo": "yes",
        "made": "tomorrow", "notes": {"text": "an object"}, "nobody": "undeclared",
        "best": "2027-01-31"
    });
    let (doc, values) = open_label_file(&file.to_string()).expect("the file opens");
    assert_eq!(
        doc.schema_version, 1,
        "a revision 5 file opens at what it needs"
    );
    assert_eq!(values, record(json!({"best": "2027-01-31"})));
}

#[test]
fn a_value_left_from_a_renamed_or_retyped_variable_is_not_kept() {
    let mut doc = every_kind();
    // `title` became a secret, `size` was renamed: the old values have no place.
    doc.variables[0].kind = reyin_model::label::VariableKind::Secret { multiline: false };
    doc.variables[3].key = "fit".into();
    let (kept, _) = storable_values(&doc, &record(json!({"title": "Tea", "size": "M"})));
    assert!(kept.is_empty(), "{kept:?}");
}

#[test]
fn values_past_the_limits_are_named_and_the_rest_kept() {
    let mut doc = every_kind();
    doc.variables[1].kind = reyin_model::label::VariableKind::Multiline { max_len: None };
    let long = "x".repeat(16 * 1024 + 1);
    let (kept, not_kept) = storable_values(&doc, &record(json!({"notes": long, "size": "S"})));
    assert_eq!(kept, record(json!({"size": "S"})));
    assert_eq!(not_kept[0].key, "notes");
    assert_eq!(not_kept[0].reason, NotKeptReason::TooLarge);

    // 1 MiB of values in all: 70 strings of 15 KiB fit up to the limit, the rest do not.
    let mut many: LabelDocument = every_kind();
    many.variables = (0..70)
        .map(|i| {
            serde_json::from_value(
                json!({"key": format!("v{i}"), "kind": {"type": "multiline"}, "label": "v"}),
            )
            .expect("variable")
        })
        .collect();
    let values: DataRecord = (0..70)
        .map(|i| (format!("v{i}"), Value::String("y".repeat(15 * 1024))))
        .collect();
    let (kept, not_kept) = storable_values(&many, &values);
    let total: usize = kept.values().map(|v| v.as_str().expect("text").len()).sum();
    assert!(total <= 1024 * 1024 && !not_kept.is_empty(), "{total}");
    assert!(not_kept.iter().all(|n| n.reason == NotKeptReason::TooLarge));
    // Declaration order decides which ones fit.
    assert!(kept.contains_key("v0") && !kept.contains_key("v69"));
}

#[test]
fn a_deep_value_refuses_the_file_as_any_deep_file_is() {
    let mut deep = json!("x");
    for _ in 0..100 {
        deep = json!([deep]);
    }
    let mut file: Value = serde_json::from_str(&label_to_json(&every_kind())).expect("JSON");
    file["schemaVersion"] = 5.into();
    file["editorValues"] = json!({"title": deep});
    assert!(matches!(
        open_label_file(&file.to_string()),
        Err(StoreError::Invalid(_))
    ));
}

#[test]
fn a_shallow_value_of_the_wrong_shape_is_dropped_and_the_file_opens() {
    let mut file: Value = serde_json::from_str(&label_to_json(&every_kind())).expect("JSON");
    file["editorValues"] = json!(["not", "an", "object"]);
    let (_, values) = open_label_file(&file.to_string()).expect("opens");
    assert!(values.is_empty());
}

#[test]
fn a_label_too_large_for_a_file_is_refused_with_a_sentence() {
    let mut doc = every_kind();
    doc.variables = (0..8)
        .map(|i| {
            serde_json::from_value(
                json!({"key": format!("v{i}"), "kind": {"type": "multiline"}, "label": "v"}),
            )
            .expect("variable")
        })
        .collect();
    // A document already close to the cap: a long name.
    doc.name = "n".repeat(MAX_FILE_BYTES - 1024);
    let values: DataRecord = (0..8)
        .map(|i| (format!("v{i}"), Value::String("y".repeat(8 * 1024))))
        .collect();
    let error = label_file_json(&doc, &values).expect_err("too large");
    assert_eq!(
        error.to_string(),
        "This label is too large to save. Remove an image or some values."
    );
}

#[test]
fn a_file_saved_without_values_opens_and_says_which_are_missing() {
    let (doc, _) = product_price();
    let (opened, values) = open_label_file(&label_to_json(&doc)).expect("opens");
    let ed = editor(opened, values);
    assert_eq!(ed.missing_values(), ["product", "price", "sku"]);
    assert!(
        ed.resolve(&DataRecord::new()).is_err(),
        "printing stays strict"
    );
    let drawn = ed.resolve_design().expect("the design draws");
    // Every element but the promo flag (printed only when Promo is on) is there.
    let ids: Vec<_> = drawn
        .document
        .elements
        .iter()
        .map(|e| e.common().id.as_str())
        .collect();
    assert_eq!(ids, ["price-line", "product-line", "sku-barcode"]);
    // A missing text shows its name, so a barcode it feeds still has bars to draw.
    let barcode = serde_json::to_value(&drawn.document.elements[2]).expect("json");
    assert_eq!(barcode["data"], "SKU", "{barcode}");
}

#[test]
fn a_variable_is_named_by_its_label_without_the_note() {
    let (doc, _) = product_price();
    let names: Vec<_> = doc
        .variables
        .iter()
        .map(reyin_editor_core::variable_name)
        .collect();
    assert_eq!(names, ["Product", "Price", "SKU", "Promo"]);
}

#[test]
fn a_counter_continues_after_a_save_and_open() {
    let mut doc = every_kind();
    doc.variables.clear();
    doc.elements = vec![
        serde_json::from_value(json!({
            "type": "counter", "id": "n", "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 6000},
            "name": "n", "start": 1, "step": 1, "pad": 4
        }))
        .expect("counter"),
    ];
    let mut ed = editor(doc, DataRecord::new());
    ed.advance_counters(5).expect("five printed");
    let text = label_file_json(ed.document(), ed.variables()).expect("saves");
    let (opened, values) = open_label_file(&text).expect("opens");
    let next = editor(opened, values)
        .resolve(&DataRecord::new())
        .expect("draws");
    let printed = serde_json::to_string(&next.document).expect("JSON");
    assert!(printed.contains("0006"), "{printed}");
}

#[test]
fn opening_is_a_baseline_with_no_undo_step() {
    let (doc, sample) = product_price();
    let mut ed = editor(doc, sample);
    assert!(ed.undo().is_none());
}

#[test]
fn other_readers_ignore_the_values_and_see_the_same_document() {
    let (doc, sample) = product_price();
    let text = label_file_json(&doc, &sample).expect("saves");
    let mut without: Value = serde_json::from_str(&text).expect("JSON");
    without
        .as_object_mut()
        .expect("object")
        .remove("editorValues");
    let read = |text: &str| {
        let doc = LabelDocument::from_json_slice(text.as_bytes()).expect("the model reads it");
        assert!(doc.validate().is_empty(), "{:?}", doc.validate());
        doc
    };
    assert_eq!(read(&text), read(&without.to_string()));
}

#[test]
fn the_revision_5_fixture_opens_with_its_values() {
    let text = include_str!("fixtures/schema-5-editor-values.json");
    assert_eq!(schema_version(text), 5);
    let (doc, values) = open_label_file(text).expect("opens");
    assert_eq!(doc.schema_version, doc.required_schema_version());
    assert_eq!(
        values,
        record(json!({"product": "Green tea", "price": 4.5}))
    );
    // The model reads the document and ignores the key; a reader still refuses a number it
    // does not know. (The schema's gate, the key below revision 5, is checked by
    // bindings/dart/reyin_types/tool/validate_samples.py on this same file.)
    let mut newer = LabelDocument::from_json_slice(text.as_bytes()).expect("reads");
    assert!(newer.validate().is_empty());
    newer.schema_version = EDITOR_VALUES_SCHEMA_VERSION + 1;
    assert!(!newer.validate().is_empty());
}

#[test]
fn the_design_draws_whatever_kind_is_missing() {
    let mut doc = every_kind();
    for decl in &mut doc.variables {
        decl.required = true;
    }
    doc.elements = vec![
        serde_json::from_value(json!({
            "type": "text", "id": "all", "frame": {"x": 1000, "y": 1000, "w": 40000, "h": 20000},
            "text": "{{title}} {{notes}} {{number price \"#,##0.00\"}} {{size}} {{promo}} {{made}} {{best}}"
        }))
        .expect("text"),
    ];
    let ed = editor(doc, DataRecord::new());
    assert_eq!(
        ed.missing_values(),
        [
            "title", "notes", "price", "size", "promo", "made", "code", "wifi", "logo"
        ]
    );
    assert!(ed.resolve(&DataRecord::new()).is_err());
    ed.resolve_design().expect("the design draws");
}

/// The user library is at most revision 4: a template whose document says 5 (a hand-edited
/// library, a later import) is taken at the number its document needs, so one such entry
/// can never raise the library past what this build reads and lose every template on the
/// next start.
#[test]
fn a_template_at_revision_5_keeps_the_library_readable() {
    use reyin_editor_core::store::{LIBRARY_SCHEMA_VERSION, UserLibrary};
    let (mut doc, sample) = product_price();
    let needed = doc.required_schema_version();
    doc.schema_version = EDITOR_VALUES_SCHEMA_VERSION;

    let mut saved = UserLibrary::new();
    saved.save_preset("Shelf", "", doc, sample).expect("saved");
    assert!(saved.schema_version <= LIBRARY_SCHEMA_VERSION);
    assert_eq!(saved.presets[0].document.schema_version, needed);
    UserLibrary::from_json(&saved.to_json()).expect("the library opens again");

    let mut file: Value = serde_json::from_str(&UserLibrary::new().to_json()).expect("JSON");
    let mut entry = serde_json::to_value(&saved.presets[0]).expect("preset");
    entry["document"]["schemaVersion"] = json!(EDITOR_VALUES_SCHEMA_VERSION);
    file["presets"] = json!([entry]);
    let read = UserLibrary::from_json(&file.to_string()).expect("reads");
    assert_eq!(read.presets.len(), 1, "the template is kept");
    assert!(read.schema_version <= LIBRARY_SCHEMA_VERSION);
    UserLibrary::from_json(&read.to_json()).expect("and opens after the next save");
}
