//! Fuzz the Brother P-touch `ESC i S` 32-byte probe reply parser:
//! `cargo +nightly fuzz run brother_pt_probe`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_brother_pt::BrotherPtDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = BrotherPtDriver.parse_probe(data);
});
