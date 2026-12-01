//! Conversion to records (spec C1 section 8, C1-080 to C1-084, C1-122).
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::{by_header, decl, number, required, table, text};
use reyin_data::{
    CellKind, ColumnBinding, ColumnMapping, ColumnRef, DataError, LocaleTag, MappedRecords,
    ValidateOptions, map, validate,
};
use reyin_model::label::{VariableDecl, VariableKind};
use serde_json::{Value, json};

fn trusted() -> ValidateOptions {
    let mut o = ValidateOptions::default();
    o.untrusted = false;
    o
}

/// A trusted source whose file declares the English number convention.
fn trusted_en() -> ValidateOptions {
    let mut o = trusted();
    o.locale = Some(LocaleTag::En);
    o
}

fn mapped(
    t: &reyin_data::Table,
    keys: &[&str],
    decls: &[VariableDecl],
    o: &ValidateOptions,
) -> MappedRecords {
    map(t, &by_header(keys), decls, o).unwrap()
}

#[test]
fn map_valid_rows_in_order() {
    let t = table(
        &["name", "qty", "extra"],
        &[&["a", "1", "x"], &["b", "2", "y"], &["c", "3", "z"]],
    );
    let decls = [decl("name", text(None)), decl("qty", number())];
    let out = mapped(&t, &["name", "qty"], &decls, &trusted());
    assert_eq!(out.records.len(), 3);
    assert_eq!(
        out.records[1],
        json!({"name": "b", "qty": 2}).as_object().unwrap().clone()
    );
    // An unbound column contributes no key.
    assert!(out.records.iter().all(|r| !r.contains_key("extra")));
    let origins: Vec<u64> = out.rows.iter().map(|o| o.row_no()).collect();
    assert_eq!(origins, [1, 2, 3]);
    let pairs: Vec<_> = out
        .valid_records()
        .map(|(o, r)| (o.line, r["name"].clone()))
        .collect();
    assert_eq!(pairs, [(2, json!("a")), (3, json!("b")), (4, json!("c"))]);
    assert!(out.skipped.is_empty());
}

#[test]
fn map_error_rows_skipped_with_origin() {
    let t = table(&["n"], &[&["1"], &["x"], &["3"], &["y"]]);
    let out = mapped(&t, &["n"], &[decl("n", number())], &trusted());
    assert_eq!(out.records.len(), 2);
    let skipped: Vec<(u64, u64)> = out
        .skipped
        .iter()
        .map(|s| (s.row_no, s.origin.line))
        .collect();
    assert_eq!(skipped, [(2, 3), (4, 5)]);
    assert!(
        out.skipped
            .iter()
            .all(|s| s.issues[0].code == "E-NUM-FORMAT")
    );
    // Warnings never drop a row.
    let t = table(&["s"], &[&["  padded  "]]);
    let out = mapped(&t, &["s"], &[decl("s", text(None))], &trusted());
    assert_eq!((out.records.len(), out.skipped.len()), (1, 0));
    assert_eq!(
        out.records[0]["s"], "  padded  ",
        "never altered without trim"
    );
}

#[cfg(feature = "csv")]
#[test]
fn map_rows_partition() {
    // Dropped blank rows leave gaps in the origin: the identity is `row_no`.
    let t = reyin_data::read(
        reyin_data::Source::Bytes(b"n\n1\n\nx\n4\n\n6\n"),
        &reyin_data::ReadOptions::for_format(reyin_data::Format::Csv),
    )
    .unwrap();
    let out = mapped(&t, &["n"], &[decl("n", number())], &trusted());
    let mut all: Vec<u64> = out.rows.iter().map(|o| o.row_no()).collect();
    all.extend(out.skipped.iter().map(|s| s.row_no));
    all.sort_unstable();
    assert_eq!(all, [1, 3, 4, 6]);
    assert_eq!(
        out.records.len() as u64 + out.skipped.len() as u64,
        out.report.rows
    );
    assert_eq!(out.rows.len(), out.records.len());
    // The report and the conversion agree.
    assert_eq!(
        out.report.valid + out.report.with_warnings,
        out.records.len() as u64
    );
    assert_eq!(out.report.with_errors, out.skipped.len() as u64);
}

