//! Fuzz target for the Brother QL `ESC i S` 32-byte status reply parser:
//! `cargo +nightly fuzz run brother_ql_status`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_brother_ql::BrotherQlDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = BrotherQlDriver.parse_status(data);
});
