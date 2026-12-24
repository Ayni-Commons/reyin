//! A label saved by the editor with its typed values (`editorValues`, revision 5) prints
//! exactly as the same label without them: the command line ignores the key and still
//! takes its values from its own data.
#![allow(clippy::unwrap_used)]

mod common;
use common::*;

use std::path::Path;

/// The editor core's revision 5 fixture: Product / price with two saved values.
fn saved_with_values() -> String {
    let path = repo().join("crates/reyin-editor-core/tests/fixtures/schema-5-editor-values.json");
    std::fs::read_to_string(path).unwrap()
}

/// `reyin render` of `label` with `data`; returns the exit code and the PNG bytes.
fn render(dir: &Path, name: &str, label: &str, data: Option<&Path>) -> (i32, Vec<u8>) {
    let file = dir.join(format!("{name}.rylabel"));
    std::fs::write(&file, label).unwrap();
    let out = dir.join(format!("{name}.png"));
    let mut args = vec!["render", file.to_str().unwrap()];
    if let Some(data) = data {
        args.extend(["--data", data.to_str().unwrap()]);
    }
    args.extend(["--dpi", "203", "--out", out.to_str().unwrap()]);
    let output = run(dir, &args);
    let code = output.status.code().unwrap();
    (code, std::fs::read(&out).unwrap_or_default())
}

#[test]
fn saved_values_change_nothing_the_command_line_prints() {
    let dir = tempfile::tempdir().unwrap();
    let with = saved_with_values();
    let mut doc: serde_json::Value = serde_json::from_str(&with).unwrap();
    doc.as_object_mut().unwrap().remove("editorValues").unwrap();
    let without = serde_json::to_string_pretty(&doc).unwrap();
    let csv = dir.path().join("data.csv");
    std::fs::write(&csv, "product,price,sku\nBlack tea,3.25,BT-1\n").unwrap();

    let (code_with, png_with) = render(dir.path(), "with", &with, Some(&csv));
    let (code_without, png_without) = render(dir.path(), "without", &without, Some(&csv));
    assert_eq!((code_with, code_without), (0, 0));
    assert!(is_png(&png_with));
    assert_eq!(
        png_with, png_without,
        "the same picture, key present or not"
    );

    // Without data the saved values are not used: the label still asks for its own.
    let (code, _) = render(dir.path(), "no-data", &with, None);
    assert_ne!(code, 0, "the command line needs its data");
}
