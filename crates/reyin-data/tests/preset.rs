//! The mapping preset file: strict parse, canonical bytes,
//! migration and the 30 rows of the F2 rejected-input list (section 9), plus
//! hostile-input and property tests. Presets are semi-trusted input.
#![allow(clippy::unwrap_used, clippy::field_reassign_with_default)]

use proptest::prelude::*;
use reyin_data::{
    CURRENT_VERSION, Charset, ColumnBinding, ColumnMapping, ColumnRef, Delimiter, Format,
    HeaderMode, HiddenRows, LocaleTag, MAX_PRESET_BYTES, MappingPreset, MigrateCtx, RaggedMode,
    Signature, TemplateRef, fingerprint, variables_digest,
};
use reyin_model::label::{VariableDecl, VariableKind};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Section 8.1 as a JSON value.
fn base() -> Value {
    json!({
        "format": "reyin-mapping",
        "version": 1,
        "id": "order-export",
        "name": "Order export",
        "created": "2026-11-16T10:00:00Z",
        "updated": "2026-11-16T10:00:00Z",
        "source": {
            "format": "csv", "header": "present", "skipRows": 0,
            "ragged": "error", "hiddenRows": "keep"
        },
        "columns": [
            { "key": "sku", "column": { "by-header": "SKU" }, "trim": false },
            { "key": "name", "column": { "by-header": "Name" }, "trim": false }
        ]
    })
}

fn bytes(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap()
}

fn code_of(v: &Value) -> String {
    match MappingPreset::parse(&bytes(v)) {
        Ok(_) => "OK".into(),
        Err(e) => e.code().to_owned(),
    }
}

fn code_raw(b: &[u8]) -> String {
    match MappingPreset::parse(b) {
        Ok(_) => "OK".into(),
        Err(e) => e.code().to_owned(),
    }
}

/// Apply `f` to a copy of the base document and return the parse code.
fn with(f: impl FnOnce(&mut Value)) -> String {
    let mut v = base();
    f(&mut v);
    code_of(&v)
}

const SYNTAX: &str = "E-PRESET-SYNTAX";
const TYPE: &str = "E-PRESET-FIELD-TYPE";
const SOURCE: &str = "E-PRESET-SOURCE";
const LIMIT: &str = "E-PRESET-LIMIT";
const TEXT: &str = "E-PRESET-TEXT";
const COLUMN: &str = "E-PRESET-COLUMN";

// ---- F2 section 10.6 parse vectors ----------------------------------------

const SECTION_8_1: &str = r#"{
  "format": "reyin-mapping",
  "version": 1,
  "id": "order-export",
  "name": "Order export",
  "created": "2026-11-16T10:00:00Z",
  "updated": "2026-11-16T10:00:00Z",
  "source": {
    "format": "csv",
    "header": "present",
    "skipRows": 0,
    "ragged": "error",
    "hiddenRows": "keep"
  },
  "columns": [
    { "key": "sku", "column": { "by-header": "SKU" }, "trim": false },
    { "key": "name", "column": { "by-header": "Name" }, "trim": false }
  ]
}
"#;

fn t1_decls() -> Vec<VariableDecl> {
    let d = |k: &str, l: &str, kind, req| VariableDecl {
        key: k.into(),
        kind,
        label: l.into(),
        required: req,
        default: None,
    };
    vec![
        d("sku", "SKU", VariableKind::Text { max_len: None }, true),
        d("name", "Name", VariableKind::Text { max_len: None }, true),
        d(
            "price",
            "Price",
            VariableKind::Number { pattern: None },
            false,
        ),
    ]
}

fn section_8_2(digest: &str) -> String {
    r#"{
  "format": "reyin-mapping",
  "version": 1,
  "id": "produtos-pt-br",
  "name": "Products (Portuguese export)",
  "description": "Weekly product sheet, prices with decimal comma.",
  "created": "2026-11-16T10:00:00Z",
  "updated": "2026-11-16T10:05:00Z",
  "template": {
    "id": "product-price",
    "variablesDigest": "@@"
  },
  "source": {
    "format": "xlsx",
    "sheet": "Produtos",
    "header": "present",
    "skipRows": 0,
    "locale": "pt-BR",
    "ragged": "error",
    "hiddenRows": "skip"
  },
  "signature": {
    "columns": 3,
    "headers": ["sku", "nome", "preco"],
    "fingerprint": "sha256:f7cb0a6a449acf92130a82cb8c36ad4f468bd21b73def2a1eeb29ee0968d7255"
  },
  "columns": [
    { "key": "sku", "column": { "by-header": "SKU" }, "trim": true },
    { "key": "name", "column": { "by-header": "Nome" }, "trim": true, "aliases": ["Descrição curta"] },
    { "key": "price", "column": { "by-header": "Preço" }, "kind": "number", "locale": "pt-BR", "trim": false }
  ],
  "ignore": ["Observações internas"]
}
"#
    .replace("@@", digest)
}

#[test]
fn p01_section_8_1_parses_and_round_trips_bytes() {
    let p = MappingPreset::parse(SECTION_8_1.as_bytes()).unwrap();
    assert_eq!(p.to_bytes(), SECTION_8_1.as_bytes());
    assert_eq!(p.source.format, Some(Format::Csv));
    assert_eq!(p.mapping.bindings.len(), 2);
}

#[test]
fn canonical_roundtrip_bytes() {
    // F2-006: parse then to_bytes of a canonical file is byte-identical, twice.
    let b = section_8_2(&variables_digest(&t1_decls()));
    let p = MappingPreset::parse(b.as_bytes()).unwrap();
    assert_eq!(p.to_bytes(), b.as_bytes());
    assert_eq!(MappingPreset::parse(&p.to_bytes()).unwrap(), p);
}

#[test]
fn p02_section_8_2_with_the_real_digest() {
    let digest = variables_digest(&t1_decls());
    let p = MappingPreset::parse(section_8_2(&digest).as_bytes()).unwrap();
    assert_eq!(p.template.as_ref().unwrap().variables_digest, Some(digest));
    assert_eq!(p.source.format, Some(Format::Xlsx));
    assert_eq!(p.source.sheet.as_deref(), Some("Produtos"));
    assert_eq!(p.source.locale, Some(LocaleTag::PtBr));
    assert_eq!(p.source.hidden_rows, HiddenRows::Skip);
    assert_eq!(p.ignore, ["Observações internas"]);
    assert_eq!(p.mapping.bindings[1].aliases, ["Descrição curta"]);
    // The signature fingerprint is the real SHA-256 of the three headers (FP-02).
    assert_eq!(
        p.signature.as_ref().unwrap().fingerprint,
        fingerprint(["sku", "nome", "preco"])
    );
}

