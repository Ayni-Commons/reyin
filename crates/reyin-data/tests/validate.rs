//! Validation and the per-record report (spec C1 section 7, C1-122 to C1-124).
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use common::{by_header, decl, number, required, table, text};
use reyin_data::{
    CancelToken, Charset, ColumnBinding, ColumnMapping, ColumnRef, DataError, DataReport, FitHint,
    Format, Issue, Limits, LocaleTag, RecordStatus, Severity, SourceInfo, Table, TableBuilder,
    ValidateOptions, validate,
};
use reyin_model::label::{VariableDecl, VariableKind};

/// Options for a trusted source: only the warnings of C1-073 and C1-074 apply.
fn trusted() -> ValidateOptions {
    let mut o = ValidateOptions::default();
    o.untrusted = false;
    o
}

fn run(t: &Table, keys: &[&str], decls: &[VariableDecl], o: &ValidateOptions) -> DataReport {
    validate(t, &by_header(keys), decls, o).unwrap()
}

fn issues_of(r: &DataReport, row_no: u64) -> Vec<&Issue> {
    r.records
        .iter()
        .filter(|rec| rec.row_no == row_no)
        .flat_map(|rec| rec.issues.iter())
        .collect()
}

fn has(r: &DataReport, row_no: u64, code: &str) -> bool {
    issues_of(r, row_no).iter().any(|i| i.code == code)
}

// ---- C1-070 ---------------------------------------------------------------

#[test]
fn validate_continues_after_error() {
    let t = table(&["qty"], &[&["1"], &["x"], &["3"], &["y"], &["5"]]);
    let r = run(&t, &["qty"], &[decl("qty", number())], &trusted());
    assert_eq!((r.rows, r.valid, r.with_errors), (5, 3, 2));
    let rows: Vec<u64> = r.records.iter().map(|x| x.row_no).collect();
    assert_eq!(rows, [2, 4]);
    assert!(r.records.iter().all(|x| x.status == RecordStatus::Error));
}

#[test]
fn validate_counts_reconcile() {
    let t = table(
        &["name", "qty"],
        &[
            &["ok", "1"],
            &[" padded ", "2"],
            &["bad", "z"],
            &["fine", "4"],
        ],
    );
    let decls = [decl("name", text(None)), decl("qty", number())];
    let r = run(&t, &["name", "qty"], &decls, &trusted());
    assert_eq!(r.valid + r.with_warnings + r.with_errors, r.rows);
    assert_eq!((r.valid, r.with_warnings, r.with_errors), (2, 1, 1));
    // Only rows with issues are listed, in row order, with status and origin.
    assert_eq!(r.records.len(), 2);
    assert_eq!(r.records[0].status, RecordStatus::Warning);
    assert_eq!(r.records[0].index, 1);
    assert_eq!(r.records[0].origin.line, 3);
    assert_eq!(r.records[1].status, RecordStatus::Error);
    assert_eq!(r.by_code["E-NUM-FORMAT"], 1);
    assert_eq!(r.by_code["W-REC-WHITESPACE"], 1);
}

#[cfg(feature = "csv")]
#[test]
fn row_issues_reach_report() {
    // Reader-level errors of a row (C1-006) flow into the report: the row is an error.
    let t = reyin_data::read(reyin_data::Source::Bytes(b"a,b\n1,2\n3\n4,5\n"), &{
        let mut o = reyin_data::ReadOptions::for_format(Format::Csv);
        o.ragged = reyin_data::RaggedMode::Error;
        o
    })
    .unwrap();
    let r = run(&t, &["a"], &[decl("a", text(None))], &trusted());
    assert_eq!(r.with_errors, 1);
    assert!(has(&r, 2, "E-ROW-RAGGED"));
    assert_eq!(r.by_code["E-ROW-RAGGED"], 1);
}

#[cfg(feature = "csv")]
#[test]
fn table_diagnostics_are_copied() {
    let t = reyin_data::read(
        reyin_data::Source::Bytes(b"a\n1\n\n2\n"),
        &reyin_data::ReadOptions::for_format(Format::Csv),
    )
    .unwrap();
    let r = run(&t, &["a"], &[decl("a", text(None))], &trusted());
    assert!(
        r.table_diagnostics
            .iter()
            .any(|d| d.code == "W-ROW-EMPTY-DROPPED")
    );
}

// ---- C1-071 ---------------------------------------------------------------

#[test]
fn typing_errors_per_cell() {
    let t = table(
        &["n", "d", "b"],
        &[&["1", "2026-01-31", "yes"], &["x", "2026-02-30", "maybe"]],
    );
    let decls = [
        decl("n", number()),
        decl("d", VariableKind::Date { rule: None }),
        decl("b", VariableKind::Boolean),
    ];
    let r = run(&t, &["n", "d", "b"], &decls, &trusted());
    assert_eq!(r.valid, 1);
    let codes: Vec<(&str, Option<usize>)> = issues_of(&r, 2)
        .iter()
        .map(|i| (i.code.as_str(), i.column))
        .collect();
    assert_eq!(
        codes,
        [
            ("E-NUM-FORMAT", Some(0)),
            ("E-DATE-FORMAT", Some(1)),
            ("E-BOOL-FORMAT", Some(2))
        ]
    );
    // Keys travel with the issue; no cell text does.
    assert!(issues_of(&r, 2).iter().all(|i| i.detail.is_none()));
    let two_digit = table(&["d"], &[&["05/01/26"]]);
    let mut o = trusted();
    o.locale = Some(LocaleTag::PtBr);
    let r = run(
        &two_digit,
        &["d"],
        &[decl("d", VariableKind::Date { rule: None })],
        &o,
    );
    assert!(has(&r, 1, "E-DATE-YEAR2"));
}

