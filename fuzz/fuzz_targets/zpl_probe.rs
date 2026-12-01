//! Fuzz target for the ZPL `~HI` probe reply parser:
//! `cargo +nightly fuzz run zpl_probe`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_zpl::ZplDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = ZplDriver.parse_probe(data);
});