#[test]
fn template_digest_vector() {
    // F2-007, computed here independently of the implementation: keys in byte
    // order, key 0x1F tag 0x1E; the Counter and nothing else is left out.
    let mut h = Sha256::new();
    for (k, t) in [("name", "text"), ("price", "number"), ("sku", "text")] {
        h.update(k.as_bytes());
        h.update([0x1F]);
        h.update(t.as_bytes());
        h.update([0x1E]);
    }
    let want = format!(
        "sha256:{}",
        h.finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let mut decls = t1_decls();
    decls.push(VariableDecl {
        key: "n".into(),
        kind: VariableKind::Counter {
            start: 1,
            step: 1,
            pad: 0,
        },
        label: "N".into(),
        required: false,
        default: None,
    });
    assert_eq!(variables_digest(&decls), want);
}

#[test]
fn p04_x_fields_are_ignored_and_dropped() {
    let mut v = base();
    v["x-note"] = json!("kept by hand");
    v["x-deep"] = json!({"a": [1, 2.5, null]});
    let p = MappingPreset::parse(&bytes(&v)).unwrap();
    assert_eq!(p.to_bytes(), SECTION_8_1.as_bytes());
    // x- is only allowed at the top level.
    assert_eq!(
        with(|v| v["source"]["x-a"] = json!(1)),
        "E-PRESET-FIELD-UNKNOWN"
    );
    assert_eq!(
        with(|v| v["columns"][0]["x-a"] = json!(1)),
        "E-PRESET-FIELD-UNKNOWN"
    );
}

#[test]
fn x_fields_still_have_to_be_valid_json_and_shallow() {
    let mut s = SECTION_8_1.to_owned();
    s = s.replacen('{', "{\"x-a\": [[[[[[[[1]]]]]]]],", 1); // 1 + 8 levels
    assert_eq!(code_raw(s.as_bytes()), SYNTAX);
    let ok = SECTION_8_1.replacen('{', "{\"x-a\": [[[[[[[1]]]]]]],", 1); // 1 + 7 levels
    assert_eq!(code_raw(ok.as_bytes()), "OK");
}

#[test]
fn p05_newer_version_is_rejected_whole() {
    assert_eq!(with(|v| v["version"] = json!(2)), "E-PRESET-VERSION-NEWER");
    // Never a part of a newer file is read: even a broken body is the version error.
    let mut v = base();
    v["version"] = json!(99);
    v["columns"] = json!("nonsense");
    v["unknown"] = json!(1);
    assert_eq!(code_of(&v), "E-PRESET-VERSION-NEWER");
    assert_eq!(CURRENT_VERSION, 1);
}

#[test]
fn version_policy_doc_test() {
    // F2-060, F2-063: every released version has a reader. A table of
    // (version, a file of that version): version 0 is the bare array and is
    // read by `migrate` only; each later version is read by `parse`, and
    // `migrate` brings every one to CURRENT_VERSION.
    let released: [(u32, &[u8]); 2] = [(0, b"[]"), (1, SECTION_8_1.as_bytes())];
    assert_eq!(
        released.last().unwrap().0,
        CURRENT_VERSION,
        "a new version needs a new row"
    );
    let ctx = MigrateCtx::new("v0", "Old", "2026-11-16T10:00:00Z");
    for (version, file) in released {
        let p = MappingPreset::migrate(file, &ctx).unwrap_or_else(|e| panic!("v{version}: {e}"));
        let out = p.to_bytes();
        let text = String::from_utf8(out.clone()).unwrap();
        assert!(
            text.contains(&format!("\"version\": {CURRENT_VERSION}")),
            "v{version}"
        );
        assert_eq!(MappingPreset::parse(&out).unwrap(), p, "v{version}");
        // `parse` alone reads only the current one.
        assert_eq!(
            MappingPreset::parse(file).is_ok(),
            version == CURRENT_VERSION
        );
    }
    assert_eq!(CURRENT_VERSION, 1);
}

#[test]
fn migrate_chain() {
    // F2-061: steps run in order, each a pure function; today the one step is
    // v0 to v1. Running it twice on the same bytes gives the same result.
    let ctx = MigrateCtx::new("v0", "Old", "2026-11-16T10:00:00Z");
    let a = MappingPreset::migrate(br#"[{"key":"a","column":{"index":1}}]"#, &ctx).unwrap();
    let b = MappingPreset::migrate(br#"[{"key":"a","column":{"index":1}}]"#, &ctx).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.to_bytes(), b.to_bytes());
}

#[test]
fn migrations_cover_all_released_versions() {
    // See version_policy_doc_test: its table has a row for every version up to CURRENT_VERSION.
    for v in 0..=CURRENT_VERSION {
        let ctx = MigrateCtx::new("v", "V", "2026-11-16T10:00:00Z");
        let file: &[u8] = if v == 0 {
            b"[]"
        } else {
            SECTION_8_1.as_bytes()
        };
        assert!(MappingPreset::migrate(file, &ctx).is_ok(), "version {v}");
    }
}

#[test]
fn read_does_not_rewrite() {
    // parse and migrate take bytes and return a value: no file is touched.
    let ctx = MigrateCtx::new("v0", "Old", "2026-11-16T10:00:00Z");
    let dir = std::env::temp_dir().join(format!("reyin-data-norewrite-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("old.json");
    std::fs::write(&f, b"[ ]").unwrap();
    let data = std::fs::read(&f).unwrap();
    MappingPreset::migrate(&data, &ctx).unwrap();
    assert_eq!(std::fs::read(&f).unwrap(), b"[ ]");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bom_is_accepted_once_and_stripped() {
    let mut b = vec![0xEF, 0xBB, 0xBF];
    b.extend_from_slice(SECTION_8_1.as_bytes());
    assert_eq!(
        MappingPreset::parse(&b).unwrap().to_bytes(),
        SECTION_8_1.as_bytes()
    );
    let mut twice = vec![0xEF, 0xBB, 0xBF, 0xEF, 0xBB, 0xBF];
    twice.extend_from_slice(SECTION_8_1.as_bytes());
    assert_eq!(code_raw(&twice), SYNTAX);
    // Output never has a BOM or CRLF.
    let out = MappingPreset::parse(&b).unwrap().to_bytes();
    assert!(!out.starts_with(&[0xEF]) && !out.contains(&b'\r') && out.ends_with(b"}\n"));
}

#[test]
fn crlf_input_parses_and_is_rewritten_with_lf() {
    let crlf = SECTION_8_1.replace('\n', "\r\n");
    assert_eq!(
        MappingPreset::parse(crlf.as_bytes()).unwrap().to_bytes(),
        SECTION_8_1.as_bytes()
    );
}

// ---- section 9: one test per row -------------------------------------------

#[test]
fn preset_reject_1_syntax_and_top_level() {
    assert_eq!(code_raw(&[0xFF, 0xFE, b'{', b'}']), SYNTAX); // not UTF-8
    assert_eq!(code_raw(b"\xC3\x28"), SYNTAX);
    for s in [
        "", " ", "{", "{\"a\"", "nope", "1", "\"x\"", "null", "true", "{'a':1}",
    ] {
        assert_eq!(code_raw(s.as_bytes()), SYNTAX, "{s:?}");
    }
    // Lone surrogate escape and a raw control character in a string.
    assert_eq!(code_raw(br#"{"id":"\ud800"}"#), SYNTAX);
    assert_eq!(code_raw(b"{\"id\":\"a\x01\"}"), SYNTAX);
}

#[test]
fn preset_reject_2_content_after_the_value() {
    let b = SECTION_8_1;
    assert_eq!(code_raw(format!("{b}{{}}").as_bytes()), SYNTAX);
    assert_eq!(code_raw(format!("{b}// comment").as_bytes()), SYNTAX);
    assert_eq!(code_raw(format!("{b},").as_bytes()), SYNTAX);
    assert_eq!(code_raw(format!("/* c */{b}").as_bytes()), SYNTAX);
    assert_eq!(
        code_raw(
            SECTION_8_1
                .replace("\"columns\": [", "\"columns\": [,")
                .as_bytes()
        ),
        SYNTAX
    );
    assert_eq!(
        code_raw(
            SECTION_8_1
                .replace("false }", "false },")
                .replace("\n  ]", ",\n  ]")
                .as_bytes()
        ),
        SYNTAX
    );
    // Trailing whitespace is fine.
    assert_eq!(code_raw(format!("{b}\n\n \t").as_bytes()), "OK");
}

#[test]
fn preset_reject_3_duplicate_keys_anywhere() {
    assert_eq!(code_raw(br#"{"id":"a","id":"b"}"#), SYNTAX);
    let dup_top = SECTION_8_1.replacen(
        "\"id\": \"order-export\",",
        "\"id\": \"order-export\", \"id\": \"x\",",
        1,
    );
    assert_eq!(code_raw(dup_top.as_bytes()), SYNTAX);
    let dup_source = SECTION_8_1.replacen(
        "\"header\": \"present\",",
        "\"header\": \"present\", \"header\": \"absent\",",
        1,
    );
    assert_eq!(code_raw(dup_source.as_bytes()), SYNTAX);
    // The same key written with an escape is the same key.
    let esc = SECTION_8_1.replacen(
        "\"id\": \"order-export\",",
        "\"id\": \"a\", \"\\u0069d\": \"b\",",
        1,
    );
    assert_eq!(code_raw(esc.as_bytes()), SYNTAX);
    // Inside an x- field too: it is still a duplicate.
    assert_eq!(code_raw(br#"{"x-a":{"k":1,"k":2}}"#), SYNTAX);
}

#[test]
fn preset_reject_4_depth_and_numbers() {
    let deep = format!("{}1{}", "[".repeat(9), "]".repeat(9));
    assert_eq!(code_raw(format!("{{\"x-a\":{deep}}}").as_bytes()), SYNTAX);
    assert_eq!(code_raw("[".repeat(200_000).as_bytes()), SYNTAX);
    assert_eq!(code_raw("{\"a\":".repeat(40_000).as_bytes()), SYNTAX);
    // Non-integer numbers: where a number is allowed, the type error; version has its own code.
    assert_eq!(with(|v| v["source"]["skipRows"] = json!(1.5)), TYPE);
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"index": 1.0})),
        TYPE
    );
    assert_eq!(
        with(|v| v["version"] = json!(1.5)),
        "E-PRESET-VERSION-MISSING"
    );
    let exp = SECTION_8_1.replace("\"skipRows\": 0", "\"skipRows\": 1e0");
    assert_eq!(code_raw(exp.as_bytes()), TYPE);
    let big = SECTION_8_1.replace("\"skipRows\": 0", "\"skipRows\": 99999999999999999999999");
    assert_eq!(code_raw(big.as_bytes()), TYPE);
    // A number where a string is expected.
    assert_eq!(with(|v| v["name"] = json!(5)), TYPE);
    assert_eq!(with(|v| v["id"] = json!(5)), TYPE);
    // Leading zeros and signs are not JSON.
    assert_eq!(
        code_raw(
            SECTION_8_1
                .replace("\"skipRows\": 0", "\"skipRows\": 00")
                .as_bytes()
        ),
        SYNTAX
    );
    assert_eq!(
        code_raw(
            SECTION_8_1
                .replace("\"skipRows\": 0", "\"skipRows\": +1")
                .as_bytes()
        ),
        SYNTAX
    );
}

#[test]
fn preset_reject_5_too_large() {
    let mut big = SECTION_8_1.as_bytes().to_vec();
    big.resize(MAX_PRESET_BYTES, b' ');
    assert_eq!(code_raw(&big), "OK", "exactly 256 KiB is allowed");
    big.push(b' ');
    assert_eq!(code_raw(&big), "E-PRESET-TOO-LARGE");
    // The size rule fires before any parsing: garbage of that size is "too large".
    assert_eq!(
        code_raw(&vec![0xFF; MAX_PRESET_BYTES + 1]),
        "E-PRESET-TOO-LARGE"
    );
    // migrate has the same bound.
    let ctx = MigrateCtx::new("v0", "Old", "2026-11-16T10:00:00Z");
    let e = MappingPreset::migrate(&vec![b' '; MAX_PRESET_BYTES + 1], &ctx).unwrap_err();
    assert_eq!(e.code(), "E-PRESET-TOO-LARGE");
}

#[test]
fn preset_reject_6_format() {
    assert_eq!(
        with(|v| {
            v.as_object_mut().unwrap().remove("format");
        }),
        "E-PRESET-FORMAT"
    );
    assert_eq!(
        with(|v| v["format"] = json!("reyin-flow")),
        "E-PRESET-FORMAT"
    );
    assert_eq!(
        with(|v| v["format"] = json!("Reyin-Mapping")),
        "E-PRESET-FORMAT"
    );
    assert_eq!(with(|v| v["format"] = json!(1)), "E-PRESET-FORMAT");
    assert_eq!(code_raw(b"[]"), "E-PRESET-FORMAT"); // a bare array is version 0
    assert_eq!(
        code_raw(br#"[{"key":"a","column":{"index":0}}]"#),
        "E-PRESET-FORMAT"
    );
    assert_eq!(code_raw(b"{}"), "E-PRESET-FORMAT");
}

#[test]
fn preset_reject_7_version_missing() {
    let m = "E-PRESET-VERSION-MISSING";
    assert_eq!(
        with(|v| {
            v.as_object_mut().unwrap().remove("version");
        }),
        m
    );
    for bad in [
        json!(0),
        json!(-1),
        json!("1"),
        json!(1.0),
        json!(null),
        json!(true),
        json!([1]),
    ] {
        assert_eq!(with(|v| v["version"] = bad.clone()), m, "{bad}");
    }
}

#[test]
fn preset_reject_8_version_newer() {
    for n in [2, 3, 1000, i64::MAX] {
        assert_eq!(with(|v| v["version"] = json!(n)), "E-PRESET-VERSION-NEWER");
    }
    // An integer beyond i64 is newer too; a negative one is not a version.
    let big = SECTION_8_1.replace("\"version\": 1", "\"version\": 99999999999999999999");
    assert_eq!(code_raw(big.as_bytes()), "E-PRESET-VERSION-NEWER");
    let neg = SECTION_8_1.replace("\"version\": 1", "\"version\": -99999999999999999999");
    assert_eq!(code_raw(neg.as_bytes()), "E-PRESET-VERSION-MISSING");
}

#[test]
fn reject_version_newer_names_both_versions() {
    // F2-062: the message names the file's version and the reader's.
    let e = MappingPreset::parse(&bytes(&{
        let mut v = base();
        v["version"] = json!(7);
        v
    }))
    .unwrap_err();
    assert_eq!(e.code(), "E-PRESET-VERSION-NEWER");
    let msg = e.to_string();
    assert!(msg.contains("file version 7"), "{msg}");
    assert!(msg.contains(&format!("up to {CURRENT_VERSION}")), "{msg}");
    assert_eq!(e.pointer(), "/version");
}

#[test]
fn reserved_device_names_are_not_ids() {
    for id in ["nul", "con", "prn", "aux", "com1", "lpt9"] {
        assert_eq!(with(|v| v["id"] = json!(id)), "E-PRESET-ID", "{id}");
    }
    assert_eq!(with(|v| v["id"] = json!("console")), "OK");
}

#[test]
fn a_file_that_parses_also_saves_in_canonical_form() {
    // One size rule. Grow a compact file until its canonical form
    // (spaces, indentation, explicit `"trim": false`) passes 256 KiB while the
    // compact bytes are still under it: parse must refuse it, like save would.
    let compact = |len: usize| -> Vec<u8> {
        let cols: Vec<Value> = (0..512)
            .map(|i| {
                let aliases: Vec<String> = (0..7).map(|j| format!("a{i:03}x{j}{}", "q".repeat(len))).collect();
                json!({"key": format!("k{i}"), "column": {"by-header": format!("{i:03}{}", "h".repeat(250))}, "aliases": aliases})
            })
            .collect();
        let mut v = base();
        v["columns"] = Value::Array(cols);
        bytes(&v)
    };
    let mut saw_refused = false;
    let mut last_ok = None;
    for len in 12..=30 {
        let b = compact(len);
        if b.len() > MAX_PRESET_BYTES {
            break;
        }
        match MappingPreset::parse(&b) {
            Ok(p) => {
                // Parsed: its canonical form fits and parses again.
                let c = p.to_bytes();
                assert!(c.len() <= MAX_PRESET_BYTES);
                assert_eq!(MappingPreset::parse(&c).unwrap(), p);
                assert!(p.validate().is_ok());
                last_ok = Some(len);
            }
            Err(e) => {
                assert_eq!(e.code(), "E-PRESET-TOO-LARGE");
                assert!(
                    b.len() <= MAX_PRESET_BYTES,
                    "compact input was within the limit"
                );
                saw_refused = true;
            }
        }
    }
    assert!(
        saw_refused && last_ok.is_some(),
        "the gap between compact and canonical exists"
    );
}

#[test]
fn preset_reject_9_unknown_fields() {
    let u = "E-PRESET-FIELD-UNKNOWN";
    assert_eq!(with(|v| v["extra"] = json!(1)), u);
    assert_eq!(with(|v| v["X-upper"] = json!(1)), u); // only lower-case x-
    assert_eq!(with(|v| v["source"]["delimeter"] = json!(",")), u);
    assert_eq!(
        with(|v| v["columns"][0]["column"]["header"] = json!("x")),
        u
    );
    assert_eq!(with(|v| v["template"] = json!({"id": "t", "name": "n"})), u);
    assert_eq!(
        with(
            |v| v["signature"] = json!({"columns": 0, "headers": [], "fingerprint": fingerprint(Vec::<String>::new()), "x": 1})
        ),
        u
    );
    // The pointer names the place, clipped, and the message stays short.
    let mut v = base();
    v[&"k".repeat(10_000)] = json!(1);
    let e = MappingPreset::parse(&bytes(&v)).unwrap_err();
    assert_eq!(e.code(), u);
    assert!(e.pointer().chars().count() <= 45, "{}", e.pointer());
    assert!(e.to_string().chars().count() <= 120);
}

#[test]
fn preset_reject_10_required_fields() {
    for f in ["id", "name", "created", "updated", "source", "columns"] {
        assert_eq!(
            with(|v| {
                v.as_object_mut().unwrap().remove(f);
            }),
            "E-PRESET-FIELD-MISSING",
            "{f}"
        );
    }
    assert_eq!(
        with(|v| {
            v["columns"][0].as_object_mut().unwrap().remove("key");
        }),
        "E-PRESET-FIELD-MISSING"
    );
    assert_eq!(
        with(|v| {
            v["columns"][0].as_object_mut().unwrap().remove("column");
        }),
        "E-PRESET-FIELD-MISSING"
    );
    assert_eq!(
        with(|v| v["template"] = json!({})),
        "E-PRESET-FIELD-MISSING"
    );
    assert_eq!(
        with(|v| v["signature"] = json!({"columns": 0, "headers": []})),
        "E-PRESET-FIELD-MISSING"
    );
}

#[test]
fn preset_reject_11_wrong_json_types() {
    assert_eq!(with(|v| v["name"] = json!(["x"])), TYPE);
    assert_eq!(with(|v| v["created"] = json!(5)), TYPE);
    assert_eq!(with(|v| v["source"] = json!("csv")), TYPE);
    assert_eq!(with(|v| v["source"] = json!([])), TYPE);
    assert_eq!(with(|v| v["columns"] = json!({})), TYPE);
    assert_eq!(with(|v| v["columns"] = json!("x")), TYPE);
    assert_eq!(with(|v| v["columns"][0] = json!("x")), TYPE);
    assert_eq!(with(|v| v["columns"][0]["trim"] = json!("yes")), TYPE);
    assert_eq!(with(|v| v["columns"][0]["trim"] = json!(0)), TYPE);
    assert_eq!(with(|v| v["columns"][0]["key"] = json!(1)), TYPE);
    assert_eq!(with(|v| v["columns"][0]["column"] = json!("SKU")), TYPE);
    assert_eq!(with(|v| v["columns"][0]["aliases"] = json!("a")), TYPE);
    assert_eq!(with(|v| v["columns"][0]["aliases"] = json!([1])), TYPE);
    assert_eq!(with(|v| v["ignore"] = json!("a")), TYPE);
    assert_eq!(with(|v| v["ignore"] = json!([null])), TYPE);
    assert_eq!(with(|v| v["description"] = json!(false)), TYPE);
    assert_eq!(with(|v| v["template"] = json!([])), TYPE);
    assert_eq!(with(|v| v["source"]["skipRows"] = json!("0")), TYPE);
    assert_eq!(with(|v| v["source"]["sheet"] = json!(1)), TYPE);
    assert_eq!(with(|v| v["source"]["locale"] = json!(1)), TYPE);
}

#[test]
fn preset_reject_12_ids() {
    for bad in [
        "../x",
        "..",
        ".",
        "a/b",
        "a\\b",
        "A",
        "Order",
        "",
        "-a",
        "a_b",
        "a.b",
        "é",
        " a",
        "a ",
        "/etc/passwd",
        "C:x",
        "a\u{0}",
    ] {
        assert_eq!(with(|v| v["id"] = json!(bad)), "E-PRESET-ID", "{bad:?}");
    }
    assert_eq!(with(|v| v["id"] = json!("a".repeat(64))), "E-PRESET-ID");
    assert_eq!(with(|v| v["id"] = json!("a".repeat(63))), "OK");
    assert_eq!(with(|v| v["id"] = json!("0-9")), "OK");
}

#[test]
fn preset_reject_13_name_and_description_limits() {
    assert_eq!(with(|v| v["name"] = json!("")), TYPE);
    assert_eq!(with(|v| v["name"] = json!("é".repeat(121))), TYPE);
    assert_eq!(with(|v| v["name"] = json!("é".repeat(120))), "OK"); // characters, not bytes
    assert_eq!(with(|v| v["description"] = json!("x".repeat(501))), TYPE);
    assert_eq!(with(|v| v["description"] = json!("x".repeat(500))), "OK");
    assert_eq!(with(|v| v["description"] = json!("")), "OK");
    assert_eq!(with(|v| v["template"] = json!({"id": ""})), TYPE);
    assert_eq!(
        with(|v| v["template"] = json!({"id": "t".repeat(129)})),
        TYPE
    );
    assert_eq!(
        with(|v| v["template"] = json!({"id": "t".repeat(128)})),
        "OK"
    );
}

#[test]
fn preset_reject_14_timestamps() {
    let t = "E-PRESET-TIME";
    for bad in [
        "2026-11-16",
        "2026-11-16T10:00:00",
        "2026-11-16T10:00:00+00:00",
        "2026-11-16T10:00:00.000Z",
        "2026-11-16t10:00:00z",
        "2026-02-30T10:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-11-16T25:00:00Z",
        "2026-11-16T10:61:00Z",
        "2026-11-16T10:00:60Z",
        "yesterday",
        "",
        "２０２６-11-16T10:00:00Z",
    ] {
        assert_eq!(with(|v| v["created"] = json!(bad)), t, "{bad}");
        assert_eq!(with(|v| v["updated"] = json!(bad)), t, "{bad}");
    }
    assert_eq!(with(|v| v["updated"] = json!("2026-11-16T09:59:59Z")), t); // before created
    assert_eq!(with(|v| v["updated"] = json!("2027-01-01T00:00:00Z")), "OK");
    assert_eq!(
        with(|v| {
            v["created"] = json!("2024-02-29T00:00:00Z");
            v["updated"] = json!("2024-02-29T00:00:00Z");
        }),
        "OK"
    );
}

#[test]
fn preset_reject_15_keys() {
    for bad in ["Price", "1x", "_a", "a-b", "a b", "", "é", &"a".repeat(65)] {
        assert_eq!(
            with(|v| v["columns"][0]["key"] = json!(bad)),
            "E-PRESET-KEY",
            "{bad:?}"
        );
    }
    assert_eq!(
        with(|v| v["columns"][0]["key"] = json!("a".repeat(64))),
        "OK"
    );
    assert_eq!(with(|v| v["columns"][0]["key"] = json!("a_1")), "OK");
}

#[test]
fn preset_reject_16_duplicate_keys() {
    assert_eq!(
        with(|v| v["columns"][1]["key"] = json!("sku")),
        "E-PRESET-KEY"
    );
}

#[test]
fn preset_reject_17_column_both_or_neither() {
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"by-header": "A", "index": 0})),
        COLUMN
    );
    assert_eq!(with(|v| v["columns"][0]["column"] = json!({})), COLUMN);
}

#[test]
fn preset_reject_18_header_and_index_range() {
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"by-header": ""})),
        COLUMN
    );
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"by-header": "   "})),
        COLUMN
    );
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"by-header": "x".repeat(257)})),
        COLUMN
    );
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"by-header": "x".repeat(256)})),
        "OK"
    );
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"index": 1024})),
        COLUMN
    );
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"index": -1})),
        COLUMN
    );
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"index": i64::MAX})),
        COLUMN
    );
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"index": 1023})),
        "OK"
    );
    assert_eq!(
        with(|v| v["columns"][0]["column"] = json!({"index": 0})),
        "OK"
    );
    // Index references are valid whatever source.header says (F2-013).
    assert_eq!(
        with(|v| {
            v["columns"][0]["column"] = json!({"index": 0});
            v["source"]["header"] = json!("present");
        }),
        "OK"
    );
}