#[test]
fn locale_required_once() {
    // "1,5" needs a locale and none is declared: one finding for the column,
    // and no row is silently converted.
    let t = table(&["price"], &[&["1,5"], &["2,5"], &["3"]]);
    let decls = [decl("price", number())];
    let r = run(&t, &["price"], &decls, &trusted());
    assert_eq!(r.columns.len(), 1);
    let f = &r.columns[0];
    assert_eq!(
        (f.code.as_str(), f.key.as_str(), f.column),
        ("E-LOCALE-REQUIRED", "price", 0)
    );
    assert_eq!((f.cells, f.first_row_no), (2, 1));
    assert_eq!(f.severity, Severity::Error);
    assert_eq!((r.valid, r.with_errors), (1, 2));
    // Declared on the binding or as the file default: fine.
    let mut o = trusted();
    o.locale = Some(LocaleTag::PtBr);
    let r = run(&t, &["price"], &decls, &o);
    assert!(r.columns.is_empty());
    assert_eq!(r.with_errors, 0);
    let mut m = by_header(&["price"]);
    m.bindings[0].locale = Some(LocaleTag::PtBr);
    let r = validate(&t, &m, &decls, &trusted()).unwrap();
    assert!(r.columns.is_empty());
}

// ---- C1-072 ---------------------------------------------------------------

#[test]
fn required_empty_error() {
    let t = table(&["a", "b"], &[&["x", ""], &["", "y"]]);
    let mut with_default = required("b", text(None));
    with_default.default = Some(serde_json::json!("dflt"));
    let decls = [required("a", text(None)), with_default];
    let r = run(&t, &["a", "b"], &decls, &trusted());
    // Row 2 lacks the required `a`; the empty `b` of row 1 has a declaration default.
    assert!(has(&r, 2, "E-REC-REQUIRED-EMPTY"));
    assert!(!has(&r, 1, "E-REC-REQUIRED-EMPTY"));
    assert_eq!(r.with_errors, 1);
}

#[test]
fn choice_outside_options() {
    let kind = VariableKind::Choice {
        options: vec!["Red".into(), "Green".into(), "green".into()],
    };
    let t = table(&["c"], &[&["Red"], &["Blue"], &[" red"], &["GREEN"]]);
    let r = run(&t, &["c"], &[decl("c", kind)], &trusted());
    assert!(!has(&r, 1, "E-REC-CHOICE") && issues_of(&r, 1).is_empty());
    assert!(has(&r, 2, "E-REC-CHOICE"));
    // Equal ignoring case and spaces: converted with a warning ...
    assert!(has(&r, 3, "W-REC-CHOICE-CASE"));
    // ... unless two options match: refused, never guessed.
    assert!(has(&r, 4, "E-REC-CHOICE"));
}

#[test]
fn maxlen_error() {
    let t = table(
        &["s"],
        &[&["abcde"], &["abcdef"], &["\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}"]],
    );
    let r = run(&t, &["s"], &[decl("s", text(Some(5)))], &trusted());
    // Characters, not bytes.
    assert!(issues_of(&r, 3).iter().all(|i| i.code != "E-REC-MAXLEN"));
    let i = issues_of(&r, 2);
    assert_eq!(i[0].code, "E-REC-MAXLEN");
    assert_eq!(i[0].detail.as_deref(), Some("6/5"));
    assert_eq!(r.with_errors, 1);
}

#[test]
fn empty_optional_is_null() {
    let t = table(&["a", "b"], &[&["", "x"]]);
    let decls = [decl("a", text(None)), decl("b", text(None))];
    let r = run(&t, &["a", "b"], &decls, &trusted());
    assert_eq!(r.valid, 1);
    assert!(r.records.is_empty());
}

// ---- C1-073 ---------------------------------------------------------------

#[test]
fn printer_chars_flagged_per_record() {
    let t = table(
        &["s"],
        &[
            &["ok"],
            &["a\u{1B}b\u{1B}c\u{1D}"],
            &["x\u{7}y"],
            &["z\u{202E}z\u{200B}"],
        ],
    );
    let r = run(&t, &["s"], &[decl("s", text(None))], &trusted());
    // One issue per (record, key, class) with a count.
    let p = issues_of(&r, 2);
    let printer: Vec<_> = p.iter().filter(|i| i.code == "W-CHAR-PRINTER").collect();
    assert_eq!(printer.len(), 1);
    assert_eq!(printer[0].count, 3);
    let control: Vec<_> = p.iter().filter(|i| i.code == "W-CHAR-CONTROL").collect();
    assert_eq!((control.len(), control[0].count), (1, 3));
    // BEL is a control but not a printer-language character.
    assert!(has(&r, 3, "W-CHAR-CONTROL") && !has(&r, 3, "W-CHAR-PRINTER"));
    assert!(has(&r, 4, "W-CHAR-BIDI") && has(&r, 4, "W-CHAR-ZWNBSP"));
    // The value is only flagged: a trusted source keeps the row (warning).
    assert_eq!((r.valid, r.with_warnings, r.with_errors), (1, 3, 0));
}

#[test]
fn char_warning_detail_is_codepoints() {
    let t = table(&["s"], &[&["a\u{1B}b\u{1D}c\u{1B}"]]);
    let r = run(&t, &["s"], &[decl("s", text(None))], &trusted());
    let i = issues_of(&r, 1)
        .into_iter()
        .find(|i| i.code == "W-CHAR-PRINTER")
        .unwrap();
    assert_eq!(i.detail.as_deref(), Some("U+001B U+001D"));
    let json = serde_json::to_string(&r).unwrap();
    assert!(!json.contains("a\\u001bb"), "no cell text in the report");
}

#[test]
fn zpl_caret_flagged_only_for_zpl() {
    let t = table(&["s"], &[&["^XA~DG"], &["!\\\"quoted\""]]);
    let decls = [decl("s", text(None))];
    let r = run(&t, &["s"], &decls, &trusted());
    assert!(
        r.records.is_empty(),
        "ordinary punctuation is never flagged"
    );
    let mut o = trusted();
    o.target_zpl = true;
    let r = run(&t, &["s"], &decls, &o);
    assert!(has(&r, 1, "W-CHAR-PRINTER") && !has(&r, 2, "W-CHAR-PRINTER"));
    let i = issues_of(&r, 1)[0];
    assert_eq!((i.count, i.detail.as_deref()), (2, Some("U+005E U+007E")));
}

