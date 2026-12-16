//! CSV and TSV conformance vectors of spec F1 (section 3, 8 and 10.2), named
//! after the checks of the specification.
#![cfg(feature = "csv")]
#![allow(clippy::unwrap_used)]

mod common;

use common::{codes, csv, diag, fixture, read_bytes, texts};
use reyin_data::{
    EncodingLabel, Format, HeaderMode, HeaderReason, RaggedMode, ReadOptions, Severity, Source,
    read,
};

fn with(format: Format, f: impl FnOnce(&mut ReadOptions)) -> ReadOptions {
    let mut o = ReadOptions::for_format(format);
    f(&mut o);
    o
}

fn read_with(bytes: &[u8], o: &ReadOptions) -> Result<reyin_data::Table, reyin_data::DataError> {
    read(Source::Bytes(bytes), o)
}

#[test]
fn read_without_format_errors() {
    let e = read(Source::Bytes(b"a\n1\n"), &ReadOptions::default())
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-FORMAT-REQUIRED");
}

#[test]
fn ods_is_not_implemented_yet_and_xlsx_needs_its_feature() {
    let e = read_bytes(Format::Ods, b"x").err().unwrap();
    assert_eq!(e.code(), "E-UNSUPPORTED");
    let e = read_bytes(Format::Xlsx, b"x").err().unwrap();
    // With the feature the bytes are judged (not a zip); without it the format is unsupported.
    let want = if cfg!(feature = "xlsx") {
        "E-FORMAT-MISMATCH"
    } else {
        "E-UNSUPPORTED"
    };
    assert_eq!(e.code(), want);
}

#[test]
fn crlf_lf_cr_mix() {
    let a = csv(&fixture("csv/basic-comma.csv"));
    for f in ["csv/basic-crlf.csv", "csv/mixed-terminators.csv"] {
        let b = csv(&fixture(f));
        assert_eq!(texts(&a), texts(&b), "{f}");
        assert_eq!(a.headers, b.headers);
        let lines: Vec<u64> = b.rows.iter().map(|r| r.origin.line).collect();
        assert_eq!(lines, [2, 3, 4], "{f}");
    }
}

#[test]
fn enc_vectors_give_the_same_table() {
    let base = csv(&fixture("csv/basic-comma.csv"));
    for (f, enc, warn) in [
        ("csv/utf8-bom.csv", "utf-8", None),
        ("csv/utf16le-bom.csv", "utf-16le", None),
        ("csv/utf16be-bom.csv", "utf-16be", None),
        ("csv/utf16le-nobom.csv", "utf-16le", Some("W-ENC-GUESSED")),
    ] {
        let t = csv(&fixture(f));
        assert_eq!(t.headers, base.headers, "{f}");
        assert_eq!(texts(&t), texts(&base), "{f}");
        assert_eq!(t.source.encoding.as_ref().unwrap().0, enc, "{f}");
        assert_eq!(codes(&t).first().map(String::as_str), warn, "{f}");
    }
}

#[test]
fn cp1252_semicolon_file() {
    let t = csv(&fixture("csv/semicolon-decimal-comma-cp1252.csv"));
    assert_eq!(t.headers, ["sku", "name", "price", "date"]);
    assert_eq!(t.rows[0].cells[1].text, "Café A");
    assert_eq!(t.rows[0].cells[2].text, "12,50"); // locale typing happens later, not in the reader
    assert_eq!(diag(&t, "W-ENC-FALLBACK").severity, Severity::Warning);
}

#[test]
fn bom_double_and_inside_field_are_kept_and_flagged() {
    let t = csv(&fixture("csv/bom-double.csv"));
    assert_eq!(t.headers[0], "\u{FEFF}sku");
    assert_eq!(diag(&t, "W-CHAR-ZWNBSP").count, 1);
    let t = csv(&fixture("csv/bom-inside-field.csv"));
    assert_eq!(t.rows[0].cells[0].text, "A-\u{FEFF}100");
    assert!(codes(&t).contains(&"W-CHAR-ZWNBSP".to_owned()));
}

