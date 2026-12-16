//! Limits, budget and hostile-input behaviour of the text readers (spec F1
//! sections 6 and 8.1). Fixtures that would be too large are generated here.
#![cfg(all(feature = "csv", feature = "json"))]
#![allow(clippy::unwrap_used)]

mod common;

use std::io::Read;
use std::time::Duration;

use reyin_data::{CancelToken, DataError, Format, Limits, ReadOptions, Source, Table, read};

fn with_limits(format: Format, limits: Limits) -> ReadOptions {
    let mut o = ReadOptions::for_format(format);
    o.limits = limits;
    o
}

fn run(format: Format, bytes: &[u8], limits: Limits) -> Result<Table, DataError> {
    read(Source::Bytes(bytes), &with_limits(format, limits))
}

fn err_code(r: Result<Table, DataError>) -> String {
    r.err().unwrap().code().to_owned()
}

#[test]
fn limits_100k_rows_20_cols_ok() {
    let mut s = String::from("c0");
    for c in 1..20 {
        s.push_str(&format!(",c{c}"));
    }
    s.push('\n');
    for r in 0..100_000 {
        s.push_str(&r.to_string());
        for _ in 1..20 {
            s.push_str(",v");
        }
        s.push('\n');
    }
    let t = run(Format::Csv, s.as_bytes(), Limits::default()).unwrap();
    assert_eq!(t.rows.len(), 100_000);
    assert_eq!(t.rows[99_999].origin.row_no(), 100_000);
    // One more row is E-LIMIT-ROWS, with the row number.
    s.push_str("x,1\n");
    let e = run(Format::Csv, s.as_bytes(), Limits::default())
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-LIMIT-ROWS");
    assert!(e.to_string().contains("row 100001"), "{e}");
}

#[test]
fn huge_cell_csv_json_ndjson() {
    let ok = "x".repeat(65_536);
    let big = "x".repeat(65_537);
    let csv = |c: &str| {
        run(
            Format::Csv,
            format!("a\n{c}\n").as_bytes(),
            Limits::default(),
        )
    };
    assert!(csv(&ok).is_ok());
    assert_eq!(err_code(csv(&big)), "E-LIMIT-CELL");
    // Quoted, with escaped quotes.
    let quoted = format!("a\n\"{}\"\n", "\"\"".repeat(70_000));
    assert_eq!(
        err_code(run(Format::Csv, quoted.as_bytes(), Limits::default())),
        "E-LIMIT-CELL"
    );
    let js = |c: &str| {
        run(
            Format::Json,
            format!("[{{\"a\":\"{c}\"}}]").as_bytes(),
            Limits::default(),
        )
    };
    assert!(js(&ok).is_ok());
    assert_eq!(err_code(js(&big)), "E-LIMIT-CELL");
    let nd = format!("{{\"a\":\"{big}\"}}\n");
    assert_eq!(
        err_code(run(Format::Ndjson, nd.as_bytes(), Limits::default())),
        "E-LIMIT-CELL"
    );
}