#[test]
fn preset_reject_19_kind() {
    for bad in ["Text", "string", "int", "time", "", "counter"] {
        assert_eq!(
            with(|v| v["columns"][0]["kind"] = json!(bad)),
            "E-PRESET-KIND",
            "{bad}"
        );
    }
    for ok in ["text", "number", "boolean", "date"] {
        assert_eq!(with(|v| v["columns"][0]["kind"] = json!(ok)), "OK");
    }
}

#[test]
fn preset_reject_20_locale() {
    let l = "E-PRESET-LOCALE";
    for bad in [
        "pt-br", "PT-BR", "en_US", "EN", "en-us", "pt", "ja", "", "auto ",
    ] {
        assert_eq!(with(|v| v["source"]["locale"] = json!(bad)), l, "{bad:?}");
        assert_eq!(
            with(|v| v["columns"][0]["locale"] = json!(bad)),
            l,
            "{bad:?}"
        );
    }
    for ok in ["en", "en-US", "pt-BR", "de", "fr", "es", "auto"] {
        assert_eq!(with(|v| v["source"]["locale"] = json!(ok)), "OK", "{ok}");
    }
}

#[test]
fn locale_set() {
    // en-US is accepted and written as en; an absent locale is omitted.
    let mut v = base();
    v["source"]["locale"] = json!("en-US");
    let p = MappingPreset::parse(&bytes(&v)).unwrap();
    assert_eq!(p.source.locale, Some(LocaleTag::En));
    assert!(
        String::from_utf8(p.to_bytes())
            .unwrap()
            .contains("\"locale\": \"en\"")
    );
    let plain = MappingPreset::parse(SECTION_8_1.as_bytes()).unwrap();
    assert!(plain.source.locale.is_none());
    assert!(
        !String::from_utf8(plain.to_bytes())
            .unwrap()
            .contains("locale")
    );
}

