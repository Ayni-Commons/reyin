//! Placeholder target proving the fuzz harness builds: `cargo +nightly fuzz run smoke`.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = data.len();
});
