#![no_main]

//! Fuzz the CSV importer: arbitrary bytes through every encoding path.

use libfuzzer_sys::fuzz_target;
use reyin_templates::import::{CsvEncoding, CsvOptions, csv};

fuzz_target!(|data: &[u8]| {
    // Detection path.
    let _ = csv(std::io::Cursor::new(data), CsvOptions::default());
    // Explicit encodings.
    for encoding in [
        CsvEncoding::Utf8,
        CsvEncoding::Utf16Le,
        CsvEncoding::Utf16Be,
        CsvEncoding::Latin1,
    ] {
        let _ = csv(
            std::io::Cursor::new(data),
            CsvOptions {
                delimiter: None,
                has_headers: true,
                encoding: Some(encoding),
            },
        );
    }
    // No-header path.
    let _ = csv(
        std::io::Cursor::new(data),
        CsvOptions {
            delimiter: None,
            has_headers: false,
            encoding: None,
        },
    );
});
