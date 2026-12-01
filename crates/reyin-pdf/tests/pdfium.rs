//! PDFium backend tests. Skipped at runtime when no PDFium library is
//! available (see `build/pdfium.lock` and `build.rs`).

#![allow(clippy::unwrap_used)]
#![cfg(feature = "pdfium")]

use reyin_model::units::Dpi;
use reyin_pdf::{PdfBackend, PdfDocument, pdfium::PdfiumBackend};

fn backend_or_skip() -> PdfiumBackend {
    let backend = PdfiumBackend::new();
    if !backend.is_available() {
        eprintln!("SKIP: no PDFium library available (set REYIN_PDFIUM_PATH)");
        std::process::exit(0);
    }
    backend
}

fn open(backend: &PdfiumBackend, fixture: &str) -> Box<dyn PdfDocument> {
    backend
        .open(bytes::Bytes::from(reyin_fixtures::input(fixture)), None)
        .unwrap()
}

#[test]
fn opens_and_reports_page_sizes() {
    let backend = backend_or_skip();
    let doc = open(&backend, "vector_2x1in.pdf");
    assert_eq!(doc.page_count(), 1);
    let (w, h) = doc.page_size_pt(0).unwrap();
    assert!((w - 144.0).abs() < 0.5, "{w}");
    assert!((h - 72.0).abs() < 0.5, "{h}");
    assert!(doc.page_size_pt(1).is_err());
}

#[test]
fn opens_multipage_raster_fixture() {
    let backend = backend_or_skip();
    let doc = open(&backend, "raster_2pages_4x6in.pdf");
    assert_eq!(doc.page_count(), 2);
    let (w, h) = doc.page_size_pt(0).unwrap();
    assert!((w - 288.0).abs() < 1.0, "{w}");
    assert!((h - 432.0).abs() < 1.0, "{h}");
}

#[test]
fn rejects_malformed_pdf() {
    let backend = backend_or_skip();
    let err = match backend.open(
        bytes::Bytes::from(reyin_fixtures::input("hostile/not_a_pdf.pdf")),
        None,
    ) {
        Ok(_) => panic!("malformed PDF must be rejected"),
        Err(e) => e,
    };
    assert_eq!(err.code, reyin_model::ErrorCode::EInvalidDocument);
}

#[test]
fn banded_render_reassembles_full_page() {
    let backend = backend_or_skip();
    let dpi = Dpi::square(300);
    for fixture in ["vector_2x1in.pdf", "raster_2pages_4x6in.pdf"] {
        let mut full = open(&backend, fixture);
        let (w_pt, h_pt) = full.page_size_pt(0).unwrap();
        let w = (f64::from(w_pt) * 300.0 / 72.0).round() as usize;
        let h = (f64::from(h_pt) * 300.0 / 72.0).round() as usize;
        let mut whole = vec![0u8; w * h];
        full.render_band(0, dpi, 0, h as u32, &mut whole).unwrap();

        let mut banded = open(&backend, fixture);
        let mut reassembled = Vec::new();
        let mut y = 0u32;
        while y < h as u32 {
            let rows = 37u32.min(h as u32 - y); // awkward size on purpose
            let mut buf = vec![0u8; w * rows as usize];
            banded.render_band(0, dpi, y, rows, &mut buf).unwrap();
            reassembled.extend_from_slice(&buf);
            y += rows;
        }
        assert_eq!(whole.len(), reassembled.len(), "{fixture}");
        // Band seams can shift a scanline boundary by a sub-pixel amount
        // (the band matrix translates by an integer, but PDFium composes in
        // f32), flipping antialiased edge pixels by one grey level. Require
        // exactness for anything beyond ±2 and bound the seam drift tightly.
        let bad = whole
            .iter()
            .zip(&reassembled)
            .filter(|(a, b)| a.abs_diff(**b) > 2)
            .count();
        let drift = whole
            .iter()
            .zip(&reassembled)
            .filter(|(a, b)| a.abs_diff(**b) > 0)
            .count();
        assert_eq!(bad, 0, "{fixture}: banded render diverges from full render");
        assert!(
            drift * 1000 <= whole.len(),
            "{fixture}: {drift}/{} pixels drift at band seams",
            whole.len()
        );
    }
}

#[test]
fn white_margins_outside_content() {
    let backend = backend_or_skip();
    let mut doc = open(&backend, "vector_2x1in.pdf");
    let dpi = Dpi::square(203);
    let (w_pt, h_pt) = doc.page_size_pt(0).unwrap();
    let w = (f64::from(w_pt) * 203.0 / 72.0).round() as usize;
    let h = (f64::from(h_pt) * 203.0 / 72.0).round() as usize;
    let mut buf = vec![0u8; w * h];
    doc.render_band(0, dpi, 0, h as u32, &mut buf).unwrap();
    // Top-left corner is white margin in every fixture.
    assert!(buf[0] > 200, "corner pixel {}", buf[0]);
    // Somewhere in the middle there is dark content.
    let dark = buf.iter().filter(|&&p| p < 100).count();
    assert!(
        dark > 100,
        "expected rendered content, found {dark} dark px"
    );
}

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn encrypted_pdf_requires_password() {
    let backend = backend_or_skip();
    let data = bytes::Bytes::from(fixture("encrypted_user_pw.pdf"));

    let err = match backend.open(data.clone(), None) {
        Ok(_) => panic!("encrypted PDF must require a password"),
        Err(e) => e,
    };
    assert_eq!(err.code, reyin_model::ErrorCode::EAuth);

    let err = match backend.open(data.clone(), Some("wrong")) {
        Ok(_) => panic!("wrong password must be rejected"),
        Err(e) => e,
    };
    assert_eq!(err.code, reyin_model::ErrorCode::EAuth);

    let mut doc = backend.open(data, Some("reyin")).unwrap();
    assert_eq!(doc.page_count(), 1);
    let (w_pt, h_pt) = doc.page_size_pt(0).unwrap();
    assert!((w_pt - 612.0).abs() < 0.5, "{w_pt}");
    assert!((h_pt - 792.0).abs() < 0.5, "{h_pt}");
    let dpi = Dpi::square(72);
    let mut buf = vec![0u8; 612 * 16];
    doc.render_band(0, dpi, 128, 16, &mut buf).unwrap();
    // The black square content is at 144..432 pt; row 128 is white.
    assert!(buf[..612].iter().all(|&p| p > 200));
}