// ---- C1-074 ---------------------------------------------------------------

#[test]
fn fit_risk_with_hint() {
    let t = table(&["s"], &[&["12345"], &["123456"]]);
    let decls = [decl("s", text(None))];
    let mut o = trusted();
    assert!(run(&t, &["s"], &decls, &o).records.is_empty());
    o.fit_hints.insert("s".into(), FitHint::new(5));
    let r = run(&t, &["s"], &decls, &o);
    assert!(!has(&r, 1, "W-REC-FIT-RISK") && has(&r, 2, "W-REC-FIT-RISK"));
    assert_eq!(
        r.with_errors, 0,
        "a fit risk never changes the value or the status"
    );
}

#[test]
fn near_limit_warning() {
    let t = table(
        &["s"],
        &[
            &["12345678"],
            &["123456789"],
            &["1234567890"],
            &["12345678901"],
        ],
    );
    let r = run(&t, &["s"], &[decl("s", text(Some(10)))], &trusted());
    // Strictly above 80 percent, up to the limit.
    assert!(!has(&r, 1, "W-REC-NEAR-LIMIT"));
    assert!(has(&r, 2, "W-REC-NEAR-LIMIT") && has(&r, 3, "W-REC-NEAR-LIMIT"));
    assert!(has(&r, 4, "E-REC-MAXLEN") && !has(&r, 4, "W-REC-NEAR-LIMIT"));
}

#[test]
fn outlier_length_warning() {
    let mut rows: Vec<Vec<String>> = (0..20).map(|i| vec![format!("name {i}")]).collect();
    rows.push(vec!["x".repeat(70)]);
    rows.push(vec!["y".repeat(40)]);
    let refs: Vec<Vec<&str>> = rows
        .iter()
        .map(|r| r.iter().map(String::as_str).collect())
        .collect();
    let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
    let t = table(&["s"], &slices);
    let r = run(&t, &["s"], &[decl("s", text(None))], &trusted());
    assert!(has(&r, 21, "W-REC-OUTLIER-LENGTH"));
    // Not above 64 characters: not an outlier.
    assert!(!has(&r, 22, "W-REC-OUTLIER-LENGTH"));
    // A declared max_len replaces the heuristic.
    let r = run(&t, &["s"], &[decl("s", text(Some(100)))], &trusted());
    assert!(!has(&r, 21, "W-REC-OUTLIER-LENGTH"));
}

#[test]
fn newline_in_text_warning() {
    let t = table(&["s", "m"], &[&["a\nb", "a\nb"]]);
    let decls = [
        decl("s", text(None)),
        decl("m", VariableKind::Multiline { max_len: None }),
    ];
    let r = run(&t, &["s", "m"], &decls, &trusted());
    let i = issues_of(&r, 1);
    assert_eq!(i.len(), 1);
    assert_eq!(
        (i[0].code.as_str(), i[0].key.as_deref()),
        ("W-REC-NEWLINE", Some("s"))
    );
}

// ---- C1-075 ---------------------------------------------------------------

#[test]
fn whitespace_warned() {
    let t = table(&["s"], &[&["  a  "], &["b"]]);
    let r = run(&t, &["s"], &[decl("s", text(None))], &trusted());
    assert_eq!(issues_of(&r, 1).len(), 1, "once per record and key");
    assert!(has(&r, 1, "W-REC-WHITESPACE") && issues_of(&r, 2).is_empty());
}

#[test]
fn trim_binding_trims() {
    let t = table(&["s", "n"], &[&["  a\u{3000}", " 5 "]]);
    let decls = [decl("s", text(None)), decl("n", number())];
    let mut m = by_header(&["s", "n"]);
    m.bindings[0].trim = true;
    m.bindings[1].trim = true;
    let r = validate(&t, &m, &decls, &trusted()).unwrap();
    assert_eq!(r.valid, 1);
    let out = reyin_data::map(&t, &m, &decls, &trusted()).unwrap();
    assert_eq!(out.records[0]["s"], "a");
    assert_eq!(out.records[0]["n"], 5);
}

// ---- C1-076 ---------------------------------------------------------------

#[test]
fn duplicates_flagged() {
    let t = table(
        &["sku", "n"],
        &[
            &["A", "1"],
            &["B", "2"],
            &["A", "3"],
            &["", "4"],
            &["", "5"],
            &["A", "6"],
        ],
    );
    let decls = [decl("sku", text(None)), decl("n", text(None))];
    let mut o = trusted();
    o.unique_keys = vec!["sku".into()];
    let r = run(&t, &["sku", "n"], &decls, &o);
    assert!(!has(&r, 1, "W-REC-DUPLICATE") && !has(&r, 2, "W-REC-DUPLICATE"));
    let d: Vec<_> = issues_of(&r, 3);
    assert_eq!(d[0].detail.as_deref(), Some("first at row 1"));
    // Empty values are not values; later rows are all flagged against the first.
    assert!(!has(&r, 4, "W-REC-DUPLICATE") && !has(&r, 5, "W-REC-DUPLICATE"));
    assert_eq!(
        issues_of(&r, 6)[0].detail.as_deref(),
        Some("first at row 1")
    );
    assert_eq!(r.by_code["W-REC-DUPLICATE"], 2);
    // A unique key that is not bound is refused, not ignored.
    o.unique_keys = vec!["nope".into()];
    let e = validate(&t, &by_header(&["sku"]), &decls, &o).unwrap_err();
    assert_eq!(e.code(), "E-MAP-UNKNOWN-KEY");
}

#[test]
fn duplicates_with_colliding_hashes_stay_distinct() {
    // Exact text compare: texts that differ only in case or spacing are different.
    let t = table(&["k"], &[&["a"], &["A"], &["a "], &["a"]]);
    let mut o = trusted();
    o.unique_keys = vec!["k".into()];
    let r = run(&t, &["k"], &[decl("k", text(None))], &o);
    assert_eq!(r.by_code["W-REC-DUPLICATE"], 1);
    assert!(has(&r, 4, "W-REC-DUPLICATE"));
}

