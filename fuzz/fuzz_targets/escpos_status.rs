//! Fuzz target for the ESC/POS `DLE EOT` status parsers (printer status,
//! offline causes, paper sensor): `cargo +nightly fuzz run escpos_status`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_escpos::{EscPosDriver, parse_offline_causes, parse_paper_sensor};
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let _ = EscPosDriver.parse_status(data);
    if let Some(&byte) = data.first() {
        let _ = parse_offline_causes(byte);
        let _ = parse_paper_sensor(byte);
    }
});
