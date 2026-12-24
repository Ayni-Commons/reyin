//! Label format 1 is frozen (schemas/label-format.json). Every label document that
//! shipped with v0.1.0-alpha.1 must keep opening and meaning the same, and every
//! schema revision the format lists must keep its version gate.
//!
//! `fixtures/alpha1/` holds the label documents of the alpha.1 source tree byte for
//! byte (the built-in templates, their sample, the Node, Dart and core test labels).
//! Never edit them: a failing test here means the change breaks 1.x readers.
//! `fixtures/versions/` holds one small hand-written document per revision 2 to 4,
//! because every alpha.1 document is revision 1.
//!
//! This test guards loading and round-tripping. What a document means (defaults and
//! behaviour) is guarded by the `reyin-templates` golden tests.

use reyin_model::label::*;
use std::path::PathBuf;

fn fixtures(dir: &str) -> Vec<(String, Vec<u8>)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut files: Vec<_> = std::fs::read_dir(root.join(dir))
        .expect("fixture directory")
        .map(|e| e.expect("entry").path())
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let name = p.file_name().expect("name").to_string_lossy().into_owned();
            (name, std::fs::read(&p).expect("fixture file"))
        })
        .collect()
}

fn open(name: &str, bytes: &[u8]) -> LabelDocument {
    let doc = LabelDocument::from_json_slice(bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(doc.validate(), Vec::<String>::new(), "{name} must validate");
    doc
}

#[test]
fn every_alpha1_document_opens_and_round_trips() {
    let files = fixtures("alpha1");
    // 14 built-in templates, the hello sample, and the Node, Dart and core labels.
    assert_eq!(files.len(), 18, "an alpha.1 fixture was added or removed");
    for (name, bytes) in files {
        let doc = open(&name, &bytes);
        assert_eq!(doc.schema_version, 1, "{name}");
        let again = serde_json::to_vec(&doc).expect("serialize");
        assert_eq!(open(&name, &again), doc, "{name} changed on a round trip");
    }
}

#[test]
fn every_revision_opens_and_keeps_its_gate() {
    let files = fixtures("versions");
    assert_eq!(files.len(), 3);
    for (name, bytes) in files {
        let doc = open(&name, &bytes);
        let version = doc.schema_version;
        assert!(
            name.starts_with(&format!("schema-{version}-")),
            "{name} is revision {version}"
        );
        // The feature needs its revision: an older number is refused, not dropped.
        let mut older = doc.clone();
        older.schema_version = version - 1;
        assert!(
            !older.validate().is_empty(),
            "{name} below revision {version}"
        );
        // And a reader refuses a revision it does not know.
        let mut newer = doc;
        newer.schema_version = LABEL_SCHEMA_VERSION + 1;
        assert!(
            newer
                .validate()
                .iter()
                .any(|p| p.contains("unsupported schemaVersion"))
        );
    }
}

#[test]
fn the_frozen_record_matches_the_code() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("label-format.json")).expect("record"))
            .expect("record is JSON");
    assert_eq!(record["format"], 1);
    assert_eq!(record["readsUpTo"], LABEL_SCHEMA_VERSION);
    let revisions = record["revisions"].as_object().expect("revisions");
    let listed: Vec<_> = (1..=LABEL_SCHEMA_VERSION).map(|v| v.to_string()).collect();
    assert_eq!(
        revisions.keys().collect::<Vec<_>>(),
        listed.iter().collect::<Vec<_>>()
    );
    // A new revision is an additive 1.x change: list it in the record, add a fixture
    // under fixtures/versions and a gate here. Revision 5 is read by the editor only (the
    // model ignores its key), so its fixture and gate live in reyin-editor-core.
    assert_eq!(
        [
            EMBEDDED_IMAGE_SCHEMA_VERSION,
            TEXT_DECORATION_SCHEMA_VERSION,
            TEXT_RUNS_SCHEMA_VERSION,
            EDITOR_VALUES_SCHEMA_VERSION
        ],
        [2, 3, 4, 5]
    );
    let schema = std::fs::read_to_string(root.join(record["schema"].as_str().expect("schema")))
        .expect("the schema file the record names");
    assert!(schema.contains("\"LabelDocument\""));
}

/// The label printed in docs/guides/label-format.md is the one a reader tries first:
/// the first `json` block of that guide must open and validate.
#[test]
fn the_guide_example_validates() {
    let guide = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/guides/label-format.md");
    let text = std::fs::read_to_string(guide).expect("guide");
    let block = text
        .split("```json\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("a json block");
    let doc = open("label-format.md", block.as_bytes());
    assert_eq!((doc.schema_version, doc.elements.len()), (1, 3));
}
