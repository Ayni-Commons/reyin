//! JSON and NDJSON conformance vectors of spec F1 section 9.
#![cfg(feature = "json")]
#![allow(clippy::unwrap_used)]

mod common;

use common::{codes, diag, fixture, read_bytes, texts};
use reyin_data::{DataError, EncodingLabel, Format, ReadOptions, Source, SourceKind, Table, read};

fn json(bytes: &[u8]) -> Result<Table, DataError> {
    read_bytes(Format::Json, bytes)
}

fn ndjson(bytes: &[u8]) -> Result<Table, DataError> {
    read_bytes(Format::Ndjson, bytes)
}

fn issue_codes(t: &Table) -> Vec<(u64, String)> {
    t.rows
        .iter()
        .flat_map(|r| r.issues.iter().map(|i| (r.origin.row_no(), i.code.clone())))
        .collect()
}

#[test]
fn json_shape_variants() {
    let a = json(&fixture("json/array-flat.json")).unwrap();
    let b = json(&fixture("json/records-wrapper.json")).unwrap();
    assert_eq!(a.headers, b.headers);
    assert_eq!(texts(&a), texts(&b));
    for (f, ok) in [
        ("json/top-level-scalar.json", false),
        ("json/array-of-arrays.json", false),
    ] {
        let e = json(&fixture(f)).err().unwrap();
        assert_eq!(e.code(), "E-JSON-SHAPE", "{f} {ok}");
    }
    for bad in [
        &b"\"x\""[..],
        b"null",
        b"true",
        b"{}",
        b"{\"other\":[]}",
        b"{\"records\":5}",
    ] {
        let e = json(bad).err().unwrap();
        assert!(
            matches!(e.code(), "E-JSON-SHAPE" | "E-JSON-SYNTAX"),
            "{bad:?} gave {}",
            e.code()
        );
    }
    assert_eq!(
        json(b"{\"records\":[],\"records\":[]}")
            .err()
            .unwrap()
            .code(),
        "E-JSON-DUPLICATE-KEY"
    );
    // Other top-level keys are ignored.
    assert_eq!(
        json(b"{\"meta\":{\"a\":[1]},\"records\":[{\"a\":1}]}")
            .unwrap()
            .rows
            .len(),
        1
    );
    assert!(json(b"[]").unwrap().rows.is_empty());
}

#[test]
fn json_union_headers_in_first_appearance_order() {
    let t = json(&fixture("json/union-keys.json")).unwrap();
    assert_eq!(t.headers, ["sku", "name", "price", "date"]);
    assert_eq!(
        texts(&t),
        [
            ["A-100", "Ana Example", "", ""],
            ["B-200", "", "3.00", ""],
            ["C-300", "", "", "2026-01-07"]
        ]
    );
    assert_eq!(t.rows[1].cells[1].kind, SourceKind::Empty);
}

#[test]
fn json_nested_rejected_per_record() {
    let t = json(&fixture("json/nested.json")).unwrap();
    assert_eq!(
        issue_codes(&t),
        [(1, "E-JSON-NESTED".into()), (2, "E-JSON-NESTED".into())]
    );
    assert_eq!(
        t.rows[2].cells[0].text, "C-300",
        "the rest is still returned"
    );
    // A non-object record after the first.
    let t = json(b"[{\"a\":1},5,[1],{\"a\":2}]").unwrap();
    assert_eq!(issue_codes(&t).len(), 2);
    assert_eq!(t.rows.len(), 4);
}

#[test]
fn json_depth_bomb_stops_at_the_limit() {
    let n = 200_000;
    // Nested values inside a record are classified without being built: a
    // per-record error, whatever the depth, and no stack overflow.
    let bomb = format!("[{{\"a\":{}{}}},{{\"a\":1}}]", "[".repeat(n), "]".repeat(n));
    let t = json(bomb.as_bytes()).unwrap();
    assert_eq!(issue_codes(&t), [(1, "E-JSON-NESTED".into())]);
    assert_eq!(t.rows[1].cells[0].text, "1");
    // A bomb as the first element is an array of arrays: wrong shape, skipped
    // without recursion.
    let arrays = format!("[{}{}]", "[".repeat(n), "]".repeat(n));
    assert_eq!(
        json(arrays.as_bytes()).err().unwrap().code(),
        "E-JSON-SHAPE"
    );
    let e = json(&b"[".repeat(n)).err().unwrap();
    assert_eq!(e.code(), "E-JSON-SYNTAX");
    // An unterminated bomb is a syntax error, found without recursion.
    let open = format!("[{{\"a\":{}", "[".repeat(n));
    assert_eq!(json(open.as_bytes()).err().unwrap().code(), "E-JSON-SYNTAX");
    // As NDJSON lines: per-record errors and the next line is still read.
    let line = format!(
        "{{\"a\":{}{}}}\n{{\"a\":1}}\n",
        "[".repeat(n),
        "]".repeat(n)
    );
    let t = ndjson(line.as_bytes()).unwrap();
    assert_eq!(issue_codes(&t), [(1, "E-JSON-NESTED".into())]);
    assert_eq!(t.rows.len(), 2);
}

#[test]
fn json_duplicate_key_is_a_record_error() {
    let t = json(&fixture("json/duplicate-key.json")).unwrap();
    assert_eq!(issue_codes(&t), [(1, "E-JSON-DUPLICATE-KEY".into())]);
    assert_eq!(t.rows[1].cells[0].text, "C-300");
}

