//! Property tests (F1-101): CSV round trip, limit monotonicity, an oracle
//! comparison with the `csv` crate, JSON round trip and "never panic".
#![cfg(all(feature = "csv", feature = "json"))]
#![allow(clippy::unwrap_used)]

mod common;

use proptest::prelude::*;
use reyin_data::{
    EncodingLabel, Format, HeaderMode, Limits, RaggedMode, ReadOptions, Source, Table, read,
};

fn comma(format: Format) -> ReadOptions {
    let mut o = ReadOptions::for_format(format);
    o.delimiter = Some(b',');
    o
}

/// Cell text: arbitrary Unicode, no NUL (a NUL is an error by design).
fn cell() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            4 => proptest::char::range('a', 'z'),
            1 => Just(','),
            1 => Just('"'),
            1 => Just('\n'),
            1 => Just('\r'),
            1 => Just(' '),
            1 => Just('\t'),
            1 => proptest::char::range('\u{80}', '\u{3000}'),
        ],
        0..8,
    )
    .prop_map(|v| v.into_iter().collect())
}

fn table_strategy() -> impl Strategy<Value = Vec<Vec<String>>> {
    (1usize..5).prop_flat_map(|w| {
        proptest::collection::vec(proptest::collection::vec(cell(), w), 0..12).prop_map(|rows| {
            // Rows whose cells are all empty are dropped by design.
            rows.into_iter()
                .filter(|r| r.iter().any(|c| !c.is_empty()))
                .collect()
        })
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn csv_round_trip(rows in table_strategy()) {
        let width = rows.first().map_or(1, Vec::len);
        let mut w = csv::WriterBuilder::new().from_writer(Vec::new());
        let headers: Vec<String> = (0..width).map(|i| format!("h{i}")).collect();
        w.write_record(&headers).unwrap();
        for r in &rows {
            w.write_record(r).unwrap();
        }
        let bytes = w.into_inner().unwrap();
        let t = read(Source::Bytes(&bytes), &comma(Format::Csv)).unwrap();
        prop_assert_eq!(&t.headers, &headers);
        let got: Vec<Vec<String>> = t
            .rows
            .iter()
            .map(|r| r.cells.iter().map(|c| c.text.clone()).collect())
            .collect();
        prop_assert_eq!(got, rows);
        prop_assert!(t.rows.iter().all(|r| r.issues.is_empty()));
    }

    /// Where both parse, the records equal the `csv` crate's (flexible, no header).
    #[test]
    fn matches_the_csv_crate_on_well_formed_input(
        text in proptest::collection::vec(
            prop_oneof![
                3 => Just("a"), 2 => Just("bc"), 3 => Just(","), 1 => Just("\""),
                1 => Just("\"\""), 2 => Just("\n"), 1 => Just("\r\n"), 1 => Just("\r"),
                1 => Just(" "), 1 => Just("é"),
            ],
            0..40,
        ).prop_map(|v| v.concat())
    ) {
        let mut o = comma(Format::Csv);
        o.header = HeaderMode::Absent;
        o.ragged = RaggedMode::Pad;
        let result = read(Source::Bytes(text.as_bytes()), &o);
        // Without quotes the input is always well formed: it must not be rejected.
        if !text.contains('"') {
            prop_assert!(result.is_ok(), "{result:?}");
        }
        let Ok(t) = result else { return Ok(()); };
        let mut rdr = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .from_reader(text.as_bytes());
        let oracle: Vec<Vec<String>> = rdr
            .records()
            .map(|r| r.unwrap().iter().map(str::to_owned).collect::<Vec<_>>())
            .filter(|r| r.iter().any(|c| !c.is_empty()))
            .collect();
        // Rows are normalised to the width of the first record; compare under that.
        let width = oracle.first().map_or(0, Vec::len);
        let expect: Vec<Vec<String>> = oracle
            .into_iter()
            .map(|mut r| { r.resize(width, String::new()); r })
            .collect();
        let got: Vec<Vec<String>> = t
            .rows
            .iter()
            .map(|r| r.cells.iter().map(|c| c.text.clone()).collect())
            .collect();
        prop_assert_eq!(got, expect);
    }

    /// Lower limits never turn an error into success.
    #[test]
    fn limit_monotonicity(
        bytes in proptest::collection::vec(
            prop_oneof![Just(b'a'), Just(b','), Just(b'\n'), Just(b'"'), Just(b'1')],
            0..120,
        ),
        rows1 in 1u32..8, cols1 in 1u32..8, cell1 in 1u32..8,
        d_rows in 0u32..4, d_cols in 0u32..4, d_cell in 0u32..4,
        json in any::<bool>(),
    ) {
        let hi = Limits::builder().max_rows(rows1).max_columns(cols1).max_cell_bytes(cell1).build();
        let lo = Limits::builder()
            .max_rows(rows1.saturating_sub(d_rows).max(1))
            .max_columns(cols1.saturating_sub(d_cols).max(1))
            .max_cell_bytes(cell1.saturating_sub(d_cell).max(1))
            .build();
        let format = if json { Format::Ndjson } else { Format::Csv };
        let run = |l: Limits| {
            let mut o = comma(format);
            o.limits = l;
            read(Source::Bytes(&bytes), &o)
        };
        if run(hi).is_err() {
            prop_assert!(run(lo).is_err());
        }
        if let Ok(t) = run(lo) {
            prop_assert!(t.rows.len() <= lo.max_rows as usize);
            prop_assert!(t.width() <= lo.max_columns as usize);
            prop_assert!(t.rows.iter().flat_map(|r| &r.cells).all(|c| c.text.len() <= lo.max_cell_bytes as usize));
        }
    }

    #[test]
    fn json_round_trip(
        recs in proptest::collection::vec(
            proptest::collection::btree_map("[a-d]", prop_oneof![
                "[ -~]{0,6}".prop_map(serde_json::Value::from),
                any::<i64>().prop_map(serde_json::Value::from),
                any::<bool>().prop_map(serde_json::Value::from),
                Just(serde_json::Value::Null),
            ], 1..4),
            0..8,
        ),
        ndjson in any::<bool>(),
    ) {
        let (format, bytes) = if ndjson {
            let mut s = String::new();
            for r in &recs { s.push_str(&serde_json::to_string(r).unwrap()); s.push('\n'); }
            (Format::Ndjson, s.into_bytes())
        } else {
            (Format::Json, serde_json::to_vec(&recs).unwrap())
        };
        let t: Table = read(Source::Bytes(&bytes), &ReadOptions::for_format(format)).unwrap();
        prop_assert_eq!(t.rows.len(), recs.len());
        for (row, rec) in t.rows.iter().zip(&recs) {
            for (k, v) in rec {
                let col = t.column(k).unwrap();
                let want = match v {
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Null => String::new(),
                    other => other.to_string(),
                };
                prop_assert_eq!(&row.cells[col].text, &want);
            }
            prop_assert_eq!(row.cells.len(), t.headers.len());
        }
    }

    #[test]
    fn never_panics_on_any_bytes(
        bytes in proptest::collection::vec(any::<u8>(), 0..300),
        fmt in 0u8..4,
        label in 0u8..6,
        header in 0u8..3,
        skip in 0u32..3,
        delim in proptest::option::of(any::<u8>()),
    ) {
        let format = [Format::Csv, Format::Tsv, Format::Json, Format::Ndjson][usize::from(fmt)];
        let mut o = ReadOptions::for_format(format);
        o.encoding = [None, Some("utf-8"), Some("utf-16le"), Some("utf-16be"), Some("windows-1252"), Some("big5")]
            [usize::from(label)]
            .map(|l| EncodingLabel(l.into()));
        o.header = [HeaderMode::Present, HeaderMode::Absent, HeaderMode::Auto][usize::from(header)];
        o.skip_rows = skip;
        o.delimiter = delim;
        let _ = read(Source::Bytes(&bytes), &o);
    }

    /// Text built from the hostile alphabet never panics either, and row
    /// numbers strictly increase.
    #[test]
    fn row_numbers_increase_on_text_soup(
        text in proptest::collection::vec(
            prop_oneof![Just("a"), Just(","), Just(";"), Just("\n"), Just("\r\n"), Just("\""), Just(" "), Just("{"), Just("}")],
            0..60,
        ).prop_map(|v| v.concat()),
        fmt in 0u8..4,
    ) {
        let format = [Format::Csv, Format::Tsv, Format::Json, Format::Ndjson][usize::from(fmt)];
        if let Ok(t) = read(Source::Bytes(text.as_bytes()), &ReadOptions::for_format(format)) {
            let nos: Vec<u64> = t.rows.iter().map(|r| r.origin.row_no()).collect();
            prop_assert!(nos.windows(2).all(|w| w[0] < w[1]), "{nos:?}");
            let lines: Vec<u64> = t.rows.iter().map(|r| r.origin.line).collect();
            prop_assert!(lines.windows(2).all(|w| w[0] <= w[1]), "{lines:?}");
        }
    }
}