#[test]
fn bom_override_conflict() {
    let o = with(Format::Csv, |o| {
        o.encoding = Some(EncodingLabel("utf-8".into()))
    });
    let e = read_with(&fixture("csv/utf16le-bom.csv"), &o)
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-ENC-BOM-MISMATCH");
}

#[test]
fn sep_line_honoured() {
    let t = csv(&fixture("csv/sep-line.csv"));
    assert_eq!(t.headers.len(), 4);
    assert_eq!(t.rows[0].origin.line, 3); // physical lines count the dropped line
    assert!(codes(&t).contains(&"W-SEP-LINE".to_owned()));
    // An explicit delimiter wins over the line, which is still dropped.
    let o = with(Format::Csv, |o| o.delimiter = Some(b'|'));
    let t = read_with(b"sep=;\na;b\n1;2\n", &o).unwrap();
    assert_eq!(t.headers, ["a;b"]);
    // Only a candidate delimiter makes a sep line.
    let t = csv(b"sep=x\n1\n");
    assert_eq!(t.headers, ["sep=x"]);
}

#[test]
fn semicolon_tab_and_pipe_sniffing() {
    for (f, d) in [
        ("csv/pipe.csv", '|'),
        ("csv/tsv-basic.tsv", '\t'),
        ("csv/sep-line.csv", ';'),
    ] {
        let t = csv(&fixture(f));
        assert_eq!(t.headers, ["sku", "name", "price", "date"], "{f} {d:?}");
    }
    let t = csv(b"sku;price\nA-1;12,50\nB-2;3,00\n");
    assert_eq!(t.headers, ["sku", "price"]);
    assert_eq!(t.rows[0].cells[1].text, "12,50");
    let t = csv(b"a\tb\n1\t2\n");
    assert_eq!(t.headers, ["a", "b"]);
}

#[test]
fn tie_break_order() {
    // Both `,` and `;` give two consistent columns: the comma wins.
    let t = csv(b"a,b;c\n1,2;3\n");
    assert_eq!(t.headers, ["a", "b;c"]);
    // `;` gives three and beats `,` which gives two.
    let t = csv(b"a,b;c;d\n1,2;3;4\n");
    assert_eq!(t.headers, ["a,b", "c", "d"]);
}

#[test]
fn single_column_defaults_to_comma() {
    let t = csv(&fixture("csv/single-column.csv"));
    assert_eq!(t.headers, ["sku"]);
    assert_eq!(texts(&t), [["A-100"], ["B-200"]]);
    // The single column holds a delimiter-looking character only inside quotes.
    let t = csv(b"note\n\"a,b\"\n");
    assert_eq!(t.rows[0].cells[0].text, "a,b");
}

#[test]
fn tsv_is_csv_with_tab() {
    let t = read_bytes(Format::Tsv, &fixture("csv/tsv-quoted-tab.tsv")).unwrap();
    assert_eq!(t.rows[0].cells[1].text, "Ana\tExample");
    // A TSV that is really semicolon separated is sniffed, with a warning.
    let t = read_bytes(Format::Tsv, b"a;b\n1;2\n").unwrap();
    assert_eq!(t.headers, ["a", "b"]);
    assert!(codes(&t).contains(&"W-DELIM-OVERRIDE".to_owned()));
    // A single-column TSV stays TAB with no warning.
    let t = read_bytes(Format::Tsv, b"a\n1\n").unwrap();
    assert!(t.diagnostics.is_empty());
}

#[test]
fn quoted_newlines_and_commas() {
    let t = csv(&fixture("csv/quoted-newlines.csv"));
    assert_eq!(t.rows[0].cells[1].text, "Ana\r\n\"Example\"");
    // Physical line numbers survive the quoted line break.
    assert_eq!(t.rows[1].origin.line, 4);
    let t = csv(b"note\n\"line one\nline two, with comma\"\n");
    assert_eq!(t.rows[0].cells[0].text, "line one\nline two, with comma");
    let o = with(Format::Csv, |o| o.delimiter = Some(b';'));
    let t = read_with(b"a;b\n\"x;y\";2\n", &o).unwrap();
    assert_eq!(t.rows[0].cells[0].text, "x;y");
}

