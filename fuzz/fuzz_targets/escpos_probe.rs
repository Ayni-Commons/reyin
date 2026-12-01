//! Fuzz target for the ESC/POS `GS I` probe reply parser:
//! `cargo +nightly fuzz run escpos_probe`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_escpos::EscPosDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = EscPosDriver.parse_probe(data);
});