#[test]
fn map_number_exact_integers() {
    let t = table(
        &["n"],
        &[
            &["9007199254740993"],
            &["9223372036854775807"],
            &["-9223372036854775808"],
            &["9223372036854775808"],
            &["10.0"],
            &["1e3"],
            &["12.5"],
            &["0"],
            &["-3"],
        ],
    );
    let out = mapped(&t, &["n"], &[decl("n", number())], &trusted_en());
    let vals: Vec<&Value> = out.records.iter().map(|r| &r["n"]).collect();
    assert_eq!(vals[0], &json!(9_007_199_254_740_993_i64));
    assert_eq!(vals[1], &json!(i64::MAX));
    assert_eq!(vals[2], &json!(i64::MIN));
    // Beyond i64: an error, never rounded through f64.
    assert_eq!(out.skipped.len(), 1);
    assert_eq!(out.skipped[0].row_no, 4);
    assert_eq!(vals[3], &json!(10));
    assert_eq!(vals[4], &json!(1000));
    assert_eq!(vals[5], &json!(12.5));
    assert!(vals[3].is_i64() && vals[4].is_i64());
}

#[test]
fn map_decimal_precision_note() {
    // F1-071: decimals reach f64 at the end, with the documented precision note.
    let t = table(&["n"], &[&["0.1"], &["123456789.123456789"]]);
    let out = mapped(&t, &["n"], &[decl("n", number())], &trusted_en());
    assert_eq!(out.records[0]["n"], json!(0.1));
    assert_eq!(out.records[1]["n"].as_f64(), Some(123_456_789.123_456_79));
}

#[test]
fn map_number_uses_the_locale() {
    let t = table(&["n"], &[&["1.234,5"], &["1,5"]]);
    let decls = [decl("n", number())];
    let mut o = trusted();
    o.locale = Some(LocaleTag::PtBr);
    let out = mapped(&t, &["n"], &decls, &o);
    assert_eq!(out.records[0]["n"], json!(1234.5));
    assert_eq!(out.records[1]["n"], json!(1.5));
    // Without a locale the comma is not guessed: both rows are refused.
    let out = mapped(&t, &["n"], &decls, &trusted());
    assert!(out.records.is_empty());
    assert_eq!(out.report.columns.len(), 1);
}

#[test]
fn map_date_iso() {
    let t = table(
        &["d"],
        &[
            &["2026-01-31"],
            &["2026-01-31 12:30:15"],
            &["2026-01-31T12:30:15.5"],
            &["2026-01-31T12:30:15.123456789"],
            &["2026-01-31T12:30:15+02:00"],
            &["31/01/2026"],
        ],
    );
    let mut o = trusted();
    o.locale = Some(LocaleTag::PtBr);
    let out = mapped(
        &t,
        &["d"],
        &[decl("d", VariableKind::Date { rule: None })],
        &o,
    );
    let vals: Vec<&str> = out
        .records
        .iter()
        .map(|r| r["d"].as_str().unwrap())
        .collect();
    assert_eq!(vals[0], "2026-01-31");
    assert_eq!(vals[1], "2026-01-31T12:30:15");
    assert_eq!(vals[2], "2026-01-31T12:30:15.500");
    assert_eq!(vals[3], "2026-01-31T12:30:15.123");
    assert_eq!(vals[4], "2026-01-31T12:30:15+02:00");
    assert_eq!(vals[5], "2026-01-31");
}

#[test]
fn map_boolean_and_locale_words() {
    let t = table(&["b"], &[&["Yes"], &["0"], &["sim"], &["maybe"]]);
    let decls = [decl("b", VariableKind::Boolean)];
    let out = mapped(&t, &["b"], &decls, &trusted());
    assert_eq!(out.records.len(), 2);
    assert_eq!(
        (&out.records[0]["b"], &out.records[1]["b"]),
        (&json!(true), &json!(false))
    );
    let mut o = trusted();
    o.locale = Some(LocaleTag::PtBr);
    let out = mapped(&t, &["b"], &decls, &o);
    assert_eq!(out.records.len(), 3);
    assert_eq!(out.skipped[0].row_no, 4);
}

#[test]
fn map_choice_text() {
    let kind = VariableKind::Choice {
        options: vec!["Small".into(), "Large".into()],
    };
    let t = table(&["c"], &[&["Small"], &[" large "], &["Huge"]]);
    let out = mapped(&t, &["c"], &[decl("c", kind)], &trusted());
    // The converted value is the option text, so resolve accepts it.
    assert_eq!(out.records[0]["c"], "Small");
    assert_eq!(out.records[1]["c"], "Large");
    assert_eq!(out.skipped[0].issues[0].code, "E-REC-CHOICE");
    assert_eq!(out.report.by_code["W-REC-CHOICE-CASE"], 1);
}

#[test]
fn map_empty_cells_are_null_and_defaults_stay_with_resolve() {
    let t = table(&["a", "b"], &[&["", ""]]);
    let mut d = required("b", text(None));
    d.default = Some(json!("fallback"));
    let decls = [decl("a", text(None)), d];
    let out = mapped(&t, &["a", "b"], &decls, &trusted());
    assert_eq!(out.records[0]["a"], Value::Null);
    assert_eq!(out.records[0]["b"], Value::Null);
}