#[test]
fn auto_locale_is_never_written_by_default() {
    // RR-08: only an explicit `auto` is kept; nothing writes it on its own.
    let p = MappingPreset::new("p", "P");
    let text = String::from_utf8(p.to_bytes()).unwrap();
    assert!(!text.contains("auto") && !text.contains("locale"));
    let mut v = base();
    v["source"]["locale"] = json!("auto");
    let typed = MappingPreset::parse(&bytes(&v)).unwrap();
    assert_eq!(typed.source.locale, Some(LocaleTag::Auto));
}

#[test]
fn preset_reject_21_source_values() {
    for (k, bad) in [
        ("format", json!("pdf")),
        ("format", json!("CSV")),
        ("format", json!("")),
        ("delimiter", json!(":")),
        ("delimiter", json!(",,")),
        ("delimiter", json!("")),
        ("delimiter", json!(" ")),
        ("encoding", json!("latin-9")),
        ("encoding", json!("UTF-8")),
        ("encoding", json!("utf-7")),
        ("encoding", json!("")),
        ("skipRows", json!(1001)),
        ("skipRows", json!(-1)),
        ("ragged", json!("skip")),
        ("header", json!("yes")),
        ("header", json!("Present")),
        ("hiddenRows", json!("hide")),
        ("sheet", json!("")),
        ("sheet", json!("s".repeat(256))),
    ] {
        let code = with(|v| {
            v["source"]["format"] = json!("any");
            v["source"][k] = bad.clone();
        });
        assert_eq!(code, SOURCE, "{k}={bad}");
    }
    let ok = |k: &str, val: Value| {
        with(|v| {
            v["source"]["format"] = json!("any");
            v["source"][k] = val;
        })
    };
    assert_eq!(ok("delimiter", json!("\t")), "OK");
    assert_eq!(ok("delimiter", json!("|")), "OK");
    assert_eq!(ok("delimiter", json!(";")), "OK");
    assert_eq!(ok("encoding", json!("windows-1252")), "OK");
    assert_eq!(ok("encoding", json!("iso-8859-1")), "OK");
    assert_eq!(ok("skipRows", json!(1000)), "OK");
    assert_eq!(ok("sheet", json!("s".repeat(255))), "OK");
    assert_eq!(ok("header", json!("auto")), "OK");
    assert_eq!(ok("ragged", json!("pad")), "OK");
    assert_eq!(ok("hiddenRows", json!("skip")), "OK");
    for f in ["any", "csv", "tsv", "xlsx", "ods", "json", "ndjson"] {
        assert_eq!(with(|v| v["source"] = json!({"format": f})), "OK", "{f}");
    }
}

