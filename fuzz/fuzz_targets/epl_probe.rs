//! Fuzz target for the EPL2 `UQ` configuration-inquiry probe reply parser:
//! `cargo +nightly fuzz run epl_probe`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_epl::EplDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = EplDriver.parse_probe(data);
});
