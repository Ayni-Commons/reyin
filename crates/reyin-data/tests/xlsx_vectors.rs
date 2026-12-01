//! XLSX conformance vectors of spec F1 section 4 (F1-030 to F1-040, F1-130 to
//! F1-136, F1-169, F1-170), named after the checks of the specification.
#![cfg(feature = "xlsx")]
#![allow(clippy::unwrap_used, missing_docs, clippy::useless_format)]

mod xlsx_common;

use reyin_data::{HeaderMode, HiddenRows, Limits, SourceKind};
use xlsx_common::*;

/// A one-sheet workbook from row XML.
fn book(rows: &str) -> Vec<u8> {
    Book::one(sheet(rows, "", "")).bytes()
}

fn book_ss(rows: &str, strings: &[&str]) -> Vec<u8> {
    let mut b = Book::one(sheet(rows, "", ""));
    b.shared = Some(shared(strings));
    b.bytes()
}

fn shared(strings: &[&str]) -> String {
    let items: String = strings
        .iter()
        .map(|s| format!("<si><t>{s}</t></si>"))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><sst xmlns="{NS}" count="{0}" uniqueCount="{0}">{items}</sst>"#,
        strings.len()
    )
}

fn sc(r: &str, idx: u32) -> String {
    format!(r#"<c r="{r}" t="s"><v>{idx}</v></c>"#)
}

fn hdr() -> String {
    row(1, &[s("A1", "sku"), s("B1", "qty")])
}

// ---- F1-030 sheet selection -------------------------------------------------

#[test]
fn xlsx_first_visible_sheet_and_hidden_sheets_are_listed() {
    let sh = |t: &str| {
        sheet(
            &format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[s("A2", t)])),
            "",
            "",
        )
    };
    let b = Book::new(vec![
        Sheet::new("Hidden", sh("one")).state("hidden"),
        Sheet::new("Very", sh("two")).state("veryHidden"),
        Sheet::new("Shown", sh("three")),
    ])
    .bytes();
    let t = xlsx(&b);
    assert_eq!(texts(&t), [["three"]]);
    assert_eq!(t.source.sheet.as_deref(), Some("Shown"));
    let d = diag(&t, "W-SHEET-HIDDEN");
    assert_eq!(d.count, 2);
    assert!(d.text.as_deref().unwrap().contains("Hidden"));
    // A hidden sheet is selectable only when named.
    let mut o = opts();
    o.sheet = Some("Hidden".into());
    assert_eq!(texts(&read_with(&b, &o).unwrap()), [["one"]]);
    o.sheet = Some("shown".into());
    assert_eq!(texts(&read_with(&b, &o).unwrap()), [["three"]]);
}

#[test]
fn xlsx_unknown_sheet_and_only_hidden_sheets() {
    let b = Book::new(vec![Sheet::new("A", sheet("", "", "")).state("hidden")]).bytes();
    assert_eq!(err(&b).code(), "E-SHEET-NOT-FOUND");
    let mut o = opts();
    o.sheet = Some("Nope".into());
    assert_eq!(err_with(&book(&hdr()), &o).code(), "E-SHEET-NOT-FOUND");
}

// ---- F1-031 data region -------------------------------------------------------

