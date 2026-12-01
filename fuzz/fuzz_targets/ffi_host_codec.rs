#![no_main]
use libfuzzer_sys::fuzz_target;
fuzz_target!(|data: &[u8]| {
    reyin_ffi::fuzz_host_reply(data);
});