// ---- C1-077 ---------------------------------------------------------------

#[test]
fn secret_never_in_report() {
    let secret = "s3cr3t-\u{1B}-value";
    let long_secret = "k".repeat(300);
    let t = table(
        &["pw", "pw2"],
        &[
            &[secret, secret],
            &[long_secret.as_str(), "  "],
            &["a\u{202E}b", ""],
        ],
    );
    let decls = [
        decl("pw", VariableKind::Secret { multiline: false }),
        decl("pw2", VariableKind::Secret { multiline: false }),
    ];
    for untrusted in [false, true] {
        let mut o = ValidateOptions::default();
        o.untrusted = untrusted;
        o.unique_keys = vec!["pw".into()];
        let r = run(&t, &["pw", "pw2"], &decls, &o);
        let json = serde_json::to_string(&r).unwrap();
        assert!(!json.contains("s3cr3t") && !json.contains("kkkkkkkk") && !json.contains("U+001B"));
        // The issues exist, and carry no detail at all.
        assert!(
            r.records
                .iter()
                .flat_map(|x| &x.issues)
                .all(|i| i.detail.is_none())
        );
        assert!(has(&r, 1, "W-CHAR-PRINTER"));
    }
}

// ---- C1-078 ---------------------------------------------------------------

#[test]
fn report_bounded_counts_complete() {
    // 200 rows, each with three warnings and (every other row) an error.
    let rows: Vec<Vec<String>> = (0..200)
        .map(|i| {
            vec![
                format!("  {i}\u{200B}\u{7}"),
                if i % 2 == 0 { "bad".into() } else { "1".into() },
            ]
        })
        .collect();
    let refs: Vec<Vec<&str>> = rows
        .iter()
        .map(|r| r.iter().map(String::as_str).collect())
        .collect();
    let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
    let t = table(&["s", "n"], &slices);
    let decls = [decl("s", text(None)), decl("n", number())];
    let mut o = trusted();
    o.max_issues_per_record = 2;
    o.max_issues_total = 50;
    let r = run(&t, &["s", "n"], &decls, &o);
    assert!(r.truncated);
    // Counting never stops.
    assert_eq!(r.by_code["W-REC-WHITESPACE"], 200);
    assert_eq!(r.by_code["W-CHAR-CONTROL"], 200);
    assert_eq!(r.by_code["E-NUM-FORMAT"], 100);
    assert_eq!(r.valid + r.with_warnings + r.with_errors, 200);
    assert_eq!(r.with_errors, 100);
    assert!(r.records.iter().all(|x| x.issues.len() <= 2));
    // Every error row is still listed, with an error, even past the total.
    let err_rows: Vec<_> = r
        .records
        .iter()
        .filter(|x| x.status == RecordStatus::Error)
        .collect();
    assert_eq!(err_rows.len(), 100);
    assert!(
        err_rows
            .iter()
            .all(|x| x.issues.iter().any(|i| i.severity == Severity::Error))
    );
    // The listing of warnings is cut after the total.
    let listed: usize = r.records.iter().map(|x| x.issues.len()).sum();
    assert!(listed < 400);
}

#[test]
fn per_record_cap_keeps_an_error() {
    // Warnings come first in binding order; the error must still be listed.
    let t = table(&["a", "b", "c", "n"], &[&["\u{7}", "\u{7}", "\u{7}", "x"]]);
    let decls = [
        decl("a", text(None)),
        decl("b", text(None)),
        decl("c", text(None)),
        decl("n", number()),
    ];
    let mut o = trusted();
    o.max_issues_per_record = 2;
    let r = run(&t, &["a", "b", "c", "n"], &decls, &o);
    assert_eq!(r.records[0].issues.len(), 2);
    assert!(r.records[0].issues.iter().any(|i| i.code == "E-NUM-FORMAT"));
    // The per-record cut alone does not set `truncated` (only the total does).
    assert!(!r.truncated);
    assert_eq!(r.by_code["W-CHAR-CONTROL"], 3);
}

// ---- C1-079 ---------------------------------------------------------------

fn sample_report() -> DataReport {
    let t = table(
        &["name", "qty", "extra"],
        &[&["ok", "1", "q"], &[" pad", "x", "r"]],
    );
    let decls = [decl("name", text(None)), decl("qty", number())];
    run(&t, &["name", "qty"], &decls, &trusted())
}

#[test]
fn report_json_roundtrip() {
    let r = sample_report();
    let json = serde_json::to_string(&r).unwrap();
    let back: DataReport = serde_json::from_str(&json).unwrap();
    assert_eq!(back, r);
    assert_eq!(r.report_version, 1);
}

#[test]
fn report_json_golden() {
    let r = sample_report();
    let v = serde_json::to_value(&r).unwrap();
    let golden: serde_json::Value =
        serde_json::from_str(include_str!("data/report-golden.json")).unwrap();
    assert_eq!(v, golden, "regenerate with the new value only after review");
}