#[test]
fn xlsx_offset_data_region_keeps_leading_columns() {
    let rows = format!(
        "{}{}",
        row(4, &[s("C4", "sku"), s("D4", "qty")]),
        row(5, &[s("C5", "A-1"), n("D5", "4")])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(t.headers, ["column_1", "column_2", "sku", "qty"]);
    assert_eq!(texts(&t), [["", "", "A-1", "4"]]);
    assert_eq!(diag(&t, "W-ROW-EMPTY-DROPPED").count, 3);
}

#[test]
fn xlsx_style_only_cell_is_empty() {
    let rows = format!(
        "{}{}",
        row(1, &[s("A1", "h"), "<c r=\"B1\" s=\"0\"/>".to_owned()]),
        row(2, &[s("A2", "x"), "<c r=\"B2\"><v></v></c>".to_owned()])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(t.headers, ["h"]);
    assert_eq!(t.width(), 1);
}

#[test]
fn xlsx_dimension_ignored() {
    let b = Book::one(sheet(
        &format!("{}{}", hdr(), row(2, &[s("A2", "x"), n("B2", "1")])),
        "<dimension ref=\"A1:ZZ99999\"/>",
        "",
    ))
    .bytes();
    let t = xlsx(&b);
    assert_eq!(texts(&t), [["x", "1"]]);
    // Syntax is still checked.
    let b = Book::one(sheet(&hdr(), "<dimension ref=\"A1:\"/>", "")).bytes();
    assert_eq!(err(&b).code(), "E-XLSX-REF");
}

#[test]
fn skip_rows_ignores_a_title_banner() {
    let rows = format!(
        "{}{}{}",
        row(1, &[s("A1", "Report title")]),
        row(2, &[s("A2", "sku"), s("B2", "qty")]),
        row(3, &[s("A3", "A-1"), n("B3", "4")])
    );
    let mut o = opts();
    o.skip_rows = 1;
    let t = read_with(&book(&rows), &o).unwrap();
    assert_eq!(t.headers, ["sku", "qty"]);
    assert_eq!(texts(&t), [["A-1", "4"]]);
    assert!(!codes(&t).contains(&"W-ROW-EMPTY-DROPPED".to_owned()));
}

// ---- F1-032, F1-033 formulas and errors ---------------------------------------

#[test]
fn xlsx_formula_cached_value_and_without_value() {
    let rows = format!(
        "{}{}{}",
        hdr(),
        row(2, &[s("A2", "a"), f("B2", "1+1", Some("2"))]),
        row(3, &[s("A3", "b"), f("B3", "SUM(B2)", None)])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(texts(&t)[0], ["a", "2"]);
    let d = diag(&t, "W-CELL-FORMULA");
    assert_eq!((d.count, d.location.as_deref()), (1, Some("first at B2")));
    assert!(t.rows[0].issues.is_empty());
    let i = &t.rows[1].issues[0];
    assert_eq!(i.code, "E-CELL-FORMULA-NOVALUE");
    assert!(i.location.as_deref().unwrap().contains("row 3, column 2"));
}

#[test]
fn xlsx_external_link_not_followed() {
    let rows = format!(
        "{}{}",
        hdr(),
        row(
            2,
            &[
                s("A2", "a"),
                f("B2", "'[ext.xlsx]S'!A1+DDE(\"x\")", Some("7"))
            ]
        )
    );
    let mut b = Book::one(sheet(&rows, "", ""));
    b.extra.push((
        "xl/externalLinks/externalLink1.xml".into(),
        b"<externalLink/>".to_vec(),
    ));
    let t = xlsx(&b.bytes());
    assert_eq!(texts(&t), [["a", "7"]]);
    assert_eq!(diag(&t, "W-CELL-FORMULA").count, 1);
    let d = diag(&t, "W-EXTERNAL-LINK");
    assert_eq!(d.count, 1);
    assert!(!codes(&t).contains(&"E-CELL-FORMULA-NOVALUE".to_owned()));
}

#[test]
fn xlsx_error_cell_row_error_spill_and_unknown_literal() {
    let rows = format!(
        "{}{}{}{}",
        hdr(),
        row(2, &[s("A2", "a"), e("B2", "#N/A")]),
        row(3, &[s("A3", "b"), e("B3", "#SPILL!")]),
        row(4, &[s("A4", "c"), e("B4", "bad literal that is long")])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(t.rows.len(), 3);
    for (i, lit) in ["#N/A", "#SPILL!", "#UNKNOWN"].iter().enumerate() {
        assert_eq!(t.rows[i].cells[1].text, *lit);
        let iss = &t.rows[i].issues[0];
        assert_eq!(iss.code, "E-CELL-ERROR");
        assert_eq!(iss.severity, reyin_data::Severity::Error);
    }
    // An error in the header row is a file error with the cell's own code.
    let rows = row(1, &[e("A1", "#N/A")]);
    assert_eq!(err(&book(&rows)).code(), "E-CELL-ERROR");
}

// ---- F1-034 strings ------------------------------------------------------------

#[test]
fn xlsx_shared_inline_rich() {
    let sst = format!(
        r#"<?xml version="1.0"?><sst xmlns="{NS}"><si><t>Plain</t></si><si><r><rPr><b/></rPr><t>Rich </t></r><r><t xml:space="preserve">Text</t></r></si><si><t>Base</t><rPh sb="0" eb="1"><t>PHON</t></rPh><phoneticPr fontId="1"/></si></sst>"#
    );
    let mut b = Book::one(sheet(
        &format!(
            "{}{}",
            row(1, &[sc("A1", 0), sc("B1", 1), sc("C1", 2)]),
            row(2, &[sc("A2", 1), s("B2", "inline"), sc("C2", 2)])
        ),
        "",
        "",
    ));
    b.shared = Some(sst);
    let t = xlsx(&b.bytes());
    assert_eq!(t.headers, ["Plain", "Rich Text", "Base"]);
    assert_eq!(texts(&t), [["Rich Text", "inline", "Base"]]);
}

#[test]
fn xlsx_xstring_escapes_and_no_rescan() {
    let rows = format!(
        "{}{}",
        row(1, &[s("A1", "h")]),
        row(2, &[s("A2", "x_x0041_y_x005F_x0041_z")])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(texts(&t), [["xAy_x0041_z"]]);
    // A control character from an escape is kept and flagged; NUL and a lone surrogate are per-row errors.
    let rows = format!(
        "{}{}{}{}",
        row(1, &[s("A1", "h")]),
        row(2, &[s("A2", "a_x0001_b")]),
        row(3, &[s("A3", "_x0000_")]),
        row(4, &[s("A4", "_xD800_")])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(t.rows[0].cells[0].text, "a\u{1}b");
    assert_eq!(
        diag(&t, "W-CHAR-CONTROL").location.as_deref(),
        Some("first at row 2")
    );
    assert_eq!(t.rows[1].issues[0].code, "E-XLSX-CELL-VALUE");
    assert_eq!(t.rows[2].issues[0].code, "E-XLSX-CELL-VALUE");
    // Through the shared-string table too.
    let b = book_ss(
        &format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[sc("A2", 0)])),
        &["_x0000_"],
    );
    assert_eq!(xlsx(&b).rows[0].issues[0].code, "E-XLSX-CELL-VALUE");
}

// ---- F1-035 dates --------------------------------------------------------------

fn dated(serial: &str, fmt: u32, date1904: bool) -> reyin_data::Table {
    let mut b = Book::one(sheet(
        &format!(
            "{}{}",
            row(1, &[s("A1", "d")]),
            row(2, &[ns("A2", serial, 1)])
        ),
        "",
        "",
    ));
    b.styles = Some(styles(&[], &[0, fmt]));
    b.date1904 = date1904;
    xlsx(&b.bytes())
}

#[test]
fn excel_dates_become_iso_strings() {
    assert_eq!(texts(&dated("35981", 14, false)), [["1998-07-05"]]);
    assert_eq!(
        dated("35981", 14, false).rows[0].cells[0].kind,
        SourceKind::Date
    );
    assert_eq!(
        texts(&dated("45292.5", 22, false)),
        [["2024-01-01T12:00:00"]]
    );
    assert_eq!(texts(&dated("0.5", 21, false)), [["12:00:00"]]);
    assert_eq!(
        dated("0.5", 21, false).rows[0].cells[0].kind,
        SourceKind::Time
    );
}

#[test]
fn excel_1904_dates_use_the_1904_base() {
    assert_eq!(texts(&dated("34519", 14, true)), [["1998-07-05"]]);
    assert_eq!(texts(&dated("60", 14, true)), [["1904-03-01"]]);
    assert_eq!(texts(&dated("0", 14, true)), [["1904-01-01"]]);
}

#[test]
fn excel_invalid_date_serials_are_rejected_per_cell() {
    for serial in ["60", "-1", "2958466", "99999999999"] {
        let t = dated(serial, 14, false);
        assert_eq!(t.rows[0].issues[0].code, "E-DATE-SERIAL", "{serial}");
    }
    assert_eq!(
        dated("2957004", 14, true).rows[0].issues[0].code,
        "E-DATE-SERIAL"
    );
    assert_eq!(texts(&dated("2958465", 14, false)), [["9999-12-31"]]);
}

#[test]
fn xlsx_time_dropped_and_duration() {
    let t = dated("45292.5", 14, false);
    assert_eq!(texts(&t), [["2024-01-01"]]);
    assert_eq!(diag(&t, "W-CELL-TIME-DROPPED").count, 1);
    let t = dated("1.5", 46, false);
    assert_eq!(texts(&t), [["1.5"]]);
    assert_eq!(t.rows[0].cells[0].kind, SourceKind::Duration);
}

#[test]
fn xlsx_cell_type_d() {
    let rows = format!(
        "{}{}{}",
        row(1, &[s("A1", "d")]),
        row(2, &["<c r=\"A2\" t=\"d\"><v>2024-02-29</v></c>".to_owned()]),
        row(3, &["<c r=\"A3\" t=\"d\"><v>2023-02-29</v></c>".to_owned()])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(t.rows[0].cells[0].kind, SourceKind::Date);
    assert_eq!(t.rows[1].issues[0].code, "E-DATE-FORMAT");
}

// ---- F1-036 numbers --------------------------------------------------------------

#[test]
fn xlsx_numbers_render_shortest_round_trip() {
    let rows = format!(
        "{}{}{}{}",
        row(1, &[s("A1", "n")]),
        row(2, &[n("A2", "0.30000000000000004")]),
        row(3, &[n("A3", "1E+21")]),
        row(4, &[n("A4", "12.50")])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(
        texts(&t),
        [
            ["0.30000000000000004"],
            ["1000000000000000000000"],
            ["12.5"]
        ]
    );
    assert_eq!(t.rows[0].cells[0].kind, SourceKind::Number);
}

#[test]
fn xlsx_number_text_charset() {
    for bad in ["abc", "1 2", "0x10", "NaN", "1e999", &"9".repeat(65)] {
        let t = xlsx(&book(&format!(
            "{}{}",
            row(1, &[s("A1", "n")]),
            row(2, &[n("A2", bad)])
        )));
        assert_eq!(t.rows[0].issues[0].code, "E-XLSX-CELL-VALUE", "{bad}");
    }
}

#[test]
fn xlsx_leading_zero_formats() {
    let mut b = Book::one(sheet(
        &format!(
            "{}{}{}{}{}{}",
            row(1, &[s("A1", "z")]),
            row(2, &[ns("A2", "123", 1)]),
            row(3, &[ns("A3", "123.4", 1)]),
            row(4, &[ns("A4", "007", 2)]),
            row(5, &[ns("A5", "45", 2)]),
            row(6, &[ns("A6", "7", 0)])
        ),
        "",
        "",
    ));
    b.styles = Some(styles(&[(164, "00000")], &[0, 164, 49]));
    let t = xlsx(&b.bytes());
    assert_eq!(texts(&t), [["00123"], ["123.4"], ["7"], ["45"], ["7"]]);
    assert_eq!(t.rows[0].cells[0].kind, SourceKind::Text);
    assert_eq!(t.rows[4].cells[0].kind, SourceKind::Number);
    assert_eq!(diag(&t, "W-CELL-ZERO-FORMAT").count, 2); // 00123 and the stored "007"
    assert_eq!(diag(&t, "W-CELL-ZERO-FORMAT-SKIPPED").count, 1); // 123.4 under 00000
}

// ---- F1-037 merged cells ---------------------------------------------------------

#[test]
fn xlsx_merged_in_data_rejected_and_title_allowed() {
    let rows = format!("{}{}", hdr(), row(2, &[s("A2", "x"), n("B2", "1")]));
    let b = Book::one(sheet(
        &rows,
        "",
        "<mergeCells count=\"1\"><mergeCell ref=\"A2:B2\"/></mergeCells>",
    ))
    .bytes();
    let e = err(&b);
    assert_eq!(e.code(), "E-MERGED-IN-DATA");
    assert!(e.to_string().contains("A2:B2"));
    // Over the header too.
    let b = Book::one(sheet(
        &rows,
        "",
        "<mergeCells><mergeCell ref=\"A1:B1\"/></mergeCells>",
    ))
    .bytes();
    assert_eq!(err(&b).code(), "E-MERGED-IN-DATA");
    // A banner above the header, with skip_rows.
    let rows = format!(
        "{}{}{}",
        row(1, &[s("A1", "Title")]),
        row(2, &[s("A2", "sku"), s("B2", "qty")]),
        row(3, &[s("A3", "x"), n("B3", "1")])
    );
    let b = Book::one(sheet(
        &rows,
        "",
        "<mergeCells><mergeCell ref=\"A1:B1\"/></mergeCells>",
    ))
    .bytes();
    let mut o = opts();
    o.skip_rows = 1;
    let t = read_with(&b, &o).unwrap();
    assert_eq!(diag(&t, "W-MERGED-ABOVE").count, 1);
    assert_eq!(t.headers, ["sku", "qty"]);
}

#[test]
fn xlsx_merge_ranges_bounded_and_reversed() {
    let after = |r: &str| format!("<mergeCells><mergeCell ref=\"{r}\"/></mergeCells>");
    for bad in ["B5:A1", "A1:", "a1:b2", "A1:B2:C3", "XFE1:XFE2"] {
        let b = Book::one(sheet(&hdr(), "", &after(bad))).bytes();
        assert_eq!(err(&b).code(), "E-XLSX-REF", "{bad}");
    }
    // A single-cell range is accepted and ignored; outside the used range is ignored.
    let b = Book::one(sheet(
        &hdr(),
        "",
        "<mergeCells><mergeCell ref=\"A1\"/><mergeCell ref=\"Z50:AA60\"/></mergeCells>",
    ))
    .bytes();
    assert!(read_with(&b, &opts()).is_ok());
    let many: String = (0..5)
        .map(|i| format!("<mergeCell ref=\"Z{0}:AA{0}\"/>", i + 10))
        .collect();
    let mut o = opts();
    o.limits = Limits::builder().max_merges(4).build();
    let b = Book::one(sheet(
        &hdr(),
        "",
        &format!("<mergeCells>{many}</mergeCells>"),
    ))
    .bytes();
    assert_eq!(err_with(&b, &o).code(), "E-LIMIT-MERGES");
}

// ---- F1-038 hidden rows and columns ---------------------------------------------

#[test]
fn xlsx_hidden_rows_warned_and_skipped() {
    let rows = format!(
        "{}{}{}{}{}",
        hdr(),
        row(2, &[s("A2", "a"), n("B2", "1")]),
        row_attrs(3, "hidden=\"1\"", &[s("A3", "b"), n("B3", "2")]),
        row(4, &[s("A4", "c"), n("B4", "3")]),
        row_attrs(5, "hidden=\"true\"", &[s("A5", "d"), n("B5", "4")])
    );
    let b = book(&rows);
    let t = xlsx(&b);
    let flags: Vec<bool> = t.rows.iter().map(|r| r.hidden).collect();
    assert_eq!(flags, [false, true, false, true]);
    let d = diag(&t, "W-ROW-HIDDEN");
    assert_eq!(
        (d.count, d.location.as_deref()),
        (2, Some("sheet rows 3, 5"))
    );
    let mut o = opts();
    o.hidden_rows = HiddenRows::Skip;
    let t = read_with(&b, &o).unwrap();
    assert_eq!(texts(&t), [["a", "1"], ["c", "3"]]);
    // Numbers survive a skip (RR-01a): row 4 is the third data row.
    assert_eq!(t.rows[1].origin.row_no(), 3);
    assert_eq!(diag(&t, "W-ROW-HIDDEN").count, 2);
    // A bad boolean is a structure error.
    let b = book(&row_attrs(1, "hidden=\"yes\"", &[s("A1", "h")]));
    assert_eq!(err(&b).code(), "E-WORKBOOK-INVALID");
}

#[test]
fn xlsx_hidden_columns_huge_range() {
    let b = Book::one(sheet(&format!("{}{}", hdr(), row(2, &[s("A2", "x"), n("B2", "1")])), "<cols><col min=\"2\" max=\"16384\" hidden=\"1\"/><col min=\"1\" max=\"1\" width=\"9\"/></cols>", ""))
        .bytes();
    let t = xlsx(&b);
    let d = diag(&t, "W-COLUMN-HIDDEN");
    assert_eq!(
        (d.count, d.location.as_deref()),
        (1, Some("first at column B"))
    );
    for bad in [
        "min=\"0\" max=\"1\"",
        "min=\"3\" max=\"2\"",
        "min=\"1\" max=\"16385\"",
        "min=\"x\" max=\"2\"",
    ] {
        let b = Book::one(sheet(&hdr(), &format!("<cols><col {bad}/></cols>"), "")).bytes();
        assert_eq!(err(&b).code(), "E-XLSX-REF", "{bad}");
    }
}

#[test]
fn xlsx_hidden_row_intervals_and_cols_bounded() {
    let rows: String = (1..=6)
        .map(|i| row_attrs(i * 2, "hidden=\"1\"", &[s(&format!("A{}", i * 2), "x")]))
        .collect();
    let mut o = opts();
    o.limits = Limits::builder().max_intervals(5).build();
    assert_eq!(err_with(&book(&rows), &o).code(), "E-LIMIT-INTERVALS");
    // Adjacent hidden rows merge into one interval.
    let rows: String = (1..=50)
        .map(|i| row_attrs(i, "hidden=\"1\"", &[s(&format!("A{i}"), "x")]))
        .collect();
    assert!(read_with(&book(&rows), &o).is_ok());
    let cols: String = (1..=5)
        .map(|i| format!("<col min=\"{i}\" max=\"{i}\"/>"))
        .collect();
    o.limits = Limits::builder().max_cols(4).build();
    let b = Book::one(sheet(&hdr(), &format!("<cols>{cols}</cols>"), "")).bytes();
    assert_eq!(err_with(&b, &o).code(), "E-LIMIT-COLS");
}

// ---- F1-039, F1-040 -------------------------------------------------------------

#[test]
fn legacy_encrypted_and_macro_workbooks_are_rejected() {
    let mut cfb = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    cfb.extend_from_slice(&[0; 512]);
    let e = err(&cfb);
    assert_eq!(e.code(), "E-FORMAT-UNSUPPORTED");
    assert!(e.to_string().contains("save as XLSX or CSV"));
    // A macro-enabled content type, and a vbaProject part, whatever points at them.
    let mut b = Book::one(sheet(&hdr(), "", ""));
    b.content_types_extra = r#"<Override PartName="/xl/other.xml" ContentType="application/vnd.ms-excel.sheet.macroEnabled.main+xml"/>"#.into();
    assert_eq!(err(&b.bytes()).code(), "E-FORMAT-UNSUPPORTED");
    let mut b = Book::one(sheet(&hdr(), "", ""));
    b.extra.push(("xl/vbaProject.bin".into(), vec![1, 2, 3]));
    assert_eq!(err(&b.bytes()).code(), "E-FORMAT-UNSUPPORTED");
    let mut b = Book::one(sheet(&hdr(), "", ""));
    b.extra.push(("xl/workbook.bin".into(), vec![1]));
    assert_eq!(err(&b.bytes()).code(), "E-FORMAT-UNSUPPORTED");
}

// ---- F1-130, F1-131, F1-169, F1-170 cell types and scope --------------------------

#[test]
fn xlsx_cell_types_and_the_child_matrix() {
    let cell = |t: &str, children: &str| format!("<c r=\"A2\" t=\"{t}\">{children}</c>");
    let data = |c: String| {
        xlsx_try(&book(&format!(
            "{}{}",
            row(1, &[s("A1", "h")]),
            row(2, &[c])
        )))
    };
    // Accepted.
    assert_eq!(texts(&data(cell("b", "<v>1</v>")).unwrap()), [["true"]]);
    assert_eq!(texts(&data(cell("str", "<v>hi</v>")).unwrap()), [["hi"]]);
    assert_eq!(
        texts(&data(cell("inlineStr", "<is><t>in</t></is>")).unwrap()),
        [["in"]]
    );
    assert!(data(cell("n", "")).unwrap().rows.is_empty());
    assert!(data(cell("str", "<v></v>")).unwrap().rows.is_empty());
    assert!(data(cell("inlineStr", "")).unwrap().rows.is_empty());
    // File-level errors.
    for (t, ch, want) in [
        ("z", "<v>1</v>", "E-XLSX-CELL-TYPE"),
        ("n", "<is><t>x</t></is>", "E-XLSX-CELL-TYPE"),
        ("s", "<is><t>x</t></is>", "E-XLSX-CELL-TYPE"),
        ("str", "<is><t>x</t></is>", "E-XLSX-CELL-TYPE"),
        ("inlineStr", "<v>1</v>", "E-XLSX-CELL-TYPE"),
        ("inlineStr", "<is><t>x</t></is><v>1</v>", "E-XLSX-CELL-TYPE"),
        ("s", "", "E-XLSX-SST-INDEX"),
        ("s", "<v></v>", "E-XLSX-SST-INDEX"),
        ("s", "<v>0</v>", "E-XLSX-SST-INDEX"),
        ("s", "<v>-1</v>", "E-XLSX-SST-INDEX"),
    ] {
        assert_eq!(data(cell(t, ch)).err().unwrap().code(), want, "{t} {ch}");
    }
    // Per-row: a bad boolean value.
    let t = data(cell("b", "<v>2</v>")).unwrap();
    assert_eq!(t.rows[0].issues[0].code, "E-XLSX-CELL-VALUE");
    // `e` without a value: an error literal; with a formula and no value, no value.
    assert_eq!(
        data(cell("e", "")).unwrap().rows[0].cells[0].text,
        "#UNKNOWN"
    );
    assert_eq!(
        data(cell("e", "<f>1/0</f>")).unwrap().rows[0].issues[0].code,
        "E-CELL-FORMULA-NOVALUE"
    );
}

fn xlsx_try(b: &[u8]) -> Result<reyin_data::Table, reyin_data::DataError> {
    read_with(b, &opts())
}

#[test]
fn xlsx_sst_index_out_of_range_and_style_index() {
    let b = book_ss(
        &format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[sc("A2", 5)])),
        &["a"],
    );
    assert_eq!(err(&b).code(), "E-XLSX-SST-INDEX");
    let mut b = Book::one(sheet(
        &format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[ns("A2", "1", 9)])),
        "",
        "",
    ));
    b.styles = Some(styles(&[], &[0]));
    assert_eq!(err(&b.bytes()).code(), "E-XLSX-STYLE-INDEX");
    // With no styles part, only style 0 is accepted.
    let b = book(&format!(
        "{}{}",
        row(1, &[s("A1", "h")]),
        row(2, &[ns("A2", "1", 1)])
    ));
    assert_eq!(err(&b).code(), "E-XLSX-STYLE-INDEX");
}

#[test]
fn xlsx_numfmt_ids_are_checked() {
    let with = |custom: &[(u32, &str)], xfs: &[u32]| {
        let mut b = Book::one(sheet(
            &format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[ns("A2", "1", 0)])),
            "",
            "",
        ));
        b.styles = Some(styles(custom, xfs));
        read_with(&b.bytes(), &opts())
    };
    assert!(with(&[], &[0]).is_ok());
    assert!(with(&[(164, "yyyy")], &[164]).is_ok());
    assert_eq!(with(&[], &[200]).err().unwrap().code(), "E-XLSX-NUMFMT");
    assert_eq!(with(&[], &[23]).err().unwrap().code(), "E-XLSX-NUMFMT"); // unclassified id
    assert_eq!(
        with(&[(14, "yyyy")], &[0]).err().unwrap().code(),
        "E-XLSX-NUMFMT"
    ); // redefines a built-in
    assert_eq!(
        with(&[(170, "0"), (170, "00")], &[0]).err().unwrap().code(),
        "E-XLSX-NUMFMT"
    );
    assert!(with(&[], &[30, 33, 55]).is_ok()); // East Asian built-ins
}

