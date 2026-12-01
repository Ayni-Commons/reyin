//! Fuzz target for the archive layer of the XLSX reader (F1-152): stored and deflated
//! seeds with header-level mutation. `cargo +nightly fuzz run fuzz_xlsx_zip`.
#![no_main]

#[path = "../xlsx_gen.rs"]
mod xgen;

use libfuzzer_sys::arbitrary::Unstructured;
use libfuzzer_sys::fuzz_target;
use reyin_alloc_probe::{CountingAlloc, reset};
use reyin_data::Source;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fuzz_target!(|data: &[u8]| {
    let mut u = Unstructured::new(data);
    let parts = xgen::parts(&mut u);
    let mut zip = xgen::stored_zip(&parts);
    // Mutate headers more often than data: bias the position towards the signatures.
    xgen::mutate(&mut u, &mut zip);
    if u.ratio(1, 4).unwrap_or(false) {
        zip.extend_from_slice(b"PK\x05\x06");
    }
    reset();
    let r = reyin_data::read(Source::Bytes(&zip), &xgen::options());
    xgen::check(&r);
});