#[test]
fn image_cell_url_or_path_refused() {
    let good = format!("sha256:{}", "ab".repeat(32));
    let upper = format!("sha256:{}", "AB".repeat(32));
    let cases = [
        "https://example.com/a.png",
        "http://169.254.169.254/latest",
        "file:///etc/passwd",
        "/etc/passwd",
        "../../a.png",
        "C:\\Users\\a.png",
        "\\\\server\\share\\a.png",
        "data:image/png;base64,AAAA",
        "sha256:xyz",
        "label.png",
    ];
    let mut rows: Vec<Vec<&str>> = cases.iter().map(|c| vec![*c]).collect();
    rows.push(vec![good.as_str()]);
    rows.push(vec![upper.as_str()]);
    let slices: Vec<&[&str]> = rows.iter().map(Vec::as_slice).collect();
    let t = table(&["img"], &slices);
    let decls = [decl("img", VariableKind::Image)];
    for untrusted in [true, false] {
        let mut o = ValidateOptions::default();
        o.untrusted = untrusted;
        let mut set = BTreeSet::new();
        set.insert(good.clone());
        o.known_images = Some(Arc::new(set));
        let out = mapped(&t, &["img"], &decls, &o);
        // Every path and URL is an error whatever the trust, and only a known
        // hash is converted; the hash text is canonical lower case.
        assert_eq!(out.skipped.len(), cases.len());
        assert!(
            out.skipped
                .iter()
                .all(|s| s.issues[0].code == "E-REC-IMAGE")
        );
        assert_eq!(out.records.len(), 2);
        assert_eq!(out.records[0]["img"], json!(good));
        assert_eq!(out.records[1]["img"], json!(good));
    }
    // Nothing in the report names the path.
    let out = mapped(&t, &["img"], &decls, &ValidateOptions::default());
    let json = serde_json::to_string(&out.report).unwrap();
    assert!(!json.contains("passwd") && !json.contains("169.254"));
}

#[test]
fn map_qr_variable_text_cell_rejected() {
    let t = table(&["q"], &[&["https://example.com"]]);
    let e = map(
        &t,
        &by_header(&["q"]),
        &[decl("q", VariableKind::Qr)],
        &trusted(),
    )
    .unwrap_err();
    assert_eq!(e.code(), "E-MAP-UNMAPPABLE");
    // The QR code is fed by a Text variable bound to a Text element (closes V-C1-2).
    let out = mapped(&t, &["q"], &[decl("q", text(None))], &trusted());
    assert_eq!(out.records[0]["q"], "https://example.com");
}

#[test]
fn kind_comes_from_the_declaration() {
    let t = table(&["n"], &[&["5"]]);
    let decls = [decl("n", number())];
    let mut m = by_header(&["n"]);
    m.bindings[0].kind = Some(CellKind::Number);
    assert_eq!(map(&t, &m, &decls, &trusted()).unwrap().records[0]["n"], 5);
    m.bindings[0].kind = Some(CellKind::Boolean);
    assert!(matches!(
        map(&t, &m, &decls, &trusted()).unwrap_err(),
        DataError::Mapping(_)
    ));
}

#[test]
fn map_flags_secrets() {
    let t = table(&["name", "pw"], &[&["a", ""], &["b", ""]]);
    let decls = [
        decl("name", text(None)),
        decl("pw", VariableKind::Secret { multiline: false }),
    ];
    // Bound but every cell empty: no record holds a secret value.
    let out = mapped(&t, &["name", "pw"], &decls, &trusted());
    assert!(!out.contains_secrets);
    let t = table(&["name", "pw"], &[&["a", ""], &["b", "hunter2"]]);
    let out = mapped(&t, &["name", "pw"], &decls, &trusted());
    assert!(out.contains_secrets);
    // A secret column that is not bound is never read.
    let out = mapped(&t, &["name"], &decls, &trusted());
    assert!(!out.contains_secrets);
    assert!(out.records.iter().all(|r| !r.contains_key("pw")));
    // A skipped row's secret counts too: the table held it.
    let t = table(&["n", "pw"], &[&["x", "hunter2"]]);
    let decls = [
        decl("n", number()),
        decl("pw", VariableKind::Secret { multiline: false }),
    ];
    let out = mapped(&t, &["n", "pw"], &decls, &trusted());
    assert!(out.records.is_empty() && out.contains_secrets);
    // Debug never prints values.
    let dbg = format!("{out:?}");
    assert!(!dbg.contains("hunter2") && dbg.contains("redacted"));
}

#[test]
fn untrusted_marks_the_output() {
    let t = table(&["s"], &[&["a"]]);
    let decls = [decl("s", text(None))];
    assert!(mapped(&t, &["s"], &decls, &ValidateOptions::default()).untrusted_values);
    assert!(!mapped(&t, &["s"], &decls, &trusted()).untrusted_values);
}

