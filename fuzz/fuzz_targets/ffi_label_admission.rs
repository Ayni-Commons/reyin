#![no_main]
use libfuzzer_sys::fuzz_target;
fuzz_target!(|data: &[u8]| {
    let _ = reyin_ffi::fuzz_label_descriptor(data);
});
