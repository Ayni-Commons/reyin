//! Fuzz target for the Niimbot `HEARTBEAT` / print-status reply parser:
//! `cargo +nightly fuzz run niimbot_status`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_niimbot::NiimbotDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = NiimbotDriver.parse_status(data);
});
