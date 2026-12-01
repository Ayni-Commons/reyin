//! Fuzz target `fuzz_brother_ql_raster_only` (`cargo +nightly fuzz run fuzz_brother_ql_raster_only`): any raster changes only the graphic block of the job (raster-only invariant, spec DRV-8).
//! The checks are shared with the driver tests (`tests/corpus/gate.rs`); the emulator carries
//! no firmware coverage.
#![no_main]

#[path = "../driver_rig.rs"]
mod driver_rig;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    driver_rig::fuzz_raster_only("brother-ql", data);
});
