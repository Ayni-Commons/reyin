//! Fuzz target for the TSPL `~!T` probe reply parser:
//! `cargo +nightly fuzz run tspl_probe`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_tspl::TsplDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = TsplDriver.parse_probe(data);
});