#[test]
fn json_number_literal_kept() {
    let t = json(&fixture("json/big-int.json")).unwrap();
    let c: Vec<(&str, SourceKind)> = t.rows[0]
        .cells
        .iter()
        .map(|c| (c.text.as_str(), c.kind))
        .collect();
    assert_eq!(
        c,
        [
            ("A-100", SourceKind::Text),
            ("9007199254740993", SourceKind::Number),
            ("1.10", SourceKind::Number),
            ("1E+2", SourceKind::Number),
            ("-0", SourceKind::Number),
        ]
    );
}

#[test]
fn json_kinds() {
    let t = json(&fixture("json/null-bool.json")).unwrap();
    let kinds: Vec<SourceKind> = t.rows[0].cells.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            SourceKind::Text,
            SourceKind::Empty,
            SourceKind::Bool,
            SourceKind::Bool,
            SourceKind::Number
        ]
    );
    assert_eq!(t.rows[0].cells[2].text, "true");
    // Escapes and non-BMP text decode.
    let t = json(br#"[{"a":"x\u00e9\n\ud83d\ude00","b":""}]"#).unwrap();
    assert_eq!(t.rows[0].cells[0].text, "x\u{e9}\n\u{1F600}");
    assert_eq!(t.rows[0].cells[1].kind, SourceKind::Empty);
}

#[test]
fn json_encoding_rules() {
    let t = json(&fixture("json/bom.json")).unwrap();
    assert_eq!(t.rows[0].cells[0].text, "A-100");
    assert_eq!(
        json(&fixture("json/utf16.json")).err().unwrap().code(),
        "E-ENC-UNSUPPORTED"
    );
    let e = json(&fixture("json/invalid-utf8.json")).err().unwrap();
    assert_eq!(e.code(), "E-ENC-INVALID");
    assert!(e.to_string().contains("offset 10"), "{e}");
    assert_eq!(json(b"[{\"a\":\"x\0\"}]").err().unwrap().code(), "E-NUL");
    // An escaped NUL decodes to NUL: a record error, never kept as data.
    let t = json(br#"[{"a":"x\u0000"}]"#).unwrap();
    assert_eq!(issue_codes(&t), [(1, "E-NUL".into())]);
    // UTF-8 may be named, nothing else.
    let mut o = ReadOptions::for_format(Format::Json);
    o.encoding = Some(EncodingLabel("utf-8".into()));
    assert!(read(Source::Bytes(b"[]"), &o).is_ok());
    o.encoding = Some(EncodingLabel("windows-1252".into()));
    assert_eq!(
        read(Source::Bytes(b"[]"), &o).err().unwrap().code(),
        "E-ENC-UNSUPPORTED"
    );
}

#[test]
fn json_syntax_errors_are_file_level_and_do_not_echo_content() {
    for bad in [
        &b"[{\"a\":1},]"[..],
        b"[{\"a\":1}",
        b"[{\"a\" 1}]",
        b"[{\"a\":1}] x",
        b"",
    ] {
        let e = json(bad).err().unwrap();
        assert_eq!(e.code(), "E-JSON-SYNTAX", "{bad:?}");
    }
    let e = json(b"[{\"secret-value-here\":}]").err().unwrap();
    assert!(!e.to_string().contains("secret"), "{e}");
}

#[test]
fn ndjson_vectors() {
    let a = ndjson(&fixture("json/ndjson-basic.ndjson")).unwrap();
    let b = ndjson(&fixture("json/ndjson-crlf.ndjson")).unwrap();
    assert_eq!(texts(&a), texts(&b));
    assert_eq!(a.headers, ["sku", "name"]);

    let t = ndjson(&fixture("json/ndjson-blank-lines.ndjson")).unwrap();
    assert_eq!(t.rows.len(), 2);
    assert_eq!(diag(&t, "W-ROW-EMPTY-DROPPED").count, 2);
    // Blank lines still consume row numbers (RR-01).
    assert_eq!(t.rows[1].origin.row_no(), 4);
    assert_eq!(t.rows[1].origin.line, 4);

    let t = ndjson(&fixture("json/ndjson-bad-line.ndjson")).unwrap();
    assert_eq!(issue_codes(&t), [(3, "E-JSON-SYNTAX".into())]);
    assert_eq!(t.rows[2].origin.line, 3);
    assert_eq!(t.rows.len(), 4, "later lines are still read");
    assert_eq!(t.rows[3].cells[0].text, "D-400");

    // A BOM, a missing final newline, trailing garbage and non-objects.
    let t = ndjson(b"\xEF\xBB\xBF{\"a\":1}\n{\"a\":2}").unwrap();
    assert_eq!(t.rows.len(), 2);
    let t = ndjson(b"{\"a\":1} x\n[1]\n5\n").unwrap();
    assert_eq!(
        issue_codes(&t),
        [
            (1, "E-JSON-SYNTAX".into()),
            (2, "E-JSON-NESTED".into()),
            (3, "E-JSON-NESTED".into())
        ]
    );
    assert!(ndjson(b"").unwrap().rows.is_empty());
}

#[test]
fn json_characters_are_flagged_not_changed() {
    // Escaped forms: a raw control character is invalid JSON.
    let t = json(br#"[{"a":"x\u202ey\u0001"}]"#).unwrap();
    assert_eq!(t.rows[0].cells[0].text, "x\u{202e}y\u{1}");
    assert!(codes(&t).contains(&"W-CHAR-BIDI".to_owned()));
    assert!(codes(&t).contains(&"W-CHAR-CONTROL".to_owned()));
}
