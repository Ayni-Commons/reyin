//! Fuzz target for the EPL2 status-reply entry point. EPL2 has no universal
//! status query (`Driver::status_query` is `None`), so this only asserts the
//! parser never panics on untrusted input:
//! `cargo +nightly fuzz run epl_status`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_epl::EplDriver;
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = EplDriver.parse_status(data);
});
