//! Fuzz target for the PWG Raster decoder: `cargo +nightly fuzz run pwg`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_formats::Limits;

fuzz_target!(|data: &[u8]| {
    if let Ok(mut src) = reyin_formats::pwg(std::io::Cursor::new(data.to_vec()), Limits::default())
    {
        let mut buf = Vec::new();
        while let Ok(Some(_page)) = src.next_page() {
            loop {
                match src.next_band(64, &mut buf) {
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }
});
