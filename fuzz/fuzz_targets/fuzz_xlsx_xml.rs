//! Fuzz target for the XML module of the XLSX reader (F1-152): structure-aware, a generator
//! emits near-valid parts from the allowlist grammar with random attributes, namespaces,
//! whitespace, control characters and entities, then mutates the bytes.
//! `cargo +nightly fuzz run fuzz_xlsx_xml`.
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
    let mut parts = xgen::parts(&mut u);
    // Replace one part with a freshly generated or mutated one.
    let which = u.int_in_range(0..=parts.len() - 1).unwrap_or(4);
    let mut part = match parts[which].0.as_str() {
        "xl/worksheets/sheet1.xml" => xgen::sheet(&mut u),
        "xl/styles.xml" => xgen::styles(&mut u),
        "xl/sharedStrings.xml" => xgen::sst(&mut u),
        _ => parts[which].1.clone(),
    };
    xgen::mutate(&mut u, &mut part);
    parts[which].1 = part;
    let zip = xgen::stored_zip(&parts);
    reset();
    let r = reyin_data::read(Source::Bytes(&zip), &xgen::options());
    xgen::check(&r);
});
