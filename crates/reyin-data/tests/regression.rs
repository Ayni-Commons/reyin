//! Regression tests for the CSV and JSON readers.
#![cfg(all(feature = "csv", feature = "json"))]
#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use reyin_data::{
    DataError, EncodingLabel, Format, HeaderMode, Limits, RaggedMode, ReadOptions, Source, Table,
    read,
};

fn run(format: Format, bytes: &[u8]) -> Result<Table, DataError> {
    read(Source::Bytes(bytes), &ReadOptions::for_format(format))
}

fn limit_row(e: &DataError) -> u64 {
    match e {
        DataError::TooLarge { row_no, .. } => row_no.unwrap_or(0),
        other => panic!("not a limit error: {other}"),
    }
}

fn header512() -> String {
    (0..512)
        .map(|i| format!("c{i}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// 202 KB of CSV that would pad to 51.2 million cells.
#[test]
fn padding_bomb_csv_fails_fast_with_e_limit_cells() {
    let mut s = header512();
    s.push('\n');
    s.push_str(&"a\n".repeat(100_000));
    let start = Instant::now();
    let e = run(Format::Csv, s.as_bytes()).err().unwrap();
    assert_eq!(e.code(), "E-LIMIT-CELLS");
    // It stops long before the last row: at most 5,000,000 / 512 rows were built.
    assert!(limit_row(&e) <= 5_000_000 / 512 + 1, "{e}");
    assert!(start.elapsed() < Duration::from_secs(5));
    // The same in pad mode.
    let mut o = ReadOptions::for_format(Format::Csv);
    o.ragged = RaggedMode::Pad;
    let e = read(Source::Bytes(s.as_bytes()), &o).err().unwrap();
    assert_eq!(e.code(), "E-LIMIT-CELLS");
    // And without a header.
    let mut o = ReadOptions::for_format(Format::Csv);
    o.header = HeaderMode::Absent;
    let mut s2 = header512();
    s2.push('\n');
    s2.push_str(&"a\n".repeat(100_000));
    assert_eq!(
        read(Source::Bytes(s2.as_bytes()), &o).err().unwrap().code(),
        "E-LIMIT-CELLS"
    );
}

/// 304 KB of JSON (512 keys, then empty objects).
#[test]
fn padding_bomb_json_and_ndjson_fail_fast() {
    let first: Vec<String> = (0..512).map(|i| format!("\"k{i}\":1")).collect();
    let first = format!("{{{}}}", first.join(","));
    let js = format!("[{first}{}]", ",{}".repeat(100_000));
    let e = run(Format::Json, js.as_bytes()).err().unwrap();
    assert_eq!(e.code(), "E-LIMIT-CELLS");
    assert!(limit_row(&e) <= 5_000_000 / 512 + 1, "{e}");
    let nd = format!("{first}\n{}", "{}\n".repeat(100_000));
    let e = run(Format::Ndjson, nd.as_bytes()).err().unwrap();
    assert_eq!(e.code(), "E-LIMIT-CELLS");
    // Rows with one key each, then late keys: the final padding is checked
    // before it allocates.
    let mut nd = String::from("{\"k0\":1}\n").repeat(20_000);
    for i in 1..512 {
        nd.push_str(&format!("{{\"k{i}\":1}}\n"));
    }
    let e = run(Format::Ndjson, nd.as_bytes()).err().unwrap();
    assert_eq!(e.code(), "E-LIMIT-CELLS");
    // Bad records are padded too.
    let bad = format!("{first}\n{}", "[1]\n".repeat(100_000));
    assert_eq!(
        run(Format::Ndjson, bad.as_bytes()).err().unwrap().code(),
        "E-LIMIT-CELLS"
    );
}

#[test]
fn total_cells_limit_is_adjustable_and_clamped() {
    let l = Limits::builder().max_cells(10).build();
    let mut o = ReadOptions::for_format(Format::Csv);
    o.limits = l;
    // Five rows of two cells fit; a sixth does not (header names are not data cells).
    assert!(read(Source::Bytes(b"a,b\n1,2\n3,4\n5,6\n7,8\n9,0\n"), &o).is_ok());
    let e = read(Source::Bytes(b"a,b\n1,2\n3,4\n5,6\n7,8\n9,0\n1,1\n"), &o)
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-LIMIT-CELLS");
    let raised = Limits::builder().max_cells(u64::MAX).build();
    assert_eq!(raised.max_cells, 20_000_000);
    let from_json: Limits = serde_json::from_str("{\"maxCells\": 99999999999}").unwrap();
    assert_eq!(from_json.max_cells, 20_000_000);
    assert_eq!(Limits::default().max_cells, 5_000_000);
}

/// S2: 512 identical 65,000-byte header names rename in linear time.
///
/// The bound is relative, so it does not depend on the load of the machine: the best of three
/// runs with 128 names is compared with the best of three with 512 (four times the names). A
/// linear rename takes about four times as long; a quadratic one sixteen times. The limit is
/// ten times (six was tried and failed twice in five runs at a load average of 38, with ratios of
/// 6.5 and 7.7), with a floor of 5 ms on the small run so timer noise cannot decide it.
#[test]
fn duplicate_header_bomb_is_linear() {
    let name = "h".repeat(65_000);
    let best_of_three = |n: usize| {
        let s = vec![name.as_str(); n].join(",");
        (0..3)
            .map(|_| {
                let start = Instant::now();
                let t = run(Format::Csv, s.as_bytes()).unwrap();
                let took = start.elapsed();
                assert_eq!(t.headers.len(), n);
                assert_eq!(t.headers[1], format!("{name}_2"));
                assert_eq!(t.headers[n - 1], format!("{name}_{n}"));
                took
            })
            .min()
            .unwrap()
    };
    let small = best_of_three(128).max(Duration::from_millis(5));
    let large = best_of_three(512);
    assert!(
        large < small * 10,
        "512 names took {large:?}, 128 names took {small:?}: not linear"
    );
}

/// S3: NUL in a JSON key.
#[test]
fn nul_in_json_keys_is_a_record_error() {
    let t = run(Format::Json, br#"[{"a\u0000b":"x"},{"ok":"y"}]"#).unwrap();
    assert!(t.headers.iter().all(|h| !h.contains('\0')));
    assert_eq!(t.rows[0].issues[0].code, "E-NUL");
    assert_eq!(t.rows[1].cells[0].text, "y");
    let t = run(Format::Ndjson, b"{\"a\\u0000b\":1}\n{\"ok\":2}\n").unwrap();
    assert_eq!(t.rows[0].issues[0].code, "E-NUL");
    assert_eq!(t.headers, ["ok"]);
}

/// S5: huge keys and strings are rejected before they are copied around.
#[test]
fn huge_json_keys_and_values_hit_the_cell_limit() {
    let key = "k".repeat(70_000);
    let e = run(Format::Json, format!("[{{\"{key}\":1}}]").as_bytes())
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-LIMIT-CELL");
    let e = run(Format::Ndjson, format!("{{\"{key}\":1}}\n").as_bytes())
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-LIMIT-CELL");
    let val = "v".repeat(500_000);
    let e = run(Format::Json, format!("[{{\"a\":\"{val}\"}}]").as_bytes())
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-LIMIT-CELL");
    // Escapes of a maximum-size value still fit.
    let esc = "\\u00e9".repeat(30_000); // 60,000 bytes decoded
    let t = run(Format::Json, format!("[{{\"a\":\"{esc}\"}}]").as_bytes()).unwrap();
    assert_eq!(t.rows[0].cells[0].text.chars().count(), 30_000);
}

/// Generated headers always need confirmation.
#[test]
fn auto_with_generated_headers_needs_confirmation() {
    let mut o = ReadOptions::for_format(Format::Csv);
    o.header = HeaderMode::Auto;
    let t = read(
        Source::Bytes(&common::fixture("csv/header-auto-no.csv")),
        &o,
    )
    .unwrap();
    assert_eq!(t.header_decision.value, HeaderMode::Absent);
    assert!(t.header_decision.needs_confirmation);
    o.header_hints = vec!["nomatch".into()];
    let t = read(
        Source::Bytes(&common::fixture("csv/header-auto-yes.csv")),
        &o,
    )
    .unwrap();
    assert!(t.header_decision.needs_confirmation);
}

/// The row limit counts kept rows; spacer rows are free.
#[test]
fn row_limit_ignores_dropped_blank_rows() {
    let mut s = String::from("a\n");
    s.push_str(&"x\n".repeat(50_000));
    s.push('\n');
    s.push_str(&"x\n".repeat(50_000));
    s.push_str(&"\n".repeat(1000));
    let t = run(Format::Csv, s.as_bytes()).unwrap();
    assert_eq!(t.rows.len(), 100_000);
    assert_eq!(
        t.rows[50_000].origin.row_no(),
        50_002,
        "the spacer kept its number"
    );
    s.push_str("x\n");
    assert_eq!(
        run(Format::Csv, s.as_bytes()).err().unwrap().code(),
        "E-LIMIT-ROWS"
    );
    // Leading blank lines before the data are not a problem either.
    let lead = format!("{}a\nx\n", "\n".repeat(200_000));
    assert_eq!(run(Format::Csv, lead.as_bytes()).unwrap().rows.len(), 1);
}

/// Blank rows before the first data row keep their numbers.
#[test]
fn leading_blank_rows_before_headerless_data_consume_numbers() {
    let mut o = ReadOptions::for_format(Format::Csv);
    o.header = HeaderMode::Absent;
    let t = read(Source::Bytes(b"\n\n1,2\n3,4"), &o).unwrap();
    let nos: Vec<u64> = t.rows.iter().map(|r| r.origin.row_no()).collect();
    assert_eq!(nos, [3, 4]);
    assert_eq!(t.rows[0].origin.line, 3);
    // Before a header they are not rows.
    let t = run(Format::Csv, b"\n\na,b\n1,2").unwrap();
    assert_eq!(t.rows[0].origin.row_no(), 1);
}

/// A `records` value that is not an array is a shape error.
#[test]
fn records_that_is_not_an_array_is_a_shape_error() {
    for bad in [
        &br#"{"records":5}"#[..],
        br#"{"records":{}}"#,
        br#"{"records":"x"}"#,
        br#"{"records":null}"#,
        br#"{"records":{"records":[]}}"#,
    ] {
        let e = run(Format::Json, bad).err().unwrap();
        assert_eq!(e.code(), "E-JSON-SHAPE", "{}", String::from_utf8_lossy(bad));
    }
}

/// UTF-16LE text with a character whose low byte is zero.
#[test]
fn utf16_guess_tolerates_a_few_zero_low_bytes() {
    let text = "sku,name\nA-1,\u{100}\nA-2,b\nA-3,c\nA-4,d\nA-5,e\nA-6,f\nA-7,g\nA-8,h\nA-9,i\nA-10,j\nA-11,k\nA-12,l\nA-13,m\nA-14,n\nA-15,o\nA-16,p\nA-17,q\nA-18,r\nA-19,s\nA-20,t\nA-21,u\nA-22,v\n";
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let t = run(Format::Csv, &bytes).unwrap();
    assert_eq!(t.rows[0].cells[1].text, "\u{100}");
    assert_eq!(t.source.encoding, Some(EncodingLabel("utf-16le".into())));
}