#[test]
fn page_limit_rejects_600_pages() {
    let backend = backend_or_skip();
    let data = bytes::Bytes::from(fixture("pages_600.pdf"));
    // The backend opens it; the adapter enforces the default 500-page limit.
    let doc = backend.open(data.clone(), None).unwrap();
    assert_eq!(doc.page_count(), 600);
    let target = common_setup();
    let err = match reyin_pdf::source_from_document(doc, &target, Default::default()) {
        Ok(_) => panic!("600-page document must be rejected"),
        Err(e) => e,
    };
    assert_eq!(err.code, reyin_model::ErrorCode::EDocumentTooLarge);
    // Raising the limit accepts it.
    let doc = backend.open(data, None).unwrap();
    let mut src = reyin_pdf::source_from_document(
        doc,
        &target,
        reyin_pdf::PdfOptions {
            max_pages: 600,
            ..Default::default()
        },
    )
    .unwrap();
    let mut count = 0;
    while src.next_page().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 600);
}

fn common_setup() -> reyin_model::raster::PageSetup {
    // 4×6 in at 203 dpi.
    let dots = |inch: f64| (inch * 203.0).round() as u32;
    use reyin_model::media::MediaSize;
    use reyin_model::options::{
        Dither, LabelMode, MediaTracking, PrintMethod, ResolvedOptions, Roll, Scaling,
    };
    use reyin_model::units::{Dots, Um};
    reyin_model::raster::PageSetup {
        index: 0,
        width: Dots(dots(4.0)),
        length: Dots(dots(6.0)),
        dpi: Dpi::square(203),
        options: ResolvedOptions {
            label_mode: LabelMode::TearOff,
            tear_offset: Um(0),
            media_tracking: MediaTracking::Continuous,
            media_top_offset: Um(0),
            media_left_offset: Um(0),
            darkness_pct: 50,
            resolution: Dpi::square(203),
            roll: Roll::Main,
            speed_ips_x10: 0,
            media_size: MediaSize {
                width: Um(101_600),
                length: Some(Um(152_400)),
            },
            print_method: PrintMethod::DirectThermal,
            copies: 1,
            cut_every: None,
            dither: Dither::Ordered,
            scaling: Scaling::Fit,
            orientation: reyin_model::geometry::Rotation::R0,
        },
        last: true,
    }
}

#[test]
fn carrier_label_on_letter_crops_and_prints_1to1() {
    let backend = backend_or_skip();
    let target = common_setup();
    let mut src = reyin_pdf::source(
        &backend,
        bytes::Bytes::from(fixture("carrier_label_4x6_on_letter.pdf")),
        &target,
        reyin_pdf::PdfOptions {
            crop: reyin_pdf::CropMode::AutoLabel,
            ..Default::default()
        },
    )
    .unwrap();
    let (w, h, gray) = collect(&mut *src);
    assert_eq!((w, h), (target.width.0, target.length.0));
    // The label frame and content must produce a substantial black area.
    let dark = gray.iter().filter(|&&p| p < 100).count();
    assert!(
        dark > gray.len() / 10,
        "expected a printed label, {dark}/{} dark",
        gray.len()
    );
    // Without crop, the Letter page is fitted and the label area shrinks.
    let mut uncropped = reyin_pdf::source(
        &backend,
        bytes::Bytes::from(fixture("carrier_label_4x6_on_letter.pdf")),
        &target,
        reyin_pdf::PdfOptions {
            crop: reyin_pdf::CropMode::None,
            ..Default::default()
        },
    )
    .unwrap();
    let (_, _, gray2) = collect(&mut *uncropped);
    let dark2 = gray2.iter().filter(|&&p| p < 100).count();
    assert!(
        dark > dark2 * 3 / 2,
        "crop must enlarge the label ({dark} vs {dark2})"
    );
}

fn collect(src: &mut dyn reyin_formats::GraySource) -> (u32, u32, Vec<u8>) {
    let page = src.next_page().unwrap().expect("one page");
    let mut gray = Vec::new();
    let mut buf = Vec::new();
    while let Some(band) = src.next_band(256, &mut buf).unwrap() {
        for r in 0..band.rows as usize {
            let start = r * band.stride;
            gray.extend_from_slice(&buf[start..start + band.width as usize]);
        }
    }
    (page.width_px, page.height_px, gray)
}
