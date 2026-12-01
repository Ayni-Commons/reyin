//! Fuzz target `fuzz_cpcl_raw` (`cargo +nightly fuzz run fuzz_cpcl_raw`): any raw payload, in
//! either scope, never panics or allocates over 8 MiB, gets a deterministic verdict, and an
//! accepted payload holds none of the denied commands (spec DRV-10). Checks
//! are in `fuzz/raw_rig.rs`; no firmware coverage.
#![no_main]

#[path = "../raw_rig.rs"]
mod raw_rig;

use libfuzzer_sys::fuzz_target;
use reyin_alloc_probe::CountingAlloc;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fuzz_target!(|data: &[u8]| {
    raw_rig::fuzz_raw("cpcl", data);
});
