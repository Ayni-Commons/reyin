//! The lowest revision a document needs, and the depth check a reader runs on the whole
//! file before it takes any part of it apart.

use reyin_model::label::*;
use std::path::PathBuf;

fn open(path: PathBuf) -> LabelDocument {
    LabelDocument::from_json_slice(&std::fs::read(&path).expect("fixture"))
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn fixtures(dir: &str) -> Vec<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut files: Vec<_> = std::fs::read_dir(root.join(dir))
        .expect("fixture directory")
        .map(|e| e.expect("entry").path())
        .collect();
    files.sort();
    files
}

#[test]
fn each_revision_fixture_needs_its_own_number_and_no_more() {
    for path in fixtures("versions") {
        let doc = open(path.clone());
        assert_eq!(
            doc.required_schema_version(),
            doc.schema_version,
            "{}",
            path.display()
        );
    }
    for path in fixtures("alpha1") {
        assert_eq!(
            open(path.clone()).required_schema_version(),
            1,
            "{}",
            path.display()
        );
    }
}

#[test]
fn a_number_above_what_the_document_uses_is_not_needed() {
    let mut doc = open(fixtures("alpha1").remove(0));
    doc.schema_version = TEXT_RUNS_SCHEMA_VERSION;
    assert_eq!(doc.required_schema_version(), 1);
}

#[test]
fn the_editor_values_revision_is_the_top_one() {
    assert_eq!(EDITOR_VALUES_SCHEMA_VERSION, 5);
    assert_eq!(LABEL_SCHEMA_VERSION, EDITOR_VALUES_SCHEMA_VERSION);
}

#[test]
fn the_depth_check_sees_every_part_of_the_file() {
    let mut deep = serde_json::json!(1);
    for _ in 0..MAX_JSON_DEPTH + 1 {
        deep = serde_json::json!([deep]);
    }
    let file = serde_json::json!({ "schemaVersion": 1, "anyKey": deep });
    assert!(json_too_deep(&file));
    assert!(!json_too_deep(&serde_json::json!({ "anyKey": [[1]] })));
}