#[test]
fn xlsx_ref_overflow_and_order() {
    let at = |r: &str| book(&format!("<row r=\"1\"><c r=\"{r}\"><v>1</v></c></row>"));
    for bad in [
        "AAAAAAAAAAAA1",
        "A99999999999",
        "XFE1",
        "A0",
        "a1",
        "A1048577",
        "1A",
        "",
    ] {
        assert_eq!(err(&at(bad)).code(), "E-XLSX-REF", "{bad:?}");
    }
    let unordered = format!("{}{}", row(3, &[s("A3", "x")]), row(2, &[s("A2", "y")]));
    assert_eq!(err(&book(&unordered)).code(), "E-XLSX-ORDER");
    let dup_row = format!("{}{}", row(2, &[s("A2", "x")]), row(2, &[s("A2", "y")]));
    assert_eq!(err(&book(&dup_row)).code(), "E-XLSX-ORDER");
    let cells = row(1, &[s("B1", "x"), s("A1", "y")]);
    assert_eq!(err(&book(&cells)).code(), "E-XLSX-ORDER");
    let cells = row(1, &[s("A1", "x"), s("A1", "y")]);
    assert_eq!(err(&book(&cells)).code(), "E-XLSX-ORDER");
    // A cell whose reference names another row.
    let off = "<row r=\"1\"><c r=\"A2\"><v>1</v></c></row>".to_owned();
    assert_eq!(err(&book(&off)).code(), "E-XLSX-REF");
    // Implied positions.
    let implied = "<row><c t=\"inlineStr\"><is><t>a</t></is></c><c t=\"inlineStr\"><is><t>b</t></is></c></row><row><c t=\"inlineStr\"><is><t>c</t></is></c></row>";
    let t = xlsx(&book(implied));
    assert_eq!(t.headers, ["a", "b"]);
    assert_eq!(texts(&t), [["c", ""]]);
}

