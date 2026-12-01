//! Fuzz target for the CPCL SGD status reply parser:
//! `cargo +nightly fuzz run cpcl_status`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_cpcl::CpclDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = CpclDriver.parse_status(data);
});