#[test]
fn too_many_rows_and_columns() {
    let l = Limits::builder().max_rows(3).max_columns(4).build();
    assert!(run(Format::Csv, b"a,b\n1,2\n3,4\n5,6\n", l).is_ok());
    assert_eq!(
        err_code(run(Format::Csv, b"a,b\n1,2\n3,4\n5,6\n7,8\n", l)),
        "E-LIMIT-ROWS"
    );
    assert_eq!(
        err_code(run(Format::Csv, b"a,b,c,d,e\n1,2,3,4,5\n", l)),
        "E-LIMIT-COLUMNS"
    );
    assert_eq!(
        err_code(run(
            Format::Json,
            br#"[{"a":1},{"a":2},{"a":3},{"a":4}]"#,
            l
        )),
        "E-LIMIT-ROWS"
    );
    assert_eq!(
        err_code(run(
            Format::Json,
            br#"[{"a":1,"b":1,"c":1,"d":1,"e":1}]"#,
            l
        )),
        "E-LIMIT-COLUMNS"
    );
    // Columns that appear across records count too.
    assert_eq!(
        err_code(run(
            Format::Ndjson,
            b"{\"a\":1}\n{\"b\":1}\n{\"c\":1}\n{\"d\":1}\n{\"e\":1}\n",
            Limits::builder().max_columns(4).build()
        )),
        "E-LIMIT-COLUMNS"
    );
    // The default column limit is 512.
    let wide = (0..513)
        .map(|i| format!("c{i}"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        err_code(run(Format::Csv, wide.as_bytes(), Limits::default())),
        "E-LIMIT-COLUMNS"
    );
    let wide = (0..512)
        .map(|i| format!("c{i}"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        run(Format::Csv, wide.as_bytes(), Limits::default())
            .unwrap()
            .headers
            .len(),
        512
    );
    // Blank rows are dropped, not counted against the row limit.
    let blanks = format!("a\n1\n{}", "\n".repeat(1000));
    assert!(run(Format::Csv, blanks.as_bytes(), l).is_ok());
}

#[test]
fn decoded_text_and_input_limits() {
    let l = Limits::builder().max_decoded_bytes(100).build();
    let row = format!("{}\n", "y".repeat(40));
    let data = format!("a\n{row}{row}{row}");
    assert_eq!(
        err_code(run(Format::Csv, data.as_bytes(), l)),
        "E-LIMIT-DECODED"
    );
    let l = Limits::builder().max_input_bytes(10).build();
    assert_eq!(
        err_code(run(Format::Csv, b"a,b\n1,2\n3,4\n", l)),
        "E-LIMIT-INPUT"
    );
    assert_eq!(
        err_code(run(Format::Json, br#"[{"a":"0123456789"}]"#, l)),
        "E-LIMIT-INPUT"
    );
}

#[test]
fn huge_line_bounded() {
    // NDJSON: a line above the cap is E-LIMIT-LINE, found without parsing it.
    let l = Limits::builder().max_line_bytes(1024).build();
    let line = format!("{{\"a\":\"{}\"}}", "x".repeat(2000));
    assert_eq!(
        err_code(run(Format::Ndjson, line.as_bytes(), l)),
        "E-LIMIT-LINE"
    );
    let two = format!("{{\"a\":1}}\n{line}\n");
    let e = run(Format::Ndjson, two.as_bytes(), l).err().unwrap();
    assert!(e.to_string().contains("row 2"), "{e}");
    // CSV: one line without a terminator is bounded by the cell limit.
    let one = "z".repeat(5_000_000);
    assert_eq!(
        err_code(run(Format::Csv, one.as_bytes(), Limits::default())),
        "E-LIMIT-CELL"
    );
    // A reader that would never end stops at the input limit plus one byte.
    struct Endless(u64);
    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0 += buf.len() as u64;
            buf.fill(b'a');
            Ok(buf.len())
        }
    }
    let mut e = Endless(0);
    let l = Limits::builder().max_input_bytes(1 << 20).build();
    let r = read(Source::reader(&mut e), &with_limits(Format::Csv, l));
    assert_eq!(err_code(r), "E-LIMIT-INPUT");
    assert!(e.0 <= (1 << 20) + 128 * 1024, "read {} bytes", e.0);
}

#[test]
fn quote_bomb_bounded() {
    // Many quotes, never closed: an error, in linear time.
    let s = format!("a\n\"{}", "\"\"".repeat(2_000_000));
    let start = std::time::Instant::now();
    assert_eq!(
        err_code(run(Format::Csv, s.as_bytes(), Limits::default())),
        "E-LIMIT-CELL"
    );
    let s = format!("a\n{}", "\"".repeat(3_000_001));
    assert!(run(Format::Csv, s.as_bytes(), Limits::default()).is_err());
    assert!(start.elapsed() < Duration::from_secs(5));
    // Alternating quote soup.
    let s = "a,\"b\"\"\n".repeat(50_000);
    assert!(run(Format::Csv, s.as_bytes(), Limits::default()).is_err());
}

fn big_csv(rows: usize) -> Vec<u8> {
    let mut s = String::from("a,b,c\n");
    for i in 0..rows {
        s.push_str(&format!("{i},x,y\n"));
    }
    s.into_bytes()
}

#[test]
fn timeout_cancels_parse() {
    let data = big_csv(50_000);
    for format in [Format::Csv, Format::Tsv] {
        let mut o = ReadOptions::for_format(format);
        o.budget.wall_time = Duration::ZERO;
        let e = read(Source::Bytes(&data), &o).err().unwrap();
        assert_eq!(e.code(), "E-TIMEOUT", "{format:?}");
    }
    let nd: String = (0..50_000).map(|i| format!("{{\"a\":{i}}}\n")).collect();
    let mut o = ReadOptions::for_format(Format::Ndjson);
    o.budget.wall_time = Duration::ZERO;
    assert_eq!(
        read(Source::Bytes(nd.as_bytes()), &o).err().unwrap().code(),
        "E-TIMEOUT"
    );
    let js = format!(
        "[{}]",
        (0..50_000)
            .map(|i| format!("{{\"a\":{i}}}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut o = ReadOptions::for_format(Format::Json);
    o.budget.wall_time = Duration::ZERO;
    assert_eq!(
        read(Source::Bytes(js.as_bytes()), &o).err().unwrap().code(),
        "E-TIMEOUT"
    );
    // Blank lines alone also count against the budget.
    let blanks = format!("a\n{}", "\n".repeat(100_000));
    let mut o = ReadOptions::for_format(Format::Csv);
    o.budget.wall_time = Duration::ZERO;
    assert_eq!(
        read(Source::Bytes(blanks.as_bytes()), &o)
            .err()
            .unwrap()
            .code(),
        "E-TIMEOUT"
    );
}

#[test]
fn cancellation_stops_the_read_and_returns_no_table() {
    let token = CancelToken::new();
    token.cancel();
    let mut o = ReadOptions::for_format(Format::Csv);
    o.budget.cancel = Some(token);
    let e = read(Source::Bytes(b"a\n1\n"), &o).err().unwrap();
    assert_eq!(e.code(), "E-CANCELLED");

    // Cancelled while the input is still being read.
    let token = CancelToken::new();
    struct Cancelling(CancelToken, u32);
    impl Read for Cancelling {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.1 += 1;
            if self.1 == 2 {
                self.0.cancel();
            }
            buf.fill(b'a');
            Ok(buf.len().min(1024))
        }
    }
    let mut o = ReadOptions::for_format(Format::Csv);
    o.budget.cancel = Some(token.clone());
    let e = read(Source::reader(Cancelling(token, 0)), &o)
        .err()
        .unwrap();
    assert_eq!(e.code(), "E-CANCELLED");

    // Cancelled while parsing (flag set by another thread before the stride check).
    let token = CancelToken::new();
    let data = big_csv(200_000);
    let t2 = token.clone();
    let handle = std::thread::spawn(move || t2.cancel());
    handle.join().unwrap();
    let mut o = ReadOptions::for_format(Format::Csv);
    o.budget.cancel = Some(token);
    assert_eq!(
        read(Source::Bytes(&data), &o).err().unwrap().code(),
        "E-CANCELLED"
    );
}

#[test]
fn errors_never_carry_cell_text_beyond_40_characters() {
    let secret = "SECRET".repeat(20);
    let inputs: Vec<(Format, String)> = vec![
        (Format::Csv, format!("a\n{secret}\"x\n")),
        (Format::Csv, format!("a\n\"{secret}")),
        (Format::Json, format!("[{{\"a\":{secret}}}]")),
        (Format::Json, format!("[{{\"{secret}\":1,\"{secret}\":2}}]")),
        (
            Format::Ndjson,
            format!("{{\"{secret}\":[1]}}\n{{\"a\":{secret}}}\n"),
        ),
    ];
    for (f, text) in inputs {
        let r = run(f, text.as_bytes(), Limits::default());
        let mut shown = String::new();
        match r {
            Err(e) => shown.push_str(&e.to_string()),
            Ok(t) => {
                for row in &t.rows {
                    for i in &row.issues {
                        shown.push_str(&format!("{i:?}"));
                    }
                }
            }
        }
        assert!(!shown.contains(&secret[..60]), "{f:?}: {shown}");
    }
}

#[test]
fn no_panic_corpus() {
    let mut corpus: Vec<Vec<u8>> = vec![
        vec![],
        vec![0],
        vec![0xFF, 0xFE],
        vec![0xFE, 0xFF, 0],
        vec![0xEF, 0xBB, 0xBF],
        b"\"".to_vec(),
        b"\"\"\"".to_vec(),
        b"\r\r\n\n\r".to_vec(),
        b",,,,\n,,,,\n".to_vec(),
        b"[".to_vec(),
        b"{".to_vec(),
        b"[{".to_vec(),
        b"[{\"a\"".to_vec(),
        b"{\"records\":".to_vec(),
        b"[{\"a\":1e999999}]".to_vec(),
        b"[{\"a\":-}]".to_vec(),
        b"\xF0\x9F".to_vec(),
        b"sep=".to_vec(),
        b"sep=;".to_vec(),
        b"sep=;\r".to_vec(),
        "\u{FEFF}\u{FEFF}a\u{200B}\u{202E}\n".as_bytes().to_vec(),
    ];
    for name in [
        "csv/ragged.csv",
        "csv/nul-byte.csv",
        "json/nested.json",
        "csv/utf16le-bom.csv",
    ] {
        let f = common::fixture(name);
        for cut in 0..f.len() {
            corpus.push(f[..cut].to_vec());
        }
    }
    let labels = [
        None,
        Some("utf-8"),
        Some("utf-16le"),
        Some("windows-1252"),
        Some("shift_jis"),
    ];
    for bytes in &corpus {
        for format in [Format::Csv, Format::Tsv, Format::Json, Format::Ndjson] {
            for label in labels {
                for header in [
                    reyin_data::HeaderMode::Present,
                    reyin_data::HeaderMode::Absent,
                    reyin_data::HeaderMode::Auto,
                ] {
                    let mut o = ReadOptions::for_format(format);
                    o.encoding = label.map(|l| reyin_data::EncodingLabel(l.into()));
                    o.header = header;
                    o.ragged = reyin_data::RaggedMode::Pad;
                    o.skip_rows = 1;
                    let _ = read(Source::Bytes(bytes), &o);
                }
            }
        }
    }
}
