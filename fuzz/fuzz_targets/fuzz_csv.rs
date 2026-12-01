//! Fuzz target for the CSV and TSV reader of `reyin-data`: random bytes with
//! random encodings and options. `cargo +nightly fuzz run fuzz_csv`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_data::{EncodingLabel, Format, HeaderMode, Limits, RaggedMode, ReadOptions, Source};

const LABELS: [&str; 8] = [
    "utf-8",
    "utf-16le",
    "utf-16be",
    "windows-1252",
    "iso-8859-2",
    "windows-1251",
    "shift_jis",
    "big5",
];

fuzz_target!(|data: &[u8]| {
    // The first two bytes pick the options; the rest is the file.
    let (sel, body) = match data {
        [a, b, rest @ ..] => ((*a, *b), rest),
        _ => ((0, 0), data),
    };
    let mut o = ReadOptions::for_format(if sel.0 & 1 == 0 {
        Format::Csv
    } else {
        Format::Tsv
    });
    if sel.0 & 0b10 != 0 {
        o.encoding = Some(EncodingLabel(LABELS[usize::from(sel.1 & 7)].to_owned()));
    }
    o.header = match (sel.0 >> 2) & 3 {
        0 => HeaderMode::Present,
        1 => HeaderMode::Absent,
        _ => HeaderMode::Auto,
    };
    o.ragged = if sel.0 & 0x10 != 0 {
        RaggedMode::Pad
    } else {
        RaggedMode::Error
    };
    o.skip_rows = u32::from(sel.1 >> 6);
    if sel.0 & 0x20 != 0 {
        o.delimiter = Some(b",;\t| x\"\n"[usize::from(sel.1 >> 3) & 7]);
    }
    // Small limits keep each run fast and exercise the limit paths.
    o.limits = Limits::builder()
        .max_rows(64)
        .max_columns(16)
        .max_cell_bytes(256)
        .max_decoded_bytes(16 * 1024)
        .build();
    if let Ok(t) = reyin_data::read(Source::Bytes(body), &o) {
        assert!(t.rows.len() <= 64);
        let mut last = 0;
        for r in &t.rows {
            assert!(r.origin.row_no() > last);
            last = r.origin.row_no();
            assert!(r.cells.len() <= 16);
            assert!(r.cells.iter().all(|c| c.text.len() <= 256));
        }
    }
});