#[test]
fn unterminated_quote_and_stray_quote() {
    let e = read_bytes(Format::Csv, &fixture("csv/unterminated.csv"))
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-CSV-UNTERMINATED");
    assert!(e.to_string().contains("row 1"), "{e}");
    let e = read_bytes(Format::Csv, &fixture("csv/stray-quote.csv"))
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-CSV-STRAY-QUOTE");
    // Text after a closing quote is also stray.
    for bad in [&b"a\n\"x\"y\n"[..], b"a\n\"\"\"x\"y\n", b"a\n x\"y\n"] {
        assert_eq!(
            read_bytes(Format::Csv, bad).err().unwrap().code(),
            "E-CSV-STRAY-QUOTE"
        );
    }
    // The row number is the data row being read.
    let e = read_bytes(Format::Csv, b"a\n1\n2\n3\"\n").err().unwrap();
    assert!(e.to_string().contains("row 3"), "{e}");
}

#[test]
fn header_default_present_and_auto_vectors() {
    assert_eq!(ReadOptions::default().header, HeaderMode::Present);
    let t = csv(&fixture("csv/header-auto-no.csv")); // default: header present
    assert_eq!(t.headers[0], "A-100");
    assert_eq!(t.header_decision.reason, HeaderReason::Default);
    assert!(!t.header_decision.needs_confirmation);

    let auto = |b: &[u8], hints: &[&str]| {
        let o = with(Format::Csv, |o| {
            o.header = HeaderMode::Auto;
            o.header_hints = hints.iter().map(|s| (*s).to_owned()).collect();
        });
        read_with(b, &o).unwrap()
    };
    let yes = auto(&fixture("csv/header-auto-yes.csv"), &[]);
    assert_eq!(yes.header_decision.value, HeaderMode::Present);
    assert_eq!(yes.header_decision.reason, HeaderReason::Heuristic);
    assert!(yes.header_decision.needs_confirmation);
    assert_eq!(yes.headers[0], "sku");

    let no = auto(&fixture("csv/header-auto-no.csv"), &[]);
    assert_eq!(no.header_decision.value, HeaderMode::Absent);
    assert_eq!(no.headers, ["column_1", "column_2", "column_3", "column_4"]);
    assert_eq!(no.rows.len(), 3);
    assert_eq!(no.rows[0].origin.row_no(), 1);

    let hinted = auto(&fixture("csv/header-auto-yes.csv"), &["SKU"]);
    assert_eq!(hinted.header_decision.reason, HeaderReason::Hints);
    assert!(!hinted.header_decision.needs_confirmation);

    // A forced absent header keeps no names (today's has_headers = false).
    let o = with(Format::Csv, |o| o.header = HeaderMode::Absent);
    let t = read_with(b"1,2\n3,4\n", &o).unwrap();
    assert!(t.headers.is_empty());
    assert_eq!(texts(&t), [["1", "2"], ["3", "4"]]);
    assert_eq!(t.header_decision.reason, HeaderReason::Requested);
}

#[test]
fn duplicate_and_empty_headers() {
    let t = csv(&fixture("csv/dup-headers.csv"));
    assert_eq!(t.headers, ["name", "sku", "name_2", "name_3"]);
    assert_eq!(diag(&t, "W-HEADER-DUP").count, 2);
    let t = csv(&fixture("csv/empty-header.csv"));
    assert_eq!(t.headers[2], "column_3");
    let t = csv(b" sku , name \n1,2\n");
    assert_eq!(t.headers, ["sku", "name"]); // header cells are trimmed
    assert_eq!(t.rows[0].cells[0].text, "1");
}

#[test]
fn leading_blank_columns_are_retained() {
    let t = csv(&fixture("csv/leading-blank-columns.csv"));
    assert_eq!(t.headers, ["column_1", "column_2", "sku", "name"]);
    assert_eq!(t.rows[0].cells[0].text, "");
    assert_eq!(t.rows[0].cells[2].text, "A-100");
    assert_eq!(t.column("sku"), Some(2));
}

