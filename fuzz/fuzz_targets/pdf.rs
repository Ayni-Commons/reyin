//! Fuzz the reyin-pdf untrusted-input surface:
//!
//! - the worker protocol decoder (our own parser; must be total, never
//!   panic, never over-allocate on attacker lengths);
//! - `PdfiumBackend::open` + first-band render on arbitrary bytes (PDFium
//!   itself is fuzzed upstream; this catches regressions in our glue).
//!
//! Runs against the real PDFium when a library is available; the decoder
//! half always runs.

#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use reyin_pdf::PdfBackend;

fn pdfium_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| reyin_pdf::pdfium::PdfiumBackend::new().is_available())
}

fuzz_target!(|data: &[u8]| {
    // Worker protocol decoder: total on any input.
    let _ = reyin_pdf::worker::decode_request(data);

    if !pdfium_available() {
        return;
    }
    let backend = reyin_pdf::pdfium::PdfiumBackend::new();
    if let Ok(mut doc) = backend.open(bytes::Bytes::copy_from_slice(data), None) {
        let pages = doc.page_count().min(3);
        for index in 0..pages {
            if let Ok((w_pt, h_pt)) = doc.page_size_pt(index) {
                let w = (f64::from(w_pt) * 72.0_f64 / 72.0).round() as usize;
                let h = (f64::from(h_pt) * 72.0_f64 / 72.0).round() as usize;
                // Bound the render: one 64-row band at 72 dpi. A hostile
                // MediaBox can declare an absurd width, so skip the render
                // rather than size the buffer straight from the page — the
                // same 64 megapixel spirit as the production cap.
                let rows = 64usize.min(h.max(1));
                let pixels = w.saturating_mul(rows);
                if pixels > reyin_pdf::MAX_PAGE_PIXELS as usize {
                    continue;
                }
                let mut buf = vec![0u8; pixels];
                let _ = doc.render_band(
                    index,
                    reyin_model::units::Dpi::square(72),
                    0,
                    rows as u32,
                    &mut buf,
                );
            }
        }
    }
});
