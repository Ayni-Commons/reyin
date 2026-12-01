//! Fuzz the pure-Rust hayro PDF backend .
//!
//! Feeds arbitrary bytes to `HayroBackend::open` (the hayro-syntax parser)
//! and, when it opens, renders the first pages' first band at 72 dpi. The
//! render path parses the page content stream, so this covers both the
//! parser and the renderer for hostile input.

#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_pdf::PdfBackend;

fuzz_target!(|data: &[u8]| {
    let backend = reyin_pdf::hayro::HayroBackend;
    if let Ok(mut doc) = backend.open(bytes::Bytes::copy_from_slice(data), None) {
        let pages = doc.page_count().min(3);
        for index in 0..pages {
            if let Ok((w_pt, h_pt)) = doc.page_size_pt(index) {
                // 72 dpi = 1 px per point.
                let w = w_pt.round().max(0.0) as usize;
                let h = h_pt.round().max(0.0) as usize;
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