#[test]
fn preset_reject_22_source_option_conflicts() {
    let conflict = |fmt: &str, k: &str, val: Value| {
        with(|v| {
            v["source"] = json!({"format": fmt});
            v["source"][k] = val;
        })
    };
    assert_eq!(conflict("csv", "sheet", json!("S")), SOURCE);
    assert_eq!(conflict("tsv", "sheet", json!("S")), SOURCE);
    assert_eq!(conflict("json", "sheet", json!("S")), SOURCE);
    assert_eq!(conflict("xlsx", "delimiter", json!(",")), SOURCE);
    assert_eq!(conflict("ods", "delimiter", json!(",")), SOURCE);
    assert_eq!(conflict("xlsx", "encoding", json!("utf-8")), SOURCE);
    assert_eq!(conflict("json", "encoding", json!("utf-8")), SOURCE);
    assert_eq!(conflict("ndjson", "delimiter", json!(";")), SOURCE);
    assert_eq!(conflict("xlsx", "ragged", json!("pad")), SOURCE);
    assert_eq!(conflict("csv", "hiddenRows", json!("skip")), SOURCE);
    // The same options are fine with a format they make sense for, or `any`.
    assert_eq!(conflict("xlsx", "sheet", json!("S")), "OK");
    assert_eq!(conflict("ods", "hiddenRows", json!("skip")), "OK");
    assert_eq!(conflict("csv", "delimiter", json!(";")), "OK");
    assert_eq!(conflict("any", "sheet", json!("S")), "OK");
    assert_eq!(conflict("any", "delimiter", json!(";")), "OK");
}

fn binding_with_aliases(i: usize, n: usize) -> Value {
    let aliases: Vec<String> = (0..n).map(|j| format!("alias {i} x{j}")).collect();
    json!({"key": format!("k{i}"), "column": {"index": i}, "trim": false, "aliases": aliases})
}

#[test]
fn preset_reject_23_limits() {
    let many = |n: usize| -> Value {
        Value::Array((0..n).map(|i| json!({"key": format!("k{i}"), "column": {"index": i % 1024}, "trim": false})).collect())
    };
    assert_eq!(with(|v| v["columns"] = many(512)), "OK");
    assert_eq!(with(|v| v["columns"] = many(513)), LIMIT);
    assert_eq!(
        with(|v| v["columns"] = json!([binding_with_aliases(0, 64)])),
        "OK"
    );
    assert_eq!(
        with(|v| v["columns"] = json!([binding_with_aliases(0, 65)])),
        LIMIT
    );
    let ig = |n: usize| Value::Array((0..n).map(|i| json!(format!("h{i}"))).collect());
    assert_eq!(with(|v| v["ignore"] = ig(512)), "OK");
    assert_eq!(with(|v| v["ignore"] = ig(513)), LIMIT);
    // 4,096 strings in total: 64 bindings with 63 aliases each is 64 + 4032 = 4096.
    let cols =
        |n: usize, per: usize| Value::Array((0..n).map(|i| binding_with_aliases(i, per)).collect());
    assert_eq!(with(|v| v["columns"] = cols(64, 63)), "OK");
    assert_eq!(with(|v| v["columns"] = cols(64, 64)), LIMIT);
    assert_eq!(
        with(|v| {
            v["columns"] = cols(64, 63);
            v["ignore"] = json!(["x"]);
        }),
        LIMIT
    );
    // A string over its length limit.
    assert_eq!(
        with(|v| v["columns"][0]["aliases"] = json!(["a".repeat(257)])),
        LIMIT
    );
    assert_eq!(
        with(|v| v["columns"][0]["aliases"] = json!(["a".repeat(256)])),
        "OK"
    );
    assert_eq!(with(|v| v["ignore"] = json!(["a".repeat(257)])), LIMIT);
    assert_eq!(with(|v| v["ignore"] = json!(["a".repeat(256)])), "OK");
    assert_eq!(with(|v| v["columns"][0]["aliases"] = json!([""])), TYPE);
    assert_eq!(with(|v| v["columns"][0]["aliases"] = json!(["  - "])), TYPE); // blank once normalised
}

