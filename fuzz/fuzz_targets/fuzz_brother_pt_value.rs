//! Fuzz target `fuzz_brother_pt_value` (`cargo +nightly fuzz run fuzz_brother_pt_value`): any value, as raster content and as job title, leaves every byte outside the graphic block unchanged.
//! The checks are shared with the driver tests (`tests/corpus/gate.rs`); the emulator carries
//! no firmware coverage.
#![no_main]

#[path = "../driver_rig.rs"]
mod driver_rig;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    driver_rig::fuzz_value("brother-pt", data);
});
