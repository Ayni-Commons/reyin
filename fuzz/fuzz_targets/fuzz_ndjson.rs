//! Fuzz target for the NDJSON reader of `reyin-data`: `cargo +nightly fuzz run fuzz_ndjson`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_data::{Format, Limits, ReadOptions, Source};

fuzz_target!(|data: &[u8]| {
    let mut o = ReadOptions::for_format(Format::Ndjson);
    o.limits = Limits::builder()
        .max_rows(64)
        .max_columns(16)
        .max_cell_bytes(256)
        .max_line_bytes(1024)
        .max_decoded_bytes(16 * 1024)
        .build();
    if let Ok(t) = reyin_data::read(Source::Bytes(data), &o) {
        assert!(t.rows.len() <= 64);
        assert!(t.rows.iter().all(|r| r.cells.len() == t.headers.len()));
    }
});