#[test]
fn map_carries_source_header_and_mapping_digest() {
    let mut t = table(&["a", "b"], &[&["1", "2"]]);
    t.source.sha256 = "ab".repeat(32);
    let decls = [decl("a", text(None)), decl("b", text(None))];
    let out = mapped(&t, &["a", "b"], &decls, &trusted());
    assert_eq!(out.source.sha256, "ab".repeat(32));
    assert_eq!(out.header_decision, t.header_decision);
    assert_eq!(out.mapping_sha256.len(), 64);
    assert!(
        out.mapping_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    // The digest does not depend on the order of the bindings, but on their content.
    let rev = ColumnMapping::new(by_header(&["a", "b"]).bindings.into_iter().rev().collect());
    assert_eq!(
        map(&t, &rev, &decls, &trusted()).unwrap().mapping_sha256,
        out.mapping_sha256
    );
    let mut other = by_header(&["a", "b"]);
    other.bindings[0].trim = true;
    assert_ne!(
        map(&t, &other, &decls, &trusted()).unwrap().mapping_sha256,
        out.mapping_sha256
    );
    // validate and map report the same thing.
    let v = validate(&t, &by_header(&["a", "b"]), &decls, &trusted()).unwrap();
    assert_eq!(v, out.report);
}

#[test]
fn map_pure() {
    let t = table(
        &["a", "n"],
        &[&["x\u{202E}", "1"], &["y", "bad"], &["  z", "3"]],
    );
    let decls = [decl("a", text(None)), decl("n", number())];
    let first = mapped(&t, &["a", "n"], &decls, &ValidateOptions::default());
    let second = mapped(&t, &["a", "n"], &decls, &ValidateOptions::default());
    assert_eq!(first.records, second.records);
    assert_eq!(first.report, second.report);
    assert_eq!(first.skipped, second.skipped);
    assert_eq!(first.mapping_sha256, second.mapping_sha256);
}

#[test]
fn map_by_index_and_alias() {
    let t = table(&["Price ", "Name"], &[&["3", "n"]]);
    let decls = [decl("price", number()), decl("name", text(None))];
    let mut price = ColumnBinding::new("price", ColumnRef::ByHeader("price".into()));
    price.aliases = vec![];
    let name = ColumnBinding::new("name", ColumnRef::Index(1));
    let m = ColumnMapping::new(vec![price, name]);
    let out = map(&t, &m, &decls, &trusted()).unwrap();
    assert_eq!(out.records[0]["price"], 3);
    assert_eq!(out.records[0]["name"], "n");
}

#[test]
fn compat_map_matches_old_vectors() {
    // The legacy `import::map` and the new conversion agree on every value
    // the old path read without guessing a locale.
    use reyin_templates::import as old;
    let rows: &[&[&str]] = &[
        &["A-1", "12.5", "yes"],
        &["B 2", "9007199254740993", "false"],
        &["C", "-3", "1"],
        &["D", "1e3", "off"],
        &["", "", ""],
    ];
    let t = table(&["sku", "price", "stock"], rows);
    let old_table = old::Table {
        headers: vec!["sku".into(), "price".into(), "stock".into()],
        rows: rows
            .iter()
            .map(|r| r.iter().map(|c| (*c).to_owned()).collect())
            .collect(),
    };
    let old_map = old::ColumnMapping {
        columns: vec![
            old::ColumnBinding {
                key: "sku".into(),
                column: old::ColumnRef::ByHeader("sku".into()),
                kind: old::CellKind::Text,
            },
            old::ColumnBinding {
                key: "price".into(),
                column: old::ColumnRef::ByHeader("price".into()),
                kind: old::CellKind::Number,
            },
            old::ColumnBinding {
                key: "in_stock".into(),
                column: old::ColumnRef::ByHeader("stock".into()),
                kind: old::CellKind::Boolean,
            },
        ],
    };
    let expected = old::map(&old_table, &old_map).unwrap();
    let decls = [
        decl("sku", text(None)),
        decl("price", number()),
        decl("in_stock", VariableKind::Boolean),
    ];
    let m = ColumnMapping::new(vec![
        ColumnBinding::new("sku", ColumnRef::ByHeader("sku".into())),
        ColumnBinding::new("price", ColumnRef::ByHeader("price".into())),
        ColumnBinding::new("in_stock", ColumnRef::ByHeader("stock".into())),
    ]);
    let out = map(&t, &m, &decls, &trusted_en()).unwrap();
    assert_eq!(out.records.len(), expected.len());
    for (new, old) in out.records.iter().zip(&expected) {
        assert_eq!(new, old);
    }
}
