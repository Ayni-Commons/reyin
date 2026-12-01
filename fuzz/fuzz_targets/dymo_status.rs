//! Fuzz target for the DYMO lw4 `ESC A` status-byte parser:
//! `cargo +nightly fuzz run dymo_status`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_dymo::DymoDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = DymoDriver.parse_status(data);
});