#[test]
fn report_unknown_fields_ignored() {
    let r = sample_report();
    let mut v = serde_json::to_value(&r).unwrap();
    v["addedLater"] = serde_json::json!({"x": 1});
    v["records"][0]["alsoNew"] = serde_json::json!(true);
    let back: DataReport = serde_json::from_value(v).unwrap();
    assert_eq!(back, r);
    // Additive fields may be absent on read (serde default).
    let min: DataReport = serde_json::from_str(r#"{"reportVersion":1}"#).unwrap();
    assert_eq!(min.rows, 0);
}

// ---- C1-092 ---------------------------------------------------------------

#[test]
fn cancel_validate() {
    let token = CancelToken::new();
    token.cancel();
    let rows: Vec<Vec<String>> = (0..10).map(|i| vec![i.to_string()]).collect();
    let refs: Vec<Vec<&str>> = rows
        .iter()
        .map(|r| r.iter().map(String::as_str).collect())
        .collect();
    let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
    let t = table(&["a"], &slices);
    let mut o = trusted();
    o.budget.cancel = Some(token);
    let e = validate(&t, &by_header(&["a"]), &[decl("a", text(None))], &o).unwrap_err();
    assert!(matches!(e, DataError::Cancelled));
}

#[test]
fn timeout_validate() {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(["a"]).unwrap();
    for i in 0..20_000u64 {
        b.push_text_row(i + 2, ["value"]).unwrap();
    }
    let t = b.finish();
    let mut o = trusted();
    o.budget.wall_time = Duration::ZERO;
    std::thread::sleep(Duration::from_millis(2));
    let e = validate(&t, &by_header(&["a"]), &[decl("a", text(None))], &o).unwrap_err();
    assert!(matches!(e, DataError::Timeout));
}

// ---- C1-046, C1-047 -------------------------------------------------------

#[test]
fn unmapped_listed() {
    let t = table(&["sku", "Notes", "qty"], &[&["a", "n", "42"]]);
    let decls = [decl("sku", text(None))];
    let r = run(&t, &["sku"], &decls, &trusted());
    let cols: Vec<(usize, &str)> = r
        .unmapped_columns
        .iter()
        .map(|c| (c.column, c.header.as_str()))
        .collect();
    assert_eq!(cols, [(1, "Notes"), (2, "qty")]);
    assert_eq!(
        r.unmapped_columns[1].inferred,
        reyin_data::InferredType::Integer
    );
    let mut o = trusted();
    o.ignore = vec!["NOTES".into()];
    let r = run(&t, &["sku"], &decls, &o);
    assert_eq!(r.unmapped_columns.len(), 1);
}

#[test]
fn missing_required_listed() {
    let t = table(&["a"], &[&["x"]]);
    let mut dflt = required("d", text(None));
    dflt.default = Some(serde_json::json!("x"));
    let decls = [
        required("a", text(None)),
        required("b", text(None)),
        dflt,
        decl("c", text(None)),
        required(
            "seq",
            VariableKind::Counter {
                start: 1,
                step: 1,
                pad: 0,
            },
        ),
        required("code", VariableKind::Qr),
    ];
    let r = run(&t, &["a"], &decls, &trusted());
    assert_eq!(r.missing_required, ["b", "code"]);
}

#[test]
fn mapping_problems_fail_the_call() {
    let t = table(&["a", "b"], &[&["x", "y"]]);
    let decls = [
        decl("a", text(None)),
        decl("n", number()),
        decl(
            "seq",
            VariableKind::Counter {
                start: 1,
                step: 1,
                pad: 0,
            },
        ),
    ];
    let o = trusted();
    let code = |m: ColumnMapping| validate(&t, &m, &decls, &o).unwrap_err().code().to_owned();
    // Duplicate key, unknown key, missing column, index out of range, counter.
    let mut dup = by_header(&["a"]);
    dup.bindings
        .push(ColumnBinding::new("a", ColumnRef::Index(1)));
    assert_eq!(code(dup), "E-MAP-DUPLICATE-KEY");
    assert_eq!(code(by_header(&["zzz"])), "E-MAP-UNKNOWN-KEY");
    let mut m = by_header(&["a"]);
    m.bindings[0].column = ColumnRef::ByHeader("nope".into());
    assert_eq!(code(m), "E-MAP-COLUMN");
    let mut m = by_header(&["a"]);
    m.bindings[0].column = ColumnRef::Index(2);
    assert_eq!(code(m), "E-MAP-COLUMN");
    assert_eq!(code(by_header(&["seq"])), "E-MAP-UNMAPPABLE");
    // A kind override that contradicts the declaration.
    let mut m = by_header(&["n"]);
    m.bindings[0].kind = Some(reyin_data::CellKind::Text);
    assert_eq!(code(m), "E-MAP-KIND-CONFLICT");
}

#[test]
fn qr_variable_is_unmappable_from_a_text_column() {
    let t = table(&["q"], &[&["https://example.com"]]);
    let decls = [decl("q", VariableKind::Qr)];
    let e = validate(&t, &by_header(&["q"]), &decls, &trusted()).unwrap_err();
    assert_eq!(e.code(), "E-MAP-UNMAPPABLE");
}

#[test]
fn too_many_variables_are_refused() {
    let t = table(&["a"], &[&["x"]]);
    let decls: Vec<VariableDecl> = (0..513)
        .map(|i| decl(&format!("k{i}"), text(None)))
        .collect();
    let e = validate(&t, &by_header(&["k0"]), &decls, &trusted()).unwrap_err();
    assert!(matches!(e, DataError::TooLarge { .. }));
}

// ---- C1-122 to C1-124: untrusted sources ------------------------------------

fn hash(c: char) -> String {
    format!("sha256:{}", c.to_string().repeat(64))
}

#[test]
fn unknown_image_hash_refused_untrusted() {
    let known = hash('a');
    let t = table(&["img"], &[&[known.as_str()], &[&hash('b')], &[""]]);
    let decls = [decl("img", VariableKind::Image)];
    let mut o = ValidateOptions::default();
    assert!(o.untrusted);
    // No asset index: no hash is known, every non-empty image cell is refused.
    let r = run(&t, &["img"], &decls, &o);
    assert!(has(&r, 1, "E-REC-IMAGE") && has(&r, 2, "E-REC-IMAGE"));
    // With the index only the asset the store holds passes.
    let mut set = BTreeSet::new();
    set.insert(known.clone());
    o.known_images = Some(Arc::new(set));
    let r = run(&t, &["img"], &decls, &o);
    assert!(!has(&r, 1, "E-REC-IMAGE") && has(&r, 2, "E-REC-IMAGE"));
    assert_eq!(r.with_errors, 1);
    // A trusted source without an index checks the form only (C1-072).
    let r = run(&t, &["img"], &decls, &trusted());
    assert!(r.records.is_empty());
}

#[test]
fn untrusted_default_max_len_enforced() {
    let ok = "a".repeat(256);
    let over = "a".repeat(257);
    let t = table(&["s"], &[&[ok.as_str()], &[over.as_str()]]);
    let decls = [decl("s", text(None))];
    let r = run(&t, &["s"], &decls, &ValidateOptions::default());
    assert!(!has(&r, 1, "E-REC-MAXLEN") && has(&r, 2, "E-REC-MAXLEN"));
    // A trusted source has no default bound.
    assert!(
        run(&t, &["s"], &decls, &trusted())
            .records
            .iter()
            .all(|x| x.issues.iter().all(|i| i.code != "E-REC-MAXLEN"))
    );
    // The default is configurable and clamped to the ceiling.
    let mut o = ValidateOptions::default();
    o.default_max_len = 5_000;
    let big = "a".repeat(1_025);
    let t = table(&["s"], &[&[big.as_str()], &[&"a".repeat(1_024)]]);
    let r = run(&t, &["s"], &decls, &o);
    assert!(has(&r, 1, "E-REC-MAXLEN") && !has(&r, 2, "E-REC-MAXLEN"));
    // A declaration cannot lift the bound above the ceiling either.
    let r = run(
        &t,
        &["s"],
        &[decl("s", text(Some(u32::MAX)))],
        &ValidateOptions::default(),
    );
    assert!(has(&r, 1, "E-REC-MAXLEN"));
    // A lower declared max_len wins.
    let r = run(
        &t,
        &["s"],
        &[decl("s", text(Some(10)))],
        &ValidateOptions::default(),
    );
    assert!(has(&r, 2, "E-REC-MAXLEN"));
}

#[test]
fn untrusted_overlong_cell_is_error() {
    let t = table(&["m"], &[&[&"line\n".repeat(300)], &["short\nvalue"]]);
    let decls = [decl("m", VariableKind::Multiline { max_len: None })];
    let r = run(&t, &["m"], &decls, &ValidateOptions::default());
    // An error, never a warning, and the row is not converted.
    let i = issues_of(&r, 1);
    assert!(
        i.iter()
            .any(|x| x.code == "E-REC-MAXLEN" && x.severity == Severity::Error)
    );
    assert_eq!((r.valid, r.with_errors), (1, 1));
}

#[test]
fn untrusted_bidi_control_is_error() {
    let cases = [
        "a\u{202A}b",
        "a\u{202E}b",
        "a\u{2066}b",
        "a\u{2069}b",
        "a\u{2028}b",
        "a\u{2029}b",
        "a\u{FEFF}b",
    ];
    for c in cases {
        let t = table(&["s"], &[&[c]]);
        let decls = [decl("s", VariableKind::Multiline { max_len: None })];
        let r = run(&t, &["s"], &decls, &ValidateOptions::default());
        let e = issues_of(&r, 1)
            .into_iter()
            .find(|i| i.code == "E-REC-CHARSET")
            .unwrap_or_else(|| panic!("{c:?} accepted"));
        assert_eq!(e.detail.as_deref(), Some("bidi"));
        assert_eq!((e.key.as_deref(), e.column), (Some("s"), Some(0)));
        assert_eq!(r.with_errors, 1);
        // A trusted source only flags it.
        assert_eq!(run(&t, &["s"], &decls, &trusted()).with_errors, 0);
    }
    // Zero-width joiners are flagged, not rejected (they are not on the list).
    let t = table(&["s"], &[&["a\u{200D}b"]]);
    let r = run(
        &t,
        &["s"],
        &[decl("s", text(None))],
        &ValidateOptions::default(),
    );
    assert_eq!((r.with_errors, r.with_warnings), (0, 1));
}

#[test]
fn untrusted_default_charset_applies_control_policy() {
    // No `charset` on the binding: any_printable, i.e. steps 1 and 2 only.
    let controls = [
        "a\u{0}b", "a\u{1}b", "a\u{1B}b", "a\u{1F}b", "a\u{7F}b", "a\u{80}b", "a\u{85}b",
        "a\u{9F}b",
    ];
    let decls = [decl("s", VariableKind::Multiline { max_len: None })];
    for c in controls {
        let t = table(&["s"], &[&[c]]);
        let r = run(&t, &["s"], &decls, &ValidateOptions::default());
        let e = issues_of(&r, 1)
            .into_iter()
            .find(|i| i.code == "E-REC-CHARSET")
            .unwrap_or_else(|| panic!("{c:?} accepted"));
        assert_eq!(e.detail.as_deref(), Some("control"));
    }
    // TAB is allowed everywhere; LF only in a multi-line variable; CRLF and CR
    // are line breaks like LF (BAT-25 normalises them later).
    let t = table(
        &["s"],
        &[
            &["a\tb"],
            &["a\r\nb"],
            &["a\rb"],
            &["a\u{e9}\u{4e2d}\u{1F600}b"],
        ],
    );
    let r = run(&t, &["s"], &decls, &ValidateOptions::default());
    assert_eq!(r.with_errors, 0);
    let single = [decl("s", text(None))];
    let r = run(&t, &["s"], &single, &ValidateOptions::default());
    assert!(!has(&r, 1, "E-REC-CHARSET"));
    assert!(has(&r, 2, "E-REC-CHARSET") && has(&r, 3, "E-REC-CHARSET"));
    assert!(!has(&r, 4, "E-REC-CHARSET"));
}

#[test]
fn untrusted_charset_violation_is_error() {
    let decls = [decl("s", text(None))];
    let probe = |cs: Charset, value: &str| {
        let t = table(&["s"], &[&[value]]);
        let mut m = by_header(&["s"]);
        m.bindings[0].charset = Some(cs);
        let r = validate(&t, &m, &decls, &ValidateOptions::default()).unwrap();
        (r.with_errors == 1, has(&r, 1, "E-REC-CHARSET"))
    };
    // (class, accepted, rejected)
    let rules: [(Charset, &[&str], &[&str]); 4] = [
        (Charset::AnyPrintable, &["anything \u{4e2d} \u{1F600}"], &[]),
        (
            Charset::Latin,
            &[
                "Caf\u{e9} \u{c5}\u{142}\u{1CD} 5\u{20AC} \u{2013}x\u{2026}",
                "~!@#",
            ],
            &["\u{4e2d}", "a\u{A0}b", "a\tb", "\u{3b1}"],
        ),
        (
            Charset::AsciiPrintable,
            &["Plain ~text! 123"],
            &["caf\u{e9}", "a\tb", "\u{20AC}"],
        ),
        (
            Charset::LettersDigitsSpace,
            &["Jos\u{e9} 42 \u{4e2d}\u{6587} \u{661}\u{662}", "a b"],
            &["a-b", "a_b", "a.b", "a\tb", "\u{1F600}", "caf\u{65}\u{301}"],
        ),
    ];
    for (cs, ok, bad) in rules {
        for v in ok {
            assert_eq!(probe(cs, v), (false, false), "{cs:?} should accept {v:?}");
        }
        for v in bad {
            assert_eq!(probe(cs, v), (true, true), "{cs:?} should reject {v:?}");
        }
    }
    // The detail names the step, never the value.
    let t = table(&["s"], &[&["caf\u{e9}"]]);
    let mut m = by_header(&["s"]);
    m.bindings[0].charset = Some(Charset::AsciiPrintable);
    let r = validate(&t, &m, &decls, &ValidateOptions::default()).unwrap();
    let e = issues_of(&r, 1)[0];
    assert_eq!((e.detail.as_deref(), e.count), (Some("charset"), 1));
    assert!(!serde_json::to_string(&r).unwrap().contains("caf"));
    // Advisory for a trusted source.
    let r = validate(&t, &m, &decls, &trusted()).unwrap();
    assert_eq!(r.with_errors, 0);
}

#[test]
fn untrusted_values_are_never_echoed() {
    let hostile = "\u{202E}drawer\u{1B}p\u{0}^XA~DG";
    let t = table(
        &["s", "n", "d", "b", "i"],
        &[&[hostile, hostile, hostile, hostile, hostile]],
    );
    let decls = [
        decl("s", text(None)),
        decl("n", number()),
        decl("d", VariableKind::Date { rule: None }),
        decl("b", VariableKind::Boolean),
        decl("i", VariableKind::Image),
    ];
    let r = run(
        &t,
        &["s", "n", "d", "b", "i"],
        &decls,
        &ValidateOptions::default(),
    );
    let json = serde_json::to_string(&r).unwrap();
    for needle in ["drawer", "XA", "DG", "\\u202e", "\u{202E}"] {
        assert!(!json.contains(needle), "report echoes {needle:?}");
    }
    assert_eq!(r.with_errors, 1);
}

#[test]
fn hostile_text_never_panics() {
    let nasty = [
        "",
        "\u{0}",
        "\u{FFFD}\u{FEFF}\u{202E}",
        "\u{10FFFF}\u{1F600}\u{0301}",
        "'; DROP TABLE x; --",
        "\r\n\r\n\r",
        &"\u{1B}".repeat(10_000),
        &"x".repeat(60_000),
    ];
    let kinds = [
        text(None),
        VariableKind::Multiline { max_len: Some(3) },
        number(),
        VariableKind::Date { rule: None },
        VariableKind::Boolean,
        VariableKind::Image,
        VariableKind::Secret { multiline: false },
        VariableKind::Choice {
            options: vec!["a".into(), "A".into()],
        },
    ];
    for (n, k) in kinds.into_iter().enumerate() {
        let key = format!("k{n}");
        let mut m = by_header(&[]);
        m.bindings
            .push(ColumnBinding::new(key.clone(), ColumnRef::Index(0)));
        for v in nasty {
            let t = table(&["h"], &[&[v]]);
            let d = [decl(&key, k.clone())];
            for untrusted in [true, false] {
                let mut o = ValidateOptions::default();
                o.untrusted = untrusted;
                o.target_zpl = true;
                o.locale = Some(LocaleTag::Auto);
                let _ = validate(&t, &m, &d, &o).unwrap();
                let _ = reyin_data::map(&t, &m, &d, &o).unwrap();
            }
        }
    }
}

// ---- bounded work ----------------------------------------------------------

#[test]
fn large_table_with_all_checks_stays_linear() {
    // 100,000 rows (the default limit), every check on, almost every row
    // duplicated: no step may be quadratic.
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(["sku", "note", "qty", "pw"]).unwrap();
    for i in 0..100_000u64 {
        let sku = format!("SKU{}", i % 10);
        let note = if i % 1000 == 0 {
            "n".repeat(120)
        } else {
            format!("note {}", i % 7)
        };
        b.push_text_row(i + 2, [sku.as_str(), note.as_str(), "12", "k\u{1B}"])
            .unwrap();
    }
    let t = b.finish();
    let decls = [
        decl("sku", text(None)),
        decl("note", text(None)),
        decl("qty", number()),
        decl("pw", VariableKind::Secret { multiline: false }),
    ];
    let mut o = ValidateOptions::default();
    o.unique_keys = vec!["sku".into(), "note".into()];
    let started = std::time::Instant::now();
    let out = reyin_data::map(&t, &by_header(&["sku", "note", "qty", "pw"]), &decls, &o).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(out.report.rows, 100_000);
    assert!(out.report.truncated);
    assert!(out.report.by_code["W-REC-DUPLICATE"] >= 199_000);
    // Rows with a control character in the secret are errors under the default policy.
    assert_eq!(out.skipped.len(), 100_000);
    let listed: usize = out.report.records.iter().map(|r| r.issues.len()).sum();
    assert!(listed <= 10_000 + 100_000);
}

// ---- regressions ----------------------------------------------------------------

#[test]
fn required_whitespace_only_text_is_empty() {
    let t = table(
        &["a", "m", "s", "o"],
        &[
            &["   ", "\t \u{3000}", " ", "  "],
            &["ok", "ok", "ok", "ok"],
        ],
    );
    let decls = [
        required("a", text(None)),
        required("m", VariableKind::Multiline { max_len: None }),
        required("s", VariableKind::Secret { multiline: false }),
        decl("o", text(None)),
    ];
    for untrusted in [true, false] {
        let mut o = ValidateOptions::default();
        o.untrusted = untrusted;
        let r = run(&t, &["a", "m", "s", "o"], &decls, &o);
        let keys: Vec<&str> = issues_of(&r, 1)
            .iter()
            .filter(|i| i.code == "E-REC-REQUIRED-EMPTY")
            .filter_map(|i| i.key.as_deref())
            .collect();
        assert_eq!(keys, ["a", "m", "s"]);
        // An optional blank cell is not an error: it keeps its value (a warning only).
        assert!(has(&r, 1, "W-REC-WHITESPACE"));
        assert_eq!((r.valid, r.with_errors), (1, 1));
    }
    // With `trim` the cell is empty before the check; a default keeps the cell optional.
    let mut m = by_header(&["a"]);
    m.bindings[0].trim = true;
    let r = validate(&t, &m, &[required("a", text(None))], &trusted()).unwrap();
    assert!(has(&r, 1, "E-REC-REQUIRED-EMPTY"));
    let mut d = required("a", text(None));
    d.default = Some(serde_json::json!("x"));
    let r = run(&t, &["a"], &[d], &trusted());
    assert!(!has(&r, 1, "E-REC-REQUIRED-EMPTY"));
}

#[test]
fn untrusted_invisible_format_characters_are_error() {
    // Implicit direction marks, the deprecated formatting controls, other
    // invisible format characters and the whole tag block (beyond C1-124's list).
    let cases = [
        "a\u{200E}b",
        "a\u{200F}b",
        "a\u{061C}b",
        "a\u{206A}b",
        "a\u{206F}b",
        "a\u{2060}b",
        "a\u{2064}b",
        "a\u{00AD}b",
        "a\u{180E}b",
        "a\u{E0001}b",
        "a\u{E0041}b",
        "a\u{E007F}b",
        "a\u{FFF9}b",
        "a\u{0600}b",
    ];
    let decls = [decl("s", VariableKind::Multiline { max_len: None })];
    for c in cases {
        let t = table(&["s"], &[&[c]]);
        let r = run(&t, &["s"], &decls, &ValidateOptions::default());
        let e = issues_of(&r, 1)
            .into_iter()
            .find(|i| i.code == "E-REC-CHARSET")
            .unwrap_or_else(|| panic!("{c:?} accepted"));
        assert_eq!(e.detail.as_deref(), Some("bidi"), "{c:?}");
        // A trusted source only flags it, as a bidirectional or an invisible character.
        let r = run(&t, &["s"], &decls, &trusted());
        assert_eq!(r.with_errors, 0, "{c:?}");
        assert!(
            has(&r, 1, "W-CHAR-BIDI") || has(&r, 1, "W-CHAR-ZWNBSP"),
            "{c:?}"
        );
    }
    // The soft hyphen is rejected before any class sees it, `latin` included.
    let t = table(&["s"], &[&["a\u{00AD}b"]]);
    let mut m = by_header(&["s"]);
    m.bindings[0].charset = Some(Charset::Latin);
    let r = validate(&t, &m, &decls, &ValidateOptions::default()).unwrap();
    let e = issues_of(&r, 1)
        .into_iter()
        .find(|i| i.code == "E-REC-CHARSET")
        .unwrap();
    assert_eq!(e.detail.as_deref(), Some("bidi"));
    // Variation selectors, joiners and emoji sequences are not touched (flag only for joiners).
    let t = table(
        &["s"],
        &[
            &["\u{2764}\u{FE0F}"],
            &["\u{1F468}\u{200D}\u{1F469}"],
            &["\u{5d0}\u{5d1}"],
        ],
    );
    let r = run(&t, &["s"], &decls, &ValidateOptions::default());
    assert_eq!(r.with_errors, 0);
    assert!(!has(&r, 1, "W-CHAR-ZWNBSP") && has(&r, 2, "W-CHAR-ZWNBSP"));
}

#[test]
fn combining_mark_rejection_names_the_cause() {
    let decls = [decl("s", text(None))];
    let probe = |cs: Charset, value: &str| {
        let t = table(&["s"], &[&[value]]);
        let mut m = by_header(&["s"]);
        m.bindings[0].charset = Some(cs);
        let r = validate(&t, &m, &decls, &ValidateOptions::default()).unwrap();
        issues_of(&r, 1)[0].detail.clone()
    };
    // Decomposed text (NFD): the hint says so.
    for cs in [Charset::Latin, Charset::LettersDigitsSpace] {
        assert_eq!(
            probe(cs, "cafe\u{301}").as_deref(),
            Some("combining"),
            "{cs:?}"
        );
    }
    assert_eq!(
        probe(Charset::AsciiPrintable, "cafe\u{301}").as_deref(),
        Some("combining")
    );
    // Precomposed text that is simply outside the class stays `charset`.
    assert_eq!(
        probe(Charset::AsciiPrintable, "caf\u{e9}").as_deref(),
        Some("charset")
    );
    // The first offending character decides.
    assert_eq!(
        probe(Charset::AsciiPrintable, "\u{e9}e\u{301}").as_deref(),
        Some("charset")
    );
}

#[test]
fn unmapped_columns_do_not_restart_the_budget() {
    // The profile for unbound columns runs on what is left of the budget.
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(["a", "b"]).unwrap();
    b.push_text_row(2, ["x", "y"]).unwrap();
    let t = b.finish();
    let token = CancelToken::new();
    let mut o = trusted();
    o.budget.cancel = Some(token.clone());
    let ok = validate(&t, &by_header(&["a"]), &[decl("a", text(None))], &o).unwrap();
    assert_eq!(ok.unmapped_columns.len(), 1);
    token.cancel();
    let e = validate(&t, &by_header(&["a"]), &[decl("a", text(None))], &o).unwrap_err();
    assert!(matches!(e, DataError::Cancelled));
}