#[test]
fn preset_reject_24_control_bidi_and_zero_width_characters() {
    let bad_chars = [
        '\u{0}', '\u{1}', '\u{8}', '\n', '\r', '\t', '\u{1B}', '\u{7F}', '\u{85}', '\u{9F}',
        '\u{202A}', '\u{202E}', '\u{2066}', '\u{2069}', '\u{2028}', '\u{2029}', '\u{FEFF}',
    ];
    for c in bad_chars {
        let s = format!("a{c}b");
        let places: [(&str, Mutator<'_>); 9] = [
            ("name", Box::new(|v| v["name"] = json!(s))),
            ("description", Box::new(|v| v["description"] = json!(s))),
            (
                "by-header",
                Box::new(|v| v["columns"][0]["column"] = json!({"by-header": s})),
            ),
            (
                "alias",
                Box::new(|v| v["columns"][0]["aliases"] = json!([s])),
            ),
            ("ignore", Box::new(|v| v["ignore"] = json!([s]))),
            (
                "sheet",
                Box::new(|v| {
                    v["source"] = json!({"format": "xlsx", "sheet": s});
                }),
            ),
            ("template", Box::new(|v| v["template"] = json!({"id": s}))),
            (
                "sig",
                Box::new(|v| {
                    v["signature"] =
                        json!({"columns": 1, "headers": [s], "fingerprint": fingerprint(["x"])})
                }),
            ),
            ("id", Box::new(|v| v["id"] = json!(s))),
        ];
        for (name, f) in places {
            let code = with(f);
            // `id` has its own pattern; everything else is the text rule.
            let want = if name == "id" { "E-PRESET-ID" } else { TEXT };
            assert_eq!(code, want, "{name} U+{:04X}", c as u32);
        }
    }
    // Printable text outside those classes is fine, including a lone ZWJ in a script.
    assert_eq!(with(|v| v["name"] = json!("日本語 – ñ ‍")), "OK");
}

#[test]
fn preset_reject_25_alias_duplicates() {
    let a = "E-PRESET-ALIAS-DUPLICATE";
    // Alias equal to another binding's alias.
    assert_eq!(
        with(|v| {
            v["columns"][0]["aliases"] = json!(["Título"]);
            v["columns"][1]["aliases"] = json!(["titulo"]);
        }),
        a
    );
    // Alias equal (normalised) to another binding's header.
    assert_eq!(with(|v| v["columns"][0]["aliases"] = json!(["NAME"])), a);
    assert_eq!(
        with(|v| v["columns"][1]["aliases"] = json!(["s-k-u"])),
        "OK"
    );
    assert_eq!(with(|v| v["columns"][1]["aliases"] = json!(["sku"])), a);
    // The same alias on one binding's own header is redundant, not a duplicate.
    assert_eq!(
        with(|v| v["columns"][0]["aliases"] = json!(["sku", "Sku"])),
        "OK"
    );
    // Two bindings may share a header (one column feeding two keys).
    assert_eq!(
        with(|v| v["columns"][1]["column"] = json!({"by-header": "SKU"})),
        "OK"
    );
}

#[test]
fn preset_reject_26_signature_mismatch() {
    let m = "E-PRESET-SIGNATURE-MISMATCH";
    let fp = fingerprint(["sku", "name"]);
    let sig =
        |cols: i64, hs: Value, f: &str| json!({"columns": cols, "headers": hs, "fingerprint": f});
    assert_eq!(
        with(|v| v["signature"] = sig(2, json!(["sku", "name"]), &fp)),
        "OK"
    );
    assert_eq!(
        with(|v| v["signature"] = sig(3, json!(["sku", "name"]), &fp)),
        m
    );
    assert_eq!(
        with(|v| v["signature"] = sig(1, json!(["sku", "name"]), &fp)),
        m
    );
    assert_eq!(
        with(|v| v["signature"] = sig(2, json!(["sku", "nome"]), &fp)),
        m
    );
    assert_eq!(
        with(|v| v["signature"] = sig(2, json!(["name", "sku"]), &fp)),
        m
    );
    let zero = format!("sha256:{}", "0".repeat(64));
    assert_eq!(
        with(|v| v["signature"] = sig(2, json!(["sku", "name"]), &zero)),
        m
    );
    // Limits of the signature itself.
    assert_eq!(with(|v| v["signature"] = sig(1025, json!([]), &fp)), TYPE);
    assert_eq!(with(|v| v["signature"] = sig(-1, json!([]), &fp)), TYPE);
    let long = json!(["h".repeat(129)]);
    assert_eq!(with(|v| v["signature"] = sig(1, long.clone(), &fp)), LIMIT);
    let too_many = Value::Array(vec![json!("h"); 1025]);
    assert_eq!(
        with(|v| v["signature"] = sig(1024, too_many.clone(), &fp)),
        LIMIT
    );
    let empty_fp = fingerprint(Vec::<String>::new());
    assert_eq!(
        with(|v| v["signature"] = sig(0, json!([]), &empty_fp)),
        "OK"
    );
}

#[test]
fn preset_reject_27_variables_digest_format() {
    let good = format!("sha256:{}", "a".repeat(64));
    assert_eq!(
        with(|v| v["template"] = json!({"id": "t", "variablesDigest": good})),
        "OK"
    );
    for bad in [
        "".to_owned(),
        "sha256:".to_owned(),
        format!("sha256:{}", "a".repeat(63)),
        format!("sha256:{}", "a".repeat(65)),
        format!("sha256:{}", "A".repeat(64)),
        format!("SHA256:{}", "a".repeat(64)),
        format!("sha256:{}", "g".repeat(64)),
        "a".repeat(64),
        format!("sha1:{}", "a".repeat(40)),
    ] {
        assert_eq!(
            with(|v| v["template"] = json!({"id": "t", "variablesDigest": bad})),
            TYPE,
            "{bad}"
        );
    }
    assert_eq!(
        with(|v| v["template"] = json!({"id": "t", "variablesDigest": 5})),
        TYPE
    );
}

#[test]
fn preset_reject_29_path_url_regex_script_text_is_data() {
    // Accepted as data and only compared, never evaluated or fetched (row 29).
    let nasty = [
        "a/b",
        "{{x}}",
        "${HOME}",
        "$(touch /tmp/pwned)",
        "`id`",
        "../../etc/passwd",
        "/etc/passwd",
        "C:\\Windows\\win.ini",
        "https://example.com/x?y=1",
        "file:///etc/passwd",
        "http://127.0.0.1:1/",
        "^(a+)+$",
        ".*",
        "<script>alert(1)</script>",
        "=cmd|' /C calc'!A0",
        "javascript:alert(1)",
        "'; DROP TABLE presets;--",
        "%s%s%s%n",
    ];
    let marker = std::env::temp_dir().join("reyin-data-must-not-exist");
    let _ = std::fs::remove_file(&marker);
    for h in nasty {
        let mut v = base();
        v["columns"][0]["column"] = json!({"by-header": h});
        v["columns"][0]["aliases"] = json!([format!("alias for {h}")]);
        v["ignore"] = json!([h]);
        v["name"] = json!(h);
        let p = MappingPreset::parse(&bytes(&v)).unwrap_or_else(|e| panic!("{h}: {e}"));
        // Kept verbatim, written back escaped, parsed back identical.
        assert_eq!(
            p.mapping.bindings[0].column,
            ColumnRef::ByHeader(h.to_owned())
        );
        assert_eq!(p.name, h);
        assert_eq!(MappingPreset::parse(&p.to_bytes()).unwrap(), p);
    }
    assert!(!marker.exists());
}

// ---- charset, source, writing ----------------------------------------------

#[test]
fn charset_roundtrip_and_rejection() {
    for (name, c) in [
        ("any_printable", Charset::AnyPrintable),
        ("latin", Charset::Latin),
        ("ascii_printable", Charset::AsciiPrintable),
        ("letters_digits_space", Charset::LettersDigitsSpace),
    ] {
        let mut v = base();
        v["columns"][0]["charset"] = json!(name);
        let p = MappingPreset::parse(&bytes(&v)).unwrap();
        assert_eq!(p.mapping.bindings[0].charset, Some(c));
        let out = String::from_utf8(p.to_bytes()).unwrap();
        assert!(
            out.contains(&format!("\"trim\": false, \"charset\": \"{name}\" }}")),
            "{out}"
        );
        assert_eq!(MappingPreset::parse(out.as_bytes()).unwrap(), p);
    }
    for bad in ["Latin", "LATIN", "ascii", "any", "", "utf8", "latin1"] {
        assert_eq!(
            with(|v| v["columns"][0]["charset"] = json!(bad)),
            "E-PRESET-CHARSET",
            "{bad}"
        );
    }
    assert_eq!(with(|v| v["columns"][0]["charset"] = json!(1)), TYPE);
}

#[test]
fn charset_absent_means_any_printable_and_stays_absent() {
    let p = MappingPreset::parse(SECTION_8_1.as_bytes()).unwrap();
    assert!(p.mapping.bindings.iter().all(|b| b.charset.is_none()));
    assert!(!String::from_utf8(p.to_bytes()).unwrap().contains("charset"));
}

#[test]
fn source_options_round_trip() {
    let mut v = base();
    v["source"] = json!({
        "format": "any", "encoding": "windows-1252", "delimiter": "\t", "sheet": "Folha 1",
        "header": "absent", "skipRows": 3, "locale": "de", "ragged": "pad", "hiddenRows": "skip"
    });
    let p = MappingPreset::parse(&bytes(&v)).unwrap();
    assert_eq!(p.source.delimiter, Some(Delimiter::Tab));
    assert_eq!(p.source.delimiter.unwrap().as_byte(), b'\t');
    assert_eq!(p.source.header, HeaderMode::Absent);
    assert_eq!(p.source.skip_rows, 3);
    assert_eq!(p.source.ragged, RaggedMode::Pad);
    assert_eq!(p.source.format, None);
    let out = p.to_bytes();
    let text = String::from_utf8(out.clone()).unwrap();
    assert!(text.contains("\"format\": \"any\"") && text.contains("\"delimiter\": \"\\t\""));
    assert_eq!(MappingPreset::parse(&out).unwrap(), p);
    assert_eq!(MappingPreset::parse(&out).unwrap().to_bytes(), out);
}

#[test]
fn empty_columns_ok() {
    let p = MappingPreset::parse(&bytes(&{
        let mut v = base();
        v["columns"] = json!([]);
        v
    }))
    .unwrap();
    assert!(p.mapping.bindings.is_empty());
    assert!(
        String::from_utf8(p.to_bytes())
            .unwrap()
            .contains("\"columns\": []")
    );
}

#[test]
fn preset_has_no_row_data() {
    // F2-044: a preset built from a table carries headers, never cell values.
    let sample = "SECRET-CELL-VALUE-12345";
    let sig = Signature::from_headers(["SKU", "Name"]);
    let mut p = MappingPreset::new("p", "P");
    p.signature = Some(sig);
    p.mapping = ColumnMapping::new(vec![ColumnBinding::new(
        "sku",
        ColumnRef::ByHeader("SKU".into()),
    )]);
    assert!(!String::from_utf8(p.to_bytes()).unwrap().contains(sample));
}

#[test]
fn in_memory_presets_are_validated_before_they_are_written() {
    let mut p = MappingPreset::new("Bad Id", "x");
    assert_eq!(p.validate().unwrap_err().code(), "E-PRESET-ID");
    p.id = "ok".into();
    p.name = String::new();
    assert_eq!(p.validate().unwrap_err().code(), TYPE);
    p.name = "n\u{0}".into();
    assert_eq!(p.validate().unwrap_err().code(), TEXT);
    p.name = "n".into();
    p.mapping = ColumnMapping::new(vec![ColumnBinding::new("Bad", ColumnRef::Index(0))]);
    assert_eq!(p.validate().unwrap_err().code(), "E-PRESET-KEY");
    p.mapping = ColumnMapping::new(vec![ColumnBinding::new("ok", ColumnRef::Index(5000))]);
    assert_eq!(p.validate().unwrap_err().code(), COLUMN);
    p.mapping = ColumnMapping::default();
    p.template = Some(TemplateRef::new("t", Some("md5:zz".into())));
    assert_eq!(p.validate().unwrap_err().code(), TYPE);
}

#[test]
fn errors_carry_a_pointer_and_never_much_file_text() {
    let mut v = base();
    v["columns"][1]["key"] =
        json!("Bad Key With Spaces And A Very Long Tail That Goes On And On Forever And Ever");
    let e = MappingPreset::parse(&bytes(&v)).unwrap_err();
    assert_eq!(e.code(), "E-PRESET-KEY");
    assert_eq!(e.pointer(), "/columns/1/key");
    assert!(!e.to_string().contains("Tail"));
    // Hostile content of every shape yields short messages.
    for s in ["\u{202E}evil", &"x".repeat(100_000)] {
        let mut v = base();
        v["name"] = json!(s);
        if let Err(e) = MappingPreset::parse(&bytes(&v)) {
            assert!(
                e.to_string().chars().count() <= 200,
                "{}",
                e.to_string().len()
            );
        }
    }
}

// ---- migration -------------------------------------------------------------

type Mutator<'a> = Box<dyn Fn(&mut Value) + 'a>;

fn ctx() -> MigrateCtx {
    MigrateCtx::new("legacy-1", "Imported mapping", "2026-11-16T10:00:00Z")
}

fn shared_vectors() -> Value {
    let text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/mapping-vectors.json"),
    )
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn migrate_vectors_m01_to_m03() {
    // M-01 (section 8.3), M-02 (empty) and M-03 (index only), from the shared vectors file.
    for v in shared_vectors()["migrate"].as_array().unwrap() {
        let c = &v["ctx"];
        let ctx = MigrateCtx::new(
            c["id"].as_str().unwrap(),
            c["name"].as_str().unwrap(),
            c["now"].as_str().unwrap(),
        );
        let p = MappingPreset::migrate(v["input"].as_str().unwrap().as_bytes(), &ctx).unwrap();
        assert_eq!(
            p.to_bytes(),
            v["expectBytes"].as_str().unwrap().as_bytes(),
            "{}",
            v["id"]
        );
        // The migrated file is a valid version 1 file.
        assert_eq!(
            MappingPreset::parse(&p.to_bytes()).unwrap(),
            p,
            "{}",
            v["id"]
        );
    }
}

#[test]
fn parse_vectors_p01_p04_p05() {
    for v in shared_vectors()["parse"].as_array().unwrap() {
        let input = v["input"].as_str().unwrap().as_bytes();
        match v.get("expectCode") {
            Some(code) => {
                assert_eq!(
                    MappingPreset::parse(input).unwrap_err().code(),
                    code.as_str().unwrap(),
                    "{}",
                    v["id"]
                );
            }
            None => {
                let p = MappingPreset::parse(input).unwrap();
                assert_eq!(
                    p.to_bytes(),
                    v["expectBytes"].as_str().unwrap().as_bytes(),
                    "{}",
                    v["id"]
                );
            }
        }
    }
}

#[test]
fn migrate_invents_nothing() {
    let p = MappingPreset::migrate(br#"[{"key":"a","column":{"by-header":"A"}}]"#, &ctx()).unwrap();
    assert!(p.template.is_none() && p.signature.is_none() && p.source.locale.is_none());
    assert!(p.description.is_none() && p.ignore.is_empty());
    let b = &p.mapping.bindings[0];
    assert!(
        b.kind.is_none()
            && b.locale.is_none()
            && !b.trim
            && b.aliases.is_empty()
            && b.charset.is_none()
    );
    assert_eq!(p.source.format, None);
}

#[test]
fn migrate_is_strict_about_v0_too() {
    let m = |b: &str| match MappingPreset::migrate(b.as_bytes(), &ctx()) {
        Ok(_) => "OK".to_owned(),
        Err(e) => e.code().to_owned(),
    };
    assert_eq!(
        m(r#"[{"key":"a","column":{"index":0},"trim":true}]"#),
        "E-PRESET-FIELD-UNKNOWN"
    );
    assert_eq!(
        m(r#"[{"key":"a","column":{"index":0},"kind":"date"}]"#),
        "E-PRESET-KIND"
    );
    assert_eq!(m(r#"[{"key":"A","column":{"index":0}}]"#), "E-PRESET-KEY");
    assert_eq!(
        m(r#"[{"key":"a","column":{"index":0}},{"key":"a","column":{"index":1}}]"#),
        "E-PRESET-KEY"
    );
    assert_eq!(
        m(r#"[{"key":"a","column":{"index":0,"by-header":"x"}}]"#),
        COLUMN
    );
    assert_eq!(m(r#"[{"key":"a","column":{"index":-1}}]"#), COLUMN);
    assert_eq!(m(r#"[{"key":"a"}]"#), "E-PRESET-FIELD-MISSING");
    assert_eq!(m(r#"[1]"#), TYPE);
    assert_eq!(m(r#"[{"key":"a","key":"b","column":{"index":0}}]"#), SYNTAX);
    assert_eq!(m(r#"[] []"#), SYNTAX);
    assert_eq!(m(r#""x""#), SYNTAX);
    let many = format!(
        "[{}]",
        (0..513)
            .map(|i| format!(r#"{{"key":"k{i}","column":{{"index":0}}}}"#))
            .collect::<Vec<_>>()
            .join(",")
    );
    assert_eq!(m(&many), LIMIT);
    // A version 1 file migrates as itself; a newer one is still rejected.
    assert_eq!(m(SECTION_8_1), "OK");
    assert_eq!(
        m(&SECTION_8_1.replace("\"version\": 1", "\"version\": 2")),
        "E-PRESET-VERSION-NEWER"
    );
}

#[test]
fn migrate_checks_its_context() {
    let m = |c: MigrateCtx| {
        MappingPreset::migrate(b"[]", &c)
            .unwrap_err()
            .code()
            .to_owned()
    };
    assert_eq!(
        m(MigrateCtx::new("../x", "n", "2026-11-16T10:00:00Z")),
        "E-PRESET-ID"
    );
    assert_eq!(m(MigrateCtx::new("ok", "", "2026-11-16T10:00:00Z")), TYPE);
    assert_eq!(
        m(MigrateCtx::new("ok", "n\u{1}", "2026-11-16T10:00:00Z")),
        TEXT
    );
    assert_eq!(m(MigrateCtx::new("ok", "n", "now")), "E-PRESET-TIME");
    assert_eq!(
        m(MigrateCtx::new(
            "ok",
            "n".repeat(121),
            "2026-11-16T10:00:00Z"
        )),
        TYPE
    );
}

// ---- property tests --------------------------------------------------------

fn arb_preset() -> impl Strategy<Value = MappingPreset> {
    let binding = (
        "[a-z][a-z0-9_]{0,10}",
        prop_oneof![
            "h[A-Za-z0-9 ]{1,20}".prop_map(ColumnRef::ByHeader),
            (0usize..1024).prop_map(ColumnRef::Index)
        ],
        proptest::option::of(prop_oneof![
            Just(reyin_data::CellKind::Text),
            Just(reyin_data::CellKind::Number),
            Just(reyin_data::CellKind::Boolean),
            Just(reyin_data::CellKind::Date)
        ]),
        proptest::option::of(prop_oneof![
            Just(LocaleTag::En),
            Just(LocaleTag::PtBr),
            Just(LocaleTag::De),
            Just(LocaleTag::Auto)
        ]),
        any::<bool>(),
        proptest::option::of(prop_oneof![
            Just(Charset::AnyPrintable),
            Just(Charset::Latin),
            Just(Charset::AsciiPrintable),
            Just(Charset::LettersDigitsSpace)
        ]),
        proptest::collection::vec("zz[a-z]{1,8} \"é\\\\/", 0..3),
    );
    (
        "[a-z0-9][a-z0-9-]{0,20}",
        "[ -~é日]{1,40}",
        proptest::option::of("[ -~é]{0,60}"),
        proptest::collection::btree_map("[a-z][a-z0-9_]{0,10}", binding, 0..8),
        proptest::collection::vec("[ -~]{0,20}", 0..5),
        prop_oneof![
            Just(None),
            Just(Some(Format::Csv)),
            Just(Some(Format::Xlsx))
        ],
        0u32..=1000,
        proptest::option::of("[a-z0-9-]{1,20}"),
        proptest::collection::vec("[ -~]{0,12}", 0..6),
    )
        .prop_map(|(id, name, desc, binds, ignore, fmt, skip, tpl, sig)| {
            let mut p = MappingPreset::new(id, name);
            p.description = desc;
            p.source.format = fmt;
            p.source.skip_rows = skip;
            p.ignore = ignore;
            p.template = tpl.map(|t| TemplateRef::new(t, None));
            if !sig.is_empty() {
                p.signature = Some(Signature::from_headers(&sig));
            }
            let mut out = Vec::new();
            for (key, (_, col, kind, loc, trim, cs, aliases)) in binds {
                let mut b = ColumnBinding::new(key, col);
                b.kind = kind;
                b.locale = loc;
                b.trim = trim;
                b.charset = cs;
                b.aliases = aliases;
                out.push(b);
            }
            // Aliases carry a per-binding prefix so none is shared between bindings.
            for (i, b) in out.iter_mut().enumerate() {
                for a in &mut b.aliases {
                    *a = format!("q{i} {a}");
                }
            }
            p.mapping = ColumnMapping::new(out);
            p
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn never_panics_on_any_bytes(data in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let ctx = ctx();
        for r in [MappingPreset::parse(&data), MappingPreset::migrate(&data, &ctx)] {
            if let Err(e) = r {
                prop_assert!(e.code().starts_with("E-PRESET-"));
                prop_assert!(e.to_string().chars().count() < 400);
            }
        }
    }

    #[test]
    fn valid_presets_round_trip_canonically(p in arb_preset()) {
        // Skip the rare generated value that is invalid (an alias normalising
        // to nothing, say): the property is about what parses.
        if p.validate().is_ok() {
            let b = p.to_bytes();
            let again = MappingPreset::parse(&b).unwrap();
            prop_assert_eq!(again.to_bytes(), b);
            prop_assert_eq!(&again, &p);
        }
    }

    #[test]
    fn mutated_files_never_panic_and_stay_canonical(
        p in arb_preset(), at in 0usize..4096, byte in any::<u8>(), cut in 0usize..4096,
    ) {
        let mut b = p.to_bytes();
        if !b.is_empty() {
            let i = at % b.len();
            b[i] = byte;
            b.truncate(b.len().saturating_sub(cut % 8));
        }
        if let Ok(q) = MappingPreset::parse(&b) {
            let c = q.to_bytes();
            prop_assert_eq!(MappingPreset::parse(&c).unwrap().to_bytes(), c);
        }
    }
}

#[test]
fn defaults_are_the_documented_ones() {
    let p = MappingPreset::new("p", "P");
    assert_eq!(p.source.header, HeaderMode::Present);
    assert_eq!(p.source.ragged, RaggedMode::Error);
    assert_eq!(p.source.hidden_rows, HiddenRows::Keep);
    assert_eq!(p.source.skip_rows, 0);
    assert!(p.validate().is_ok());
}
