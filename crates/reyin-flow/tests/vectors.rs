//! Conformance vectors of the flow file format: valid files, the rejected-input list,
//! canonical bytes and hashes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use reyin_flow::{canonical_bytes, definition_hash, hex, parse_flow, parse_flow_checked};

fn dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors")
        .join(name)
}

fn files(name: &str, suffix: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir(name))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(suffix))
        .collect();
    v.sort();
    v
}

#[test]
fn vectors_valid_roundtrip() {
    let list: Vec<_> = files("valid", ".json");
    assert!(list.len() >= 8, "valid vectors went missing");
    for f in list {
        let bytes = std::fs::read(&f).unwrap();
        let parsed =
            parse_flow_checked(&bytes).unwrap_or_else(|e| panic!("{}: {e:?}", f.display()));
        // V10 declares sixteen connections to reach the maximum and uses one: it may warn.
        let maxima = f.to_string_lossy().contains("V10");
        assert!(
            parsed
                .warnings
                .iter()
                .all(|w| maxima && w.code.as_str() == "unused_alias"),
            "{}: {:?}",
            f.display(),
            parsed.warnings
        );
        // parse -> canonical -> parse is the same definition (meta is not canonical).
        let mut def = parsed.def;
        let canon = canonical_bytes(&def);
        let again = parse_flow(&canon)
            .unwrap_or_else(|e| panic!("{}: canonical bytes: {e:?}", f.display()));
        def.meta = None;
        assert_eq!(again, def, "{}", f.display());
        // The canonical form is a fixed point.
        assert_eq!(canonical_bytes(&again), canon, "{}", f.display());
    }
}

#[test]
fn vectors_invalid_expected() {
    let list = files("invalid", ".expect.json");
    assert_eq!(list.len(), 50, "R01 to R51 without the withdrawn R36");
    for expect in list {
        let input = PathBuf::from(expect.to_string_lossy().replace(".expect.json", ".json"));
        let want: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&expect).unwrap()).unwrap();
        let bytes = std::fs::read(&input).unwrap();
        let issues =
            parse_flow(&bytes).expect_err(&format!("{} must be rejected", input.display()));
        assert_eq!(issues[0].code.as_str(), want["code"], "{}", input.display());
        assert_eq!(
            issues[0].pointer,
            want["pointer"].as_str().unwrap(),
            "{}",
            input.display()
        );
    }
}

#[test]
fn vectors_invalid_extra_expected() {
    let list = files("invalid_extra", ".expect.json");
    assert!(list.len() >= 31, "review vectors went missing");
    for expect in list {
        let input = PathBuf::from(expect.to_string_lossy().replace(".expect.json", ".json"));
        let want: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&expect).unwrap()).unwrap();
        let bytes = std::fs::read(&input).unwrap();
        let issues =
            parse_flow(&bytes).expect_err(&format!("{} must be rejected", input.display()));
        assert_eq!(issues[0].code.as_str(), want["code"], "{}", input.display());
        assert_eq!(
            issues[0].pointer,
            want["pointer"].as_str().unwrap(),
            "{}",
            input.display()
        );
    }
}

#[test]
fn vectors_canonical() {
    let list = files("canonical", ".canonical");
    assert!(list.len() >= 5);
    for c in list {
        let stem = c.to_string_lossy().replace(".canonical", "");
        let input = std::fs::read(format!("{stem}.json")).unwrap();
        let want_bytes = std::fs::read(&c).unwrap();
        let want_hash = std::fs::read_to_string(format!("{stem}.sha256")).unwrap();
        let def = parse_flow(&input).unwrap_or_else(|e| panic!("{stem}: {e:?}"));
        assert_eq!(canonical_bytes(&def), want_bytes, "{stem}");
        assert_eq!(hex(&definition_hash(&def)), want_hash.trim(), "{stem}");
    }
}

#[test]
fn c1_hash_is_the_published_one() {
    let def =
        parse_flow(&std::fs::read(dir("canonical").join("C1-minimal.json")).unwrap()).unwrap();
    assert_eq!(canonical_bytes(&def).len(), 229);
    assert_eq!(
        hex(&definition_hash(&def)),
        "4bb61fb33fbef60bd7330d06772ea6bf44738874ef9c07996c666583da22b9d7"
    );
}

#[test]
fn canonical_ignores_meta() {
    // C2: reverse key order and a meta block give the bytes and hash of C1.
    let a = parse_flow(&std::fs::read(dir("canonical").join("C1-minimal.json")).unwrap()).unwrap();
    let b =
        parse_flow(&std::fs::read(dir("canonical").join("C2-reverse-meta.json")).unwrap()).unwrap();
    assert!(b.meta.is_some());
    assert_eq!(canonical_bytes(&a), canonical_bytes(&b));
    assert_eq!(definition_hash(&a), definition_hash(&b));
}

#[test]
fn canonical_keeps_defaults() {
    // An explicit default is what the author wrote, so it changes the hash.
    let a = parse_flow(&std::fs::read(dir("canonical").join("C1-minimal.json")).unwrap()).unwrap();
    let b = parse_flow(&std::fs::read(dir("canonical").join("C6-explicit-default.json")).unwrap())
        .unwrap();
    assert_ne!(definition_hash(&a), definition_hash(&b));
}

#[test]
fn canonical_order_independent_for_params() {
    let a = br#"{"format":"reyin-flow","format_version":1,"id":"a","name":"A","revision":1,"trigger":{"kind":"manual"},
      "steps":[{"id":"s","kind":"set_variable","params":{"name":"x","value":{"b":1,"a":{"d":2,"c":3}}}}]}"#;
    let b = br#"{"steps":[{"params":{"value":{"a":{"c":3,"d":2},"b":1},"name":"x"},"kind":"set_variable","id":"s"}],
      "trigger":{"kind":"manual"},"revision":1,"name":"A","id":"a","format_version":1,"format":"reyin-flow"}"#;
    let (a, b) = (parse_flow(a).unwrap(), parse_flow(b).unwrap());
    assert_eq!(canonical_bytes(&a), canonical_bytes(&b));
}
