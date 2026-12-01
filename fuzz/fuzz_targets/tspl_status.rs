//! Fuzz target for the TSPL `ESC ! ?` status-byte parser:
//! `cargo +nightly fuzz run tspl_status`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_tspl::TsplDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = TsplDriver.parse_status(data);
});
