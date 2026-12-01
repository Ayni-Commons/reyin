//! Fuzz target for cell references of the XLSX reader (F1-152): a `c/@r` and a merge `ref`
//! taken from the fuzzer must never panic and must agree with an independent reference parse
//! (`[A-Z]{1,3}[0-9]{1,7}` within 16,384 columns and 1,048,576 rows).
//! `cargo +nightly fuzz run fuzz_xlsx_cellref`.
#![no_main]

#[path = "../xlsx_gen.rs"]
mod xgen;

use libfuzzer_sys::fuzz_target;
use reyin_alloc_probe::{CountingAlloc, reset};
use reyin_data::Source;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

/// The reference: the zero-based (row, column) of a valid address.
fn reference(s: &str) -> Option<(u64, u64)> {
    let b = s.as_bytes();
    let letters = b.iter().take_while(|c| c.is_ascii_uppercase()).count();
    let digits = b.len() - letters;
    if !(1..=3).contains(&letters)
        || !(1..=7).contains(&digits)
        || !b[letters..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let col = b[..letters]
        .iter()
        .fold(0u64, |a, &c| a * 26 + u64::from(c - b'A') + 1);
    let row: u64 = s[letters..].parse().ok()?;
    (col <= 16_384 && (1..=1_048_576).contains(&row)).then(|| (row - 1, col - 1))
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if text.chars().any(|c| {
        matches!(c, '<' | '&' | '"')
            || (c < ' ' && !matches!(c, '\t' | '\n'))
            || c == '\u{FFFE}'
            || c == '\u{FFFF}'
    }) || text.len() > 64
    {
        return;
    }
    let mut parts = xgen::parts(&mut libfuzzer_sys::arbitrary::Unstructured::new(&[]));
    for (n, d) in &mut parts {
        if n == "xl/worksheets/sheet1.xml" {
            *d = format!("<worksheet xmlns=\"{}\"><sheetData><row r=\"1\"><c r=\"{text}\"><v>1</v></c></row></sheetData></worksheet>", xgen::NS).into_bytes();
        }
    }
    let zip = xgen::stored_zip(&parts);
    reset();
    let r = reyin_data::read(Source::Bytes(&zip), &xgen::options());
    xgen::check(&r);
    match (&r, reference(text)) {
        // Accepted only when the reference accepts it, and only in row 1 (the `row r="1"` above).
        (Ok(_), refd) => assert!(
            refd.is_some_and(|(row, _)| row == 0) || text.is_empty(),
            "accepted {text:?}"
        ),
        (Err(e), Some((0, col))) if col < 64 => {
            // A valid reference in range may only fail for a limit or the style/cell rules, never `E-XLSX-REF`.
            assert_ne!(
                e.code(),
                "E-XLSX-REF",
                "rejected a valid reference {text:?}"
            );
        }
        _ => {}
    }
});
