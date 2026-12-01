//! Fuzz target for the whole XLSX reader (F1-152): a workbook built from the
//! structure-aware generator, zipped stored, read with small limits and checked for
//! panics, single allocations over 8 MiB and output sanity.
//! `cargo +nightly fuzz run fuzz_xlsx_reader`.
#![no_main]

#[path = "../xlsx_gen.rs"]
mod xgen;

use libfuzzer_sys::arbitrary::Unstructured;
use libfuzzer_sys::fuzz_target;
use reyin_alloc_probe::{CountingAlloc, reset};
use reyin_data::{HeaderMode, Source};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fuzz_target!(|data: &[u8]| {
    let mut u = Unstructured::new(data);
    let zip = xgen::stored_zip(&xgen::parts(&mut u));
    let mut o = xgen::options();
    o.header = if u.ratio(1, 3).unwrap_or(false) {
        HeaderMode::Absent
    } else {
        HeaderMode::Present
    };
    o.skip_rows = u.int_in_range(0..=3).unwrap_or(0);
    reset();
    let r = reyin_data::read(Source::Bytes(&zip), &o);
    xgen::check(&r);
    // Determinism: the same bytes and options give the same result (F1-142).
    if let Ok(a) = &r {
        let b = reyin_data::read(Source::Bytes(&zip), &o).unwrap();
        assert_eq!(a, &b);
    }
});