#[test]
fn ragged_rows_default_and_pad_mode() {
    let t = csv(&fixture("csv/ragged.csv"));
    assert_eq!(t.rows.len(), 5, "the rest of the file is returned");
    let bad: Vec<u64> = t
        .rows
        .iter()
        .filter(|r| r.issues.iter().any(|i| i.code == "E-ROW-RAGGED"))
        .map(|r| r.origin.row_no())
        .collect();
    assert_eq!(bad, [2, 4]);
    assert!(t.rows.iter().all(|r| r.cells.len() == 4));
    let o = with(Format::Csv, |o| o.ragged = RaggedMode::Pad);
    let t = read_with(&fixture("csv/ragged.csv"), &o).unwrap();
    let bad: Vec<u64> = t
        .rows
        .iter()
        .filter(|r| !r.issues.is_empty())
        .map(|r| r.origin.row_no())
        .collect();
    assert_eq!(bad, [4], "the long row still errors");
    assert_eq!(t.rows[1].cells[3].text, "");
    assert_eq!(diag(&t, "W-ROW-PADDED").count, 1);
}

#[test]
fn blank_rows_dropped_and_numbered() {
    let t = csv(&fixture("csv/blank-rows.csv"));
    assert_eq!(t.rows.len(), 3);
    assert_eq!(diag(&t, "W-ROW-EMPTY-DROPPED").count, 3);
    // Dropped rows keep their numbers (RR-01, RR-01a); lines are physical.
    let idx: Vec<(u64, u64)> = t
        .rows
        .iter()
        .map(|r| (r.origin.index, r.origin.line))
        .collect();
    assert_eq!(idx, [(0, 2), (2, 4), (4, 6)]);
    let nos: Vec<u64> = t.rows.iter().map(|r| r.origin.row_no()).collect();
    assert_eq!(nos, [1, 3, 5]);
    // Empty and header-only inputs.
    let t = csv(b"");
    assert!(t.headers.is_empty() && t.rows.is_empty());
    assert_eq!(t.header_decision.reason, HeaderReason::NoRows);
    let t = csv(b"a,b\n");
    assert_eq!(t.headers, ["a", "b"]);
    assert!(t.rows.is_empty());
    let t = csv(b"a,b\n1,2\n,\n");
    assert_eq!(t.rows.len(), 1);
}

#[test]
fn skip_rows_and_hash_lines() {
    let o = with(Format::Csv, |o| o.skip_rows = 2);
    let t = read_with(b"Title banner\n\nsku,name\nA,b\n", &o).unwrap();
    assert_eq!(t.headers, ["sku", "name"]);
    assert_eq!(t.rows[0].origin.line, 4);
    assert_eq!(t.rows[0].origin.row_no(), 1);
    // Comment lines are never recognised.
    let t = csv(b"a,b\n#x,y\n");
    assert_eq!(t.rows[0].cells[0].text, "#x");
    // skip_rows past the end is an empty table, not a panic.
    let o = with(Format::Csv, |o| o.skip_rows = 50);
    assert!(read_with(b"a\n1\n", &o).unwrap().rows.is_empty());
}

#[test]
fn text_is_not_altered() {
    let t = csv(&fixture("csv/leading-zeros.csv"));
    assert_eq!(t.rows[0].cells[0].text, "00123");
    assert_eq!(t.rows[0].cells[2].text, "0123456789012");
    let t = csv(&fixture("csv/formula-like.csv"));
    assert_eq!(texts(&t), [["=1+1", "+49 30 1234", "-5", "@x"]]);
    assert!(
        t.diagnostics.is_empty(),
        "formula-looking text is not flagged"
    );
    // Inner and outer spaces of data cells are kept.
    let t = csv(b"a,b\n x , y \n");
    assert_eq!(t.rows[0].cells[0].text, " x ");
}

#[test]
fn control_bidi_and_printer_characters() {
    let t = csv(&fixture("csv/controls.csv"));
    assert_eq!(t.rows[0].cells[1].text, "a\u{1}b\u{1b}c");
    assert_eq!(diag(&t, "W-CHAR-CONTROL").count, 2);
    let t = csv(&fixture("csv/bidi.csv"));
    assert_eq!(diag(&t, "W-CHAR-BIDI").count, 2);
    let t = csv(&fixture("csv/printer-chars.csv"));
    // Kept unchanged; ordinary punctuation and `^`/`~` are not flagged here
    // (W-CHAR-PRINTER is raised at mapping time).
    assert_eq!(t.rows[0].cells[1].text, "^FDhello^FS");
    assert_eq!(t.rows[3].cells[1].text, "say \"hi\" \\");
    assert!(!codes(&t).iter().any(|c| c == "W-CHAR-PRINTER"));
}

