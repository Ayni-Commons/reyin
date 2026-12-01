//! Fuzz target for the Niimbot `GET_INFO` probe reply parser:
//! `cargo +nightly fuzz run niimbot_probe`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_niimbot::NiimbotDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = NiimbotDriver.parse_probe(data);
});