#[test]
fn xlsx_error_scope_table() {
    // Per row: the table is still returned.
    let rows = format!(
        "{}{}{}",
        row(1, &[s("A1", "a"), s("B1", "b")]),
        row(2, &[e("A2", "#REF!"), n("B2", "x")]),
        row(3, &[s("A3", "ok"), n("B3", "1")])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(t.rows.len(), 2);
    assert_eq!(t.rows[0].issues.len(), 2);
    assert!(t.rows[1].issues.is_empty());
}

// ---- header modes, limits, numbering ----------------------------------------------

#[test]
fn header_modes() {
    let rows = format!(
        "{}{}",
        row(1, &[s("A1", "n"), s("B1", "n"), s("C1", "")]),
        row(2, &[s("A2", "x"), s("B2", "y"), s("C2", "z")])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(t.headers, ["n", "n_2", "column_3"]);
    assert_eq!(diag(&t, "W-HEADER-DUP").count, 1);
    let mut o = opts();
    o.header = HeaderMode::Absent;
    let t = read_with(&book(&rows), &o).unwrap();
    assert!(t.headers.is_empty());
    assert_eq!(t.rows.len(), 2);
    o.header = HeaderMode::Auto;
    assert!(read_with(&book(&rows), &o).is_ok());
}

#[test]
fn row_numbering_follows_rr01() {
    let rows = format!(
        "{}{}{}",
        hdr(),
        row(2, &[s("A2", "a"), n("B2", "1")]),
        row(7, &[s("A7", "b"), n("B7", "2")])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(t.rows[0].origin.row_no(), 1);
    assert_eq!(t.rows[1].origin.row_no(), 6);
    assert_eq!(t.rows[1].origin.line, 7);
    assert_eq!(diag(&t, "W-ROW-EMPTY-DROPPED").count, 4);
}

#[test]
fn sparse_distant_cells_fail_before_dense_allocation() {
    let far_row = "<row r=\"1\"><c r=\"A1\"><v>1</v></c></row><row r=\"1048576\"><c r=\"A1048576\"><v>1</v></c></row>";
    assert_eq!(err(&book(far_row)).code(), "E-LIMIT-CELLS");
    let far_col = "<row r=\"1\"><c r=\"XFD1\"><v>1</v></c></row>";
    assert_eq!(err(&book(far_col)).code(), "E-LIMIT-COLUMNS");
    let sparse = fixture("sparse-distant.xlsx");
    assert!(matches!(
        err(&sparse).code(),
        "E-LIMIT-COLUMNS" | "E-LIMIT-CELLS"
    ));
}

#[test]
fn huge_cell_xlsx_and_column_limits() {
    let big = "x".repeat(65_537);
    assert_eq!(err(&book(&row(1, &[s("A1", &big)]))).code(), "E-LIMIT-CELL");
    let ok = "x".repeat(65_536);
    assert!(read_with(&book(&row(1, &[s("A1", &ok)])), &opts()).is_ok());
    let wide: Vec<String> = (0..513).map(|i| s(&format!("{}1", col(i)), "x")).collect();
    assert_eq!(err(&book(&row(1, &wide))).code(), "E-LIMIT-COLUMNS");
    let rows: String = (1..=4)
        .map(|i| row(i, &[s(&format!("A{i}"), "x")]))
        .collect();
    let mut o = opts();
    o.limits = Limits::builder().max_rows(2).build();
    assert_eq!(err_with(&book(&rows), &o).code(), "E-LIMIT-ROWS");
}

fn col(i: u32) -> String {
    let mut n = i + 1;
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

#[test]
fn rows_hidden_by_skip_cost_no_row() {
    // 3 data rows, one hidden: max_rows(2) passes only when the hidden one is skipped.
    let rows = format!(
        "{}{}{}{}",
        hdr(),
        row(2, &[s("A2", "a"), n("B2", "1")]),
        row_attrs(3, "hidden=\"1\"", &[s("A3", "b"), n("B3", "2")]),
        row(4, &[s("A4", "c"), n("B4", "3")])
    );
    let mut o = opts();
    o.limits = Limits::builder().max_rows(2).build();
    assert_eq!(err_with(&book(&rows), &o).code(), "E-LIMIT-ROWS");
    o.hidden_rows = HiddenRows::Skip;
    assert_eq!(read_with(&book(&rows), &o).unwrap().rows.len(), 2);
}

#[test]
fn limits_50k_rows_20_cols_ok_xlsx() {
    // 50,000 by 20 is exactly the rectangle limit (F1-136).
    let mut rows = String::with_capacity(60_000_000);
    for r in 1..=50_000u32 {
        rows.push_str(&format!("<row r=\"{r}\">"));
        for c in 0..20u32 {
            rows.push_str(&format!("<c r=\"{}{r}\"><v>{}</v></c>", col(c), r % 7));
        }
        rows.push_str("</row>");
    }
    let b = Book::one(sheet(&rows, "", "")).bytes();
    let mut o = opts();
    o.limits = Limits::builder().max_cells(2_000_000).build();
    let t = read_with(&b, &o).unwrap();
    assert_eq!(t.rows.len(), 49_999);
    assert_eq!(t.width(), 20);
    // One more row is over the 1,000,000-cell rectangle.
    rows.push_str(&format!(
        "<row r=\"50001\">{}</row>",
        (0..20u32)
            .map(|c| format!("<c r=\"{}50001\"><v>1</v></c>", col(c)))
            .collect::<String>()
    ));
    let b = Book::one(sheet(&rows, "", "")).bytes();
    assert_eq!(err_with(&b, &o).code(), "E-LIMIT-CELLS");
}

#[test]
fn xlsx_deterministic_twice() {
    let b = fixture("dates.xlsx");
    let a = xlsx(&b);
    let c = xlsx(&b);
    assert_eq!(a, c);
    assert_eq!(
        serde_json::to_string(&a).unwrap(),
        serde_json::to_string(&c).unwrap()
    );
}

#[test]
fn committed_fixtures() {
    let t = xlsx(&fixture("basic.xlsx"));
    assert_eq!(t.headers, ["sku", "price", "stock"]);
    assert_eq!(texts(&t), [["A-1", "12.5", "true"], ["B-2", "3", "false"]]);
    let t = xlsx(&fixture("empty.xlsx"));
    assert!(t.rows.is_empty());
    let t = xlsx(&fixture("error-cell.xlsx"));
    assert_eq!(t.rows[0].issues[0].code, "E-CELL-ERROR");
    assert_eq!(
        t.rows[0].issues[0].location.as_deref(),
        Some("sheet `Prices`, row 2, column 2")
    );
    assert_eq!(
        texts(&xlsx(&fixture("dates.xlsx"))),
        [["2024-01-01", "2024-01-01T12:30:00", "12:00:00"]]
    );
    // The amplification workbook names its shared strings by file name only; the strict reader refuses it.
    assert_eq!(
        err(&fixture("shared-string-amplification.xlsx")).code(),
        "E-XLSX-UNSUPPORTED-PART"
    );
    assert_eq!(
        err(&fixture("oversized-expanded.xlsx")).code(),
        "E-LIMIT-ZIP-EXPANDED"
    );
}

#[test]
fn xlsx_unselected_sheet_not_parsed() {
    // The second sheet is hostile XML; it is never opened.
    let good = sheet(
        &format!("{}{}", hdr(), row(2, &[s("A2", "x"), n("B2", "1")])),
        "",
        "",
    );
    let b = Book::new(vec![
        Sheet::new("A", good),
        Sheet::new("B", "<<<not xml".into()),
    ])
    .bytes();
    assert_eq!(texts(&xlsx(&b)), [["x", "1"]]);
    let mut o = opts();
    o.sheet = Some("B".into());
    assert!(read_with(&b, &o).is_err());
}

#[test]
fn xlsx_sst_unique_count_lies_and_budget() {
    // A huge uniqueCount is digits only and never sizes anything (F1-132).
    let sst = format!(
        r#"<?xml version="1.0"?><sst xmlns="{NS}" count="1" uniqueCount="10000000000000"><si><t>a</t></si></sst>"#
    );
    let mut b = Book::one(sheet(
        &format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[sc("A2", 0)])),
        "",
        "",
    ));
    b.shared = Some(sst);
    assert_eq!(texts(&xlsx(&b.bytes())), [["a"]]);
    let bad = format!(
        r#"<?xml version="1.0"?><sst xmlns="{NS}" uniqueCount="12x"><si><t>a</t></si></sst>"#
    );
    let mut b = Book::one(sheet(&hdr(), "", ""));
    b.shared = Some(bad);
    assert_eq!(err(&b.bytes()).code(), "E-WORKBOOK-INVALID");
    // Item limit.
    let items: String = (0..5).map(|_| "<si><t>a</t></si>").collect();
    let mut b = Book::one(sheet(&hdr(), "", ""));
    b.shared = Some(format!(
        r#"<?xml version="1.0"?><sst xmlns="{NS}">{items}</sst>"#
    ));
    let mut o = opts();
    o.limits = Limits::builder().max_sst_items(4).build();
    assert_eq!(err_with(&b.bytes(), &o).code(), "E-LIMIT-SST");
    // The shared-string budget is charged per item.
    o.limits = Limits::builder().max_decoded_bytes(4).build();
    assert_eq!(err_with(&b.bytes(), &o).code(), "E-LIMIT-DECODED");
}

#[test]
fn xlsx_sst_reference_amplification() {
    // 400 cells that each reference one 60 KiB item: the table-output budget fails before the copies are made.
    let big = "y".repeat(60_000);
    let rows: String = (1..=400u32)
        .map(|r| row(r, &[sc(&format!("A{r}"), 0)]))
        .collect();
    let b = book_ss(&rows, &[&big]);
    let mut o = opts();
    o.limits = Limits::builder().max_decoded_bytes(1_000_000).build();
    assert_eq!(err_with(&b, &o).code(), "E-LIMIT-DECODED");
}

#[test]
fn xlsx_workbook_elements_and_state() {
    let wb = |extra: &str| {
        let mut b = Book::one(sheet(&hdr(), "", ""));
        b.workbook_extra = extra.into();
        read_with(&b.bytes(), &opts())
    };
    assert!(wb("<calcPr calcId=\"1\"/><definedNames><definedName name=\"x\">Sheet!$A$1+1</definedName></definedNames><extLst><ext uri=\"u\"><x15:y xmlns:x15=\"http://schemas.microsoft.com/office/spreadsheetml/2010/11/main\"/></ext></extLst>").is_ok());
    assert_eq!(
        wb("<pivotCaches/>").err().unwrap().code(),
        "E-XLSX-UNSUPPORTED-ELEMENT"
    );
    assert_eq!(wb("<sheets/>").err().unwrap().code(), "E-WORKBOOK-INVALID");
    // Duplicate sheet names (case-insensitive) and an unknown state.
    let two = Book::new(vec![
        Sheet::new("Data", sheet("", "", "")),
        Sheet::new("DATA", sheet("", "", "")),
    ])
    .bytes();
    assert_eq!(err(&two).code(), "E-WORKBOOK-INVALID");
    let st = Book::new(vec![Sheet::new("A", sheet("", "", "")).state("sleeping")]).bytes();
    assert_eq!(err(&st).code(), "E-WORKBOOK-INVALID");
}

#[test]
fn xlsx_worksheet_elements_and_second_sheetdata() {
    let after = |x: &str| Book::one(sheet(&hdr(), "", x)).bytes();
    assert!(read_with(&after("<pageMargins left=\"1\"/><drawing r:id=\"rId1\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"/><extLst/>"), &opts()).is_ok());
    for bad in [
        "<oleObjects/>",
        "<customSheetViews/>",
        "<controls/>",
        "<scenarios/>",
        "<smartTags/>",
        "<sheetCalcPr/>",
    ] {
        assert_eq!(
            err(&after(bad)).code(),
            "E-XLSX-UNSUPPORTED-ELEMENT",
            "{bad}"
        );
    }
    assert_eq!(err(&after("<sheetData/>")).code(), "E-WORKBOOK-INVALID");
    assert_eq!(
        err(&after("<mergeCells/><mergeCells/>")).code(),
        "E-WORKBOOK-INVALID"
    );
}

#[test]
fn control_characters_are_flagged_not_removed() {
    let rows = format!(
        "{}{}",
        row(1, &[s("A1", "h")]),
        row(2, &[s("A2", "a\u{202E}b\u{200B}c")])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(t.rows[0].cells[0].text, "a\u{202E}b\u{200B}c");
    assert_eq!(diag(&t, "W-CHAR-BIDI").count, 1);
    assert_eq!(diag(&t, "W-CHAR-ZWNBSP").count, 1);
}

#[test]
fn formula_looking_text_is_kept() {
    let rows = format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[s("A2", "=1+1")]));
    assert_eq!(texts(&xlsx(&book(&rows))), [["=1+1"]]);
}

// ---- committed fixtures and golden hashes (F1-142, F1-151, section 10.1) -----------------------

fn zip_with_parts(parts: &[(String, Vec<u8>)]) -> Vec<u8> {
    zip_parts(parts)
}

/// Every generated fixture: synthetic, small, deterministic (the zip writer stamps no clock).
fn generated_fixtures() -> Vec<(String, Vec<u8>)> {
    let sh = |rows: &str, before: &str, after: &str| sheet(rows, before, after);
    let hdr_row = hdr();
    let data = format!("{hdr_row}{}", row(2, &[s("A2", "A-1"), n("B2", "4")]));
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut add = |name: &str, bytes: Vec<u8>| out.push((format!("{name}.xlsx"), bytes));

    add(
        "merged-data",
        Book::one(sh(
            &data,
            "",
            "<mergeCells count=\"1\"><mergeCell ref=\"A2:B2\"/></mergeCells>",
        ))
        .bytes(),
    );
    // A merge over an empty banner row above the header: accepted with W-MERGED-ABOVE.
    let banner = format!(
        "<row r=\"1\"><c r=\"A1\" s=\"0\"/></row>{}{}",
        row(2, &[s("A2", "sku"), s("B2", "qty")]),
        row(3, &[s("A3", "A-1"), n("B3", "4")])
    );
    add(
        "merged-title",
        Book::one(sh(
            &banner,
            "",
            "<mergeCells><mergeCell ref=\"A1:B1\"/></mergeCells>",
        ))
        .bytes(),
    );
    add(
        "hidden-rows",
        Book::one(sh(
            &format!(
                "{hdr_row}{}",
                row_attrs(2, "hidden=\"1\"", &[s("A2", "x"), n("B2", "1")])
            ),
            "",
            "",
        ))
        .bytes(),
    );
    add(
        "hidden-columns",
        Book::one(sh(
            &data,
            "<cols><col min=\"2\" max=\"2\" hidden=\"1\"/></cols>",
            "",
        ))
        .bytes(),
    );
    add(
        "hidden-first-sheet",
        Book::new(vec![
            Sheet::new("Old", sh(&data, "", "")).state("hidden"),
            Sheet::new("Now", sh(&data, "", "")),
        ])
        .bytes(),
    );
    add(
        "multi-sheet",
        Book::new(vec![
            Sheet::new("One", sh(&data, "", "")),
            Sheet::new("Two", sh(&data, "", "")),
        ])
        .bytes(),
    );
    add(
        "offset-region",
        Book::one(sh(
            &format!(
                "{}{}",
                row(4, &[s("C4", "sku"), s("D4", "qty")]),
                row(5, &[s("C5", "A-1"), n("D5", "4")])
            ),
            "",
            "",
        ))
        .bytes(),
    );
    add(
        "formula-cached",
        Book::one(sh(
            &format!(
                "{hdr_row}{}",
                row(2, &[s("A2", "a"), f("B2", "1+1", Some("2"))])
            ),
            "",
            "",
        ))
        .bytes(),
    );
    add(
        "formula-novalue",
        Book::one(sh(
            &format!("{hdr_row}{}", row(2, &[s("A2", "a"), f("B2", "1+1", None)])),
            "",
            "",
        ))
        .bytes(),
    );
    add(
        "formula-external",
        Book::one(sh(
            &format!(
                "{hdr_row}{}",
                row(2, &[s("A2", "a"), f("B2", "'[x.xlsx]S'!A1", Some("7"))])
            ),
            "",
            "",
        ))
        .bytes(),
    );
    let mut b = Book::one(sh(
        &format!(
            "{}{}{}",
            row(1, &[s("A1", "z")]),
            row(2, &[ns("A2", "123", 1)]),
            row(3, &[ns("A3", "45", 2)])
        ),
        "",
        "",
    ));
    b.styles = Some(styles(&[(164, "00000")], &[0, 164, 49]));
    add("leading-zeros", b.bytes());
    let mut b = Book::one(sh(
        &format!(
            "{}{}",
            row(1, &["<c r=\"A1\" t=\"s\"><v>0</v></c>".to_owned()]),
            row(2, &["<c r=\"A2\" t=\"s\"><v>1</v></c>".to_owned(),])
        ),
        "",
        "",
    ));
    b.shared = Some(format!(
        "<?xml version=\"1.0\"?><sst xmlns=\"{NS}\"><si><t>head</t></si><si><r><rPr><b/></rPr><t xml:space=\"preserve\">Rich </t></r><r><t>Text</t></r></si></sst>"
    ));
    add("shared-inline-rich", b.bytes());
    // The incident class.
    let mut b = Book::one(sh(&data, "", ""));
    b.shared = Some(format!(
        "<?xml version=\"1.0\"?><sst xmlns=\"{NS}\" count=\"1\" uniqueCount=\"10000000000000\"><si><t>a</t></si></sst>"
    ));
    add("incident-unique-count", b.bytes());
    let mut b = Book::one(sh(&data, "", ""));
    b.shared = Some(format!(
        "<?xml version=\"1.0\"?><a/><sst xmlns=\"{NS}\" uniqueCount=\"10000000000000\"/>"
    ));
    add("incident-second-root", b.bytes());
    let mut b = Book::one(sh(&data, "", ""));
    b.shared = Some(format!(
        "<?xml version=\"1.0\"?><sst xmlns=\"{NS}\" uniqueCount\u{c}=\"10000000000000\"/>"
    ));
    add("incident-form-feed", b.bytes());
    add("incident-dup-attr", replace_part(&Book::one(sh(&data, "", "")), "xl/_rels/workbook.xml.rels", format!("<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/evil.xml\" Target=\"worksheets/sheet1.xml\"/></Relationships>").as_bytes()));
    let rels = "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/a&#10;b/workbook.xml\"/></Relationships>";
    add(
        "incident-target-lf",
        replace_part(
            &Book::one(sh(&data, "", "")),
            "_rels/.rels",
            rels.as_bytes(),
        ),
    );
    let mut parts = Book::one(sh(&data, "", "")).parts();
    parts.push(("xl/other/workbook.xml".into(), b"<workbook/>".to_vec()));
    add("incident-decoy-folder", zip_with_parts(&parts));
    // Hostile archives and XML.
    let doctype = format!("<!DOCTYPE x [<!ENTITY a \"b\">]>{}", sh(&data, "", ""));
    add(
        "hostile-billion-laughs",
        replace_part(
            &Book::one(sh(&data, "", "")),
            "xl/worksheets/sheet1.xml",
            doctype.as_bytes(),
        ),
    );
    let xxe = format!(
        "<!DOCTYPE x [<!ENTITY e SYSTEM \"file:///canary\">]>{}",
        sh(&data, "", "")
    );
    add(
        "hostile-xxe",
        replace_part(
            &Book::one(sh(&data, "", "")),
            "xl/worksheets/sheet1.xml",
            xxe.as_bytes(),
        ),
    );
    let mut entries = raw_from(&Book::one(sh(&data, "", "")).parts());
    entries.push(Raw::stored("../evil.xml", b"x"));
    add(
        "hostile-zip-slip",
        raw_zip(&entries, &RawArchive::default()),
    );
    let mut entries = raw_from(&Book::one(sh(&data, "", "")).parts());
    let dup = entries[2].clone();
    entries.push(dup);
    add(
        "hostile-dup-entry",
        raw_zip(&entries, &RawArchive::default()),
    );
    add(
        "hostile-polyglot",
        raw_zip(
            &raw_from(&Book::one(sh(&data, "", "")).parts()),
            &RawArchive {
                prefix: b"MZ stub".to_vec(),
                ..RawArchive::default()
            },
        ),
    );
    let mut entries = raw_from(&Book::one(sh(&data, "", "")).parts());
    entries[4].flags = 1;
    add(
        "hostile-encrypted",
        raw_zip(&entries, &RawArchive::default()),
    );
    let flat = format!(
        "<worksheet xmlns=\"{NS}\"><extLst>{}</extLst><sheetData/></worksheet>",
        "<a/>".repeat(2_000_000)
    );
    add(
        "hostile-ratio-bomb",
        replace_part(
            &Book::one(sh(&data, "", "")),
            "xl/worksheets/sheet1.xml",
            flat.as_bytes(),
        ),
    );
    // One-feature unsupported parts, elements and attributes.
    let mut b = Book::one(sh(&data, "", ""));
    b.extra.push((
        "xl/pivotCache/pivotCacheDefinition1.xml".into(),
        b"<x/>".to_vec(),
    ));
    add("unsupported-part", b.bytes());
    add(
        "unsupported-element",
        Book::one(sh(&data, "", "<oleObjects/>")).bytes(),
    );
    add(
        "unsupported-attribute",
        Book::one(sh(&format!("{hdr_row}<row r=\"2\" foo=\"1\"/>"), "", "")).bytes(),
    );
    // Relationship tricks.
    let rel = |t: &str| {
        format!(
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"{t}\"/></Relationships>"
        )
    };
    add(
        "rels-percent",
        replace_part(
            &Book::one(sh(&data, "", "")),
            "xl/_rels/workbook.xml.rels",
            rel("worksheets/sheet%31.xml").as_bytes(),
        ),
    );
    add(
        "rels-external",
        replace_part(
            &Book::one(sh(&data, "", "")),
            "xl/_rels/workbook.xml.rels",
            rel("https://example.test/s.xml\" TargetMode=\"External").as_bytes(),
        ),
    );
    for (name, bytes) in producer_workbooks() {
        add(name, bytes);
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `ok:<hash of the serialised table>` or the stable code of the file-level error.
fn golden(bytes: &[u8]) -> String {
    match read_with(bytes, &opts()) {
        Ok(t) => format!(
            "ok:{}",
            sha256_hex(serde_json::to_string(&t).unwrap().as_bytes())
        ),
        Err(e) => e.code().to_owned(),
    }
}

fn xlsx_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/xlsx")
}

/// The committed fixtures equal what the builders generate now, and the table hash or error code of
/// every fixture is the one in `fixtures/xlsx/MANIFEST.toml` (F1-142 `xlsx_golden_hashes`).
/// Regenerate with `REYIN_BLESS=1 cargo test -p reyin-data --features xlsx --test xlsx_vectors xlsx_golden_hashes`
/// and review the diff.
#[test]
fn xlsx_golden_hashes() {
    let dir = xlsx_dir();
    let mut files: Vec<(String, Vec<u8>)> = generated_fixtures();
    for old in [
        "basic",
        "dates",
        "empty",
        "error-cell",
        "oversized-expanded",
        "shared-string-amplification",
        "sparse-distant",
    ] {
        files.push((format!("{old}.xlsx"), fixture(&format!("{old}.xlsx"))));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files.dedup_by(|a, b| a.0 == b.0);
    let bless = std::env::var("REYIN_BLESS").is_ok_and(|v| v == "1");
    let mut manifest = String::from(
        "# Golden results of the XLSX fixtures (F1-142). Regenerate with REYIN_BLESS=1 and review the diff.\n# `file` hash is the SHA-256 of the file; `expect` is `ok:<SHA-256 of the serialised table>` or the stable error code.\n",
    );
    for (name, bytes) in &files {
        if bless
            && ![
                "basic",
                "dates",
                "empty",
                "error-cell",
                "oversized-expanded",
                "shared-string-amplification",
                "sparse-distant",
            ]
            .iter()
            .any(|o| name == &format!("{o}.xlsx"))
        {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        manifest.push_str(&format!(
            "\n[[case]]\nfile = \"{name}\"\nsha256 = \"{}\"\nexpect = \"{}\"\n",
            sha256_hex(bytes),
            golden(bytes)
        ));
    }
    let path = dir.join("MANIFEST.toml");
    if bless {
        std::fs::write(&path, &manifest).unwrap();
    }
    let committed =
        std::fs::read_to_string(&path).expect("run with REYIN_BLESS=1 once to create the manifest");
    assert_eq!(
        committed, manifest,
        "fixtures or results changed: review and bless"
    );
    for (name, bytes) in &files {
        let on_disk = std::fs::read(dir.join(name))
            .unwrap_or_else(|_| panic!("{name} is not committed; run with REYIN_BLESS=1"));
        assert_eq!(&on_disk, bytes, "{name} is stale; run with REYIN_BLESS=1");
    }
}

// ---- the producer corpus (F1-164, F1-151) -------------------------------------------------------------

/// F1-164: workbooks shaped like Excel 365, LibreOffice, Google Sheets, openpyxl and xlsxwriter load with
/// no error code of any kind, with the same table, including built-in number-format ids written with
/// their own records (44), shared strings with rich text and inline strings.
///
/// These are generated from the published shapes of the producers; **no file written by the real
/// programs was available**, so real exports are still to be added by hand before F1-049(b) is met.
#[test]
fn xlsx_producer_corpus_loads() {
    for (name, bytes) in producer_workbooks() {
        let t = read_with(&bytes, &opts()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(t.headers, PRODUCER_HEADERS, "{name}");
        assert_eq!(texts(&t), [PRODUCER_ROW], "{name}");
        assert!(t.rows[0].issues.is_empty(), "{name}");
        assert!(
            t.diagnostics
                .iter()
                .all(|d| d.severity != reyin_data::Severity::Error),
            "{name}: {:?}",
            codes(&t)
        );
        assert_eq!(t.rows[0].cells[2].kind, SourceKind::Date, "{name}");
    }
}

#[test]
fn xlsx_builtin_ids_may_be_redefined_only_as_plain_numbers() {
    let with = |custom: &[(u32, &str)], xfs: &[u32]| {
        let mut b = Book::one(sheet(
            &format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[ns("A2", "1", 1)])),
            "",
            "",
        ));
        b.styles = Some(styles(custom, xfs));
        read_with(&b.bytes(), &opts())
    };
    assert!(with(&[(44, "0.00"), (7, "#,##0")], &[0, 44]).is_ok());
    assert_eq!(
        with(&[(14, "yyyy")], &[0]).err().unwrap().code(),
        "E-XLSX-NUMFMT"
    );
    assert_eq!(
        with(&[(49, "0")], &[0]).err().unwrap().code(),
        "E-XLSX-NUMFMT"
    );
    assert_eq!(
        with(&[(44, "yyyy-mm-dd")], &[0]).err().unwrap().code(),
        "E-XLSX-NUMFMT"
    );
}

// ---- cells that are invisible in Excel -------------------------------------------------------

#[test]
fn xlsx_zero_height_row_hidden() {
    let rows = format!(
        "{}{}{}",
        hdr(),
        row_attrs(
            2,
            "ht=\"0\" customHeight=\"1\"",
            &[s("A2", "x"), n("B2", "1")]
        ),
        row(3, &[s("A3", "y"), n("B3", "2")])
    );
    let t = xlsx(&book(&rows));
    assert_eq!(
        t.rows.iter().map(|r| r.hidden).collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!(diag(&t, "W-ROW-HIDDEN").count, 1);
    let mut o = opts();
    o.hidden_rows = HiddenRows::Skip;
    assert_eq!(texts(&read_with(&book(&rows), &o).unwrap()), [["y", "2"]]);
    // A positive height and a bad height.
    let ok = format!(
        "{}{}",
        hdr(),
        row_attrs(2, "ht=\"15\"", &[s("A2", "x"), n("B2", "1")])
    );
    assert!(!xlsx(&book(&ok)).rows[0].hidden);
    let bad = format!("{}{}", hdr(), row_attrs(2, "ht=\"tall\"", &[s("A2", "x")]));
    assert_eq!(err(&book(&bad)).code(), "E-WORKBOOK-INVALID");
}

#[test]
fn xlsx_zero_width_col_hidden() {
    let rows = format!("{}{}", hdr(), row(2, &[s("A2", "x"), n("B2", "1")]));
    let b = Book::one(sheet(
        &rows,
        "<cols><col min=\"2\" max=\"2\" width=\"0\" customWidth=\"1\"/></cols>",
        "",
    ))
    .bytes();
    let d = diag(&xlsx(&b), "W-COLUMN-HIDDEN").clone();
    assert_eq!(
        (d.count, d.location.as_deref()),
        (1, Some("first at column B"))
    );
    let b = Book::one(sheet(
        &rows,
        "<cols><col min=\"2\" max=\"2\" width=\"8.43\"/></cols>",
        "",
    ))
    .bytes();
    assert!(!codes(&xlsx(&b)).contains(&"W-COLUMN-HIDDEN".to_owned()));
}

#[test]
fn xlsx_zero_height_default() {
    // `zeroHeight` hides rows by default: a row is visible only with `hidden="0"` or a positive height.
    let sheet_with = |rows: &str, zh: &str| {
        Book::one(sheet(
            rows,
            &format!("<sheetFormatPr zeroHeight=\"{zh}\"/>"),
            "",
        ))
        .bytes()
    };
    let rows = format!(
        "{}{}{}{}",
        row_attrs(1, "ht=\"15\"", &[s("A1", "h")]),
        row(2, &[s("A2", "plain")]),
        row_attrs(3, "hidden=\"0\"", &[s("A3", "shown")]),
        row_attrs(4, "ht=\"20\"", &[s("A4", "tall")])
    );
    let t = xlsx(&sheet_with(&rows, "1"));
    assert_eq!(
        t.rows.iter().map(|r| r.hidden).collect::<Vec<_>>(),
        [true, false, false]
    );
    let t = xlsx(&sheet_with(&rows, "0"));
    assert!(t.rows.iter().all(|r| !r.hidden));
    // After the data it would be inconsistent.
    let late = Book::one(sheet(&rows, "", "<sheetFormatPr zeroHeight=\"1\"/>")).bytes();
    assert_eq!(err(&late).code(), "E-WORKBOOK-INVALID");
}

// ---- locale-dependent built-in ids ----------------------------------------------------------

#[test]
fn numfmt_cjk_builtin_ids() {
    let at = |id: u32| {
        let mut b = Book::one(sheet(
            &format!(
                "{}{}",
                row(1, &[s("A1", "d")]),
                row(2, &[ns("A2", "45292", 1)])
            ),
            "",
            "",
        ));
        b.styles = Some(styles(&[], &[0, id]));
        read_with(&b.bytes(), &opts())
    };
    // Dates and times that do not depend on the locale.
    for (id, want) in [
        (27u32, "2024-01-01"),
        (28, "2024-01-01"),
        (29, "2024-01-01"),
        (30, "2024-01-01"),
        (31, "2024-01-01"),
        (36, "2024-01-01"),
        (50, "2024-01-01"),
        (51, "2024-01-01"),
        (54, "2024-01-01"),
        (57, "2024-01-01"),
        (58, "2024-01-01"),
        (32, "00:00:00"),
        (33, "00:00:00"),
    ] {
        assert_eq!(texts(&at(id).unwrap()), [[want]], "{id}");
    }
    // The ids whose meaning depends on the Excel locale are a file-level error, never a guess.
    for id in [34u32, 35, 52, 53, 55, 56] {
        let e = at(id).err().unwrap();
        assert_eq!(e.code(), "E-XLSX-NUMFMT", "{id}");
    }
    // Unused, they are harmless.
    let mut b = Book::one(sheet(
        &format!(
            "{}{}",
            row(1, &[s("A1", "d")]),
            row(2, &[ns("A2", "45292", 0)])
        ),
        "",
        "",
    ));
    b.styles = Some(styles(&[], &[0, 34]));
    assert!(read_with(&b.bytes(), &opts()).is_ok());
}

#[test]
fn xlsx_zero_loss_codes_are_flagged() {
    let mut b = Book::one(sheet(
        &format!(
            "{}{}",
            row(1, &[s("A1", "z")]),
            row(2, &[ns("A2", "1234567", 1)])
        ),
        "",
        "",
    ));
    b.styles = Some(styles(&[(164, "00000-0000")], &[0, 164]));
    let t = xlsx(&b.bytes());
    assert_eq!(texts(&t), [["1234567"]]);
    assert_eq!(diag(&t, "W-CELL-ZERO-FORMAT-SKIPPED").count, 1);
}

// ---- the lows: skipped rows, names, BOM, attribute spellings --------------------------------------------

#[test]
fn skipped_rows_are_never_converted() {
    // Row 1 is above `skip_rows`: a shared-string index outside the table there is never looked at.
    let rows = format!(
        "{}{}{}",
        row(1, &["<c r=\"A1\" t=\"s\"><v>99</v></c>".to_owned()]),
        row(2, &[s("A2", "sku")]),
        row(3, &[s("A3", "x")])
    );
    let mut o = opts();
    o.skip_rows = 1;
    assert_eq!(texts(&read_with(&book(&rows), &o).unwrap()), [["x"]]);
    assert_eq!(err(&book(&rows)).code(), "E-XLSX-SST-INDEX");
}

#[test]
fn sheet_names_hold_no_control_or_bidi_characters() {
    for name in ["a&#x9B;b", "a&#x202E;b", "a&#x7F;b"] {
        let b = Book::new(vec![Sheet::new(name, sheet(&hdr(), "", ""))]).bytes();
        assert_eq!(err(&b).code(), "E-WORKBOOK-INVALID", "{name}");
    }
}

#[test]
fn xlsx_rid_two_uris_rejected() {
    let wb = format!(
        r#"<?xml version="1.0"?><workbook xmlns="{NS}" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:q="http://purl.oclc.org/ooxml/officeDocument/relationships"><sheets><sheet name="Data" sheetId="1" q:id="rId2" r:id="rId1"/></sheets></workbook>"#
    );
    let b = replace_part(
        &Book::one(sheet(&hdr(), "", "")),
        "xl/workbook.xml",
        wb.as_bytes(),
    );
    assert_eq!(err(&b).code(), "E-XML-ATTR-DUP");
}

#[test]
fn two_byte_order_marks_are_rejected() {
    let mut x = vec![0xEF, 0xBB, 0xBF, 0xEF, 0xBB, 0xBF];
    x.extend_from_slice(sheet(&hdr(), "", "").as_bytes());
    let b = replace_part(
        &Book::one(sheet(&hdr(), "", "")),
        "xl/worksheets/sheet1.xml",
        &x,
    );
    assert_eq!(err(&b).code(), "E-XML-MALFORMED");
}

#[test]
fn namespace_declarations_in_scope_are_bounded() {
    let decls = |n: usize| {
        (0..n)
            .map(|i| format!(" xmlns:p{i}=\"u{i}\""))
            .collect::<String>()
    };
    let nest = |levels: usize, per: usize| {
        let open: String = (0..levels)
            .map(|l| {
                format!(
                    "<a{}>",
                    decls(per).replace("xmlns:p", &format!("xmlns:l{l}p"))
                )
                .replace("<a ", "<a ")
            })
            .collect();
        let close = "</a>".repeat(levels);
        format!(
            "<?xml version=\"1.0\"?><worksheet xmlns=\"{NS}\"><extLst>{open}{close}</extLst><sheetData/></worksheet>"
        )
    };
    let ok = replace_part(
        &Book::one(sheet(&hdr(), "", "")),
        "xl/worksheets/sheet1.xml",
        nest(3, 16).as_bytes(),
    );
    assert!(read_with(&ok, &opts()).is_ok());
    let bad = replace_part(
        &Book::one(sheet(&hdr(), "", "")),
        "xl/worksheets/sheet1.xml",
        nest(6, 16).as_bytes(),
    );
    assert_eq!(err(&bad).code(), "E-XML-NS");
}

// ---- every section of a custom number format counts ---------------------------------------------

fn serial_under(code: &str, serial: &str) -> Result<reyin_data::Table, reyin_data::DataError> {
    let mut b = Book::one(sheet(
        &format!(
            "{}{}",
            row(1, &[s("A1", "d")]),
            row(2, &[ns("A2", serial, 1)])
        ),
        "",
        "",
    ));
    b.styles = Some(styles(
        &[(
            164,
            &code
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;"),
        )],
        &[0, 164],
    ));
    read_with(&b.bytes(), &opts())
}

#[test]
fn numfmt_sections_that_disagree_are_refused() {
    // Time for values below 1, date otherwise: the class depends on the value, so it is not guessed.
    for code in [
        "[<1]h:mm;yyyy-mm-dd",
        "[<1]h:mm;[>=1]yyyy-mm-dd hh:mm",
        "yyyy-mm-dd;0",
        "[h]:mm;h:mm",
    ] {
        for serial in ["45292.5", "0.5"] {
            let e = serial_under(code, serial)
                .err()
                .unwrap_or_else(|| panic!("{code} {serial} was accepted"));
            assert_eq!(e.code(), "E-XLSX-NUMFMT", "{code}");
            assert!(e.to_string().contains("disagree"), "{e}");
        }
    }
    // Unused, such a format is harmless.
    let mut b = Book::one(sheet(
        &format!("{}{}", row(1, &[s("A1", "d")]), row(2, &[ns("A2", "5", 0)])),
        "",
        "",
    ));
    b.styles = Some(styles(&[(164, "[&lt;1]h:mm;yyyy-mm-dd")], &[0, 164]));
    assert!(read_with(&b.bytes(), &opts()).is_ok());
}

#[test]
fn numfmt_sections_that_agree_are_one_class() {
    let cases: [(&str, &str, &str); 8] = [
        ("[Red]yyyy-mm-dd;[Blue]yyyy-mm-dd", "45292", "2024-01-01"),
        ("[$-409]yyyy-mm-dd;@", "45292", "2024-01-01"),
        ("[$-409]h:mm AM/PM;[Red]h:mm AM/PM;;@", "0.5", "12:00:00"),
        ("h:mm;\"n/a\"", "0.5", "12:00:00"),
        ("yyyy-mm-dd;;", "45292", "2024-01-01"),
        ("[Red]0.00;[Blue]-0.00;0;@", "4.5", "4.5"),
        ("0.00;[Red]\\(0.00\\)", "4.5", "4.5"),
        ("@;@", "4.5", "4.5"),
    ];
    for (code, serial, want) in cases {
        assert_eq!(
            texts(&serial_under(code, serial).unwrap()),
            [[want]],
            "{code}"
        );
    }
}