#[test]
fn invalid_utf8_fallback_and_override() {
    let t = csv(&fixture("csv/invalid-utf8.csv"));
    assert_eq!(t.rows[0].cells[1].text, "Café");
    assert!(codes(&t).contains(&"W-ENC-FALLBACK".to_owned()));
    let o = with(Format::Csv, |o| {
        o.encoding = Some(EncodingLabel("utf-8".into()))
    });
    let e = read_with(&fixture("csv/invalid-utf8.csv"), &o)
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-ENC-INVALID");
    assert!(e.to_string().contains("offset"));
    let o = with(Format::Csv, |o| {
        o.encoding = Some(EncodingLabel("iso-8859-1".into()))
    });
    let t = read_with(b"a\n\x80\n", &o).unwrap();
    assert_eq!(t.rows[0].cells[0].text, "\u{20AC}");
    let o = with(Format::Csv, |o| {
        o.encoding = Some(EncodingLabel("nope".into()))
    });
    assert_eq!(
        read_with(b"a\n", &o).err().unwrap().code(),
        "E-ENC-UNSUPPORTED"
    );
}

#[test]
fn nul_bytes() {
    let e = read_bytes(Format::Csv, &fixture("csv/nul-byte.csv"))
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-NUL");
    assert!(e.to_string().contains("offset 10"), "{e}");
    // NUL bytes that are UTF-16 transport are fine (nul_in_utf16_ok).
    assert!(read_bytes(Format::Csv, &fixture("csv/utf16le-bom.csv")).is_ok());
}

#[test]
fn format_mismatch_rejected() {
    let e = read_bytes(Format::Csv, &fixture("csv/actually-zip.csv"))
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-FORMAT-MISMATCH");
    let e = read_bytes(
        Format::Tsv,
        &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0],
    )
    .err()
    .unwrap();
    assert_eq!(e.code(), "E-FORMAT-MISMATCH");
}

#[test]
fn explicit_delimiter_is_validated() {
    for bad in [b'"', b'\n', b'\r', 0xC3] {
        let o = with(Format::Csv, |o| o.delimiter = Some(bad));
        assert_eq!(
            read_with(b"a,b\n", &o).err().unwrap().code(),
            "E-OPT-DELIMITER"
        );
    }
}

#[test]
fn error_rows_use_row_no_and_show_source_line() {
    let t = csv(b"a,b\n1,2\n\n3\n");
    let issue = &t.rows[1].issues[0];
    assert_eq!(t.rows[1].origin.row_no(), 3); // the blank row consumed number 2
    assert_eq!(issue.location.as_deref(), Some("row 3 (line 4)"));
}

#[test]
fn source_hash_and_facts() {
    let o = with(Format::Csv, |o| o.name = Some("orders.csv".into()));
    let t = read_with(b"abc", &o).unwrap();
    assert_eq!(
        t.source.sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(t.source.byte_len, 3);
    assert_eq!(t.source.name.as_deref(), Some("orders.csv"));
    assert_eq!(t.source.format, Format::Csv);
}

#[test]
fn diagnostic_redacts_long_text() {
    // Reader errors never echo more than 40 characters of cell text.
    let long = "x".repeat(500);
    let e = read_bytes(Format::Csv, format!("a\n{long}\"\n").as_bytes())
        .err()
        .unwrap();
    assert!(e.to_string().len() < 120, "{e}");
}

#[test]
fn readers_work_over_io_readers() {
    let t = read(
        Source::reader(std::io::Cursor::new(b"a,b\n1,2\n".to_vec())),
        &ReadOptions::for_format(Format::Csv),
    )
    .unwrap();
    assert_eq!(t.rows.len(), 1);
    assert_eq!(t.source.byte_len, 8);
}
