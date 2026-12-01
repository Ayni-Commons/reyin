//! Fuzz target for the Brother QL probe reply parser (same 32-byte reply,
//! read-only): `cargo +nightly fuzz run brother_ql_probe`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_brother_ql::BrotherQlDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = BrotherQlDriver.parse_probe(data);
});
