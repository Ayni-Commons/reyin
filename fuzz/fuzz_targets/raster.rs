#![no_main]
//! The reyin-raster decoder and its PNG conversion must be total on any input.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(raster) = reyin_raster::Raster::decode(data) {
        let _ = raster.to_png();
    }
});
