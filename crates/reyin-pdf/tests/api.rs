//! Adapter-level tests with the deterministic fake backend: fitting, auto
//! crop, page limits and multi-page iteration. No native libraries needed.

#![allow(clippy::unwrap_used)]

mod common;

use bytes::Bytes;
use reyin_model::ErrorCode;
use reyin_model::units::Dpi;
use reyin_pdf::testutil::{FakeBackend, FakePage};
use reyin_pdf::{CropMode, PdfOptions, source};

fn opts(crop: CropMode) -> PdfOptions {
    PdfOptions {
        crop,
        ..Default::default()
    }
}

#[test]
fn one_to_one_page_fills_target() {
    // 4×6 in solid page on 4×6 in media at 203 dpi → every dot black.
    let backend = FakeBackend {
        pages: vec![FakePage::solid(288.0, 432.0)],
    };
    let target = common::page_setup_in(4.0, 6.0, 203);
    let mut src = source(&backend, Bytes::new(), &target, opts(CropMode::None)).unwrap();
    let (w, h, gray) = common::collect_page(&mut *src).unwrap();
    assert_eq!((w, h), (target.width.0, target.length.0));
    assert!(gray.iter().all(|&p| p == 0), "1:1 solid page must fill");
    assert!(src.next_page().unwrap().is_none());
}

#[test]
fn smaller_page_is_fitted() {
    // 2×1 in solid page on 4×6 in media with Scaling::Fit → a centred black
    // rectangle half the media width.
    let backend = FakeBackend {
        pages: vec![FakePage::solid(144.0, 72.0)],
    };
    let target = common::page_setup(102, Some(152), 203);
    let mut src = source(&backend, Bytes::new(), &target, opts(CropMode::None)).unwrap();
    let (w, h, gray) = common::collect_page(&mut *src).unwrap();
    assert_eq!((w, h), (target.width.0, target.length.0));
    let black = gray.iter().filter(|&&p| p == 0).count();
    let total = gray.len();
    // Fit scales 2×1 in onto 4×6 in: exactly half the width, ratio kept.
    // Fit: source 406×203 px scaled by min(812/406, 1218/203) = 2.0 exactly.
    let expected: f64 = 812.0 * 406.0;
    assert!(
        (black as f64 - expected).abs() < (total as f64) * 0.01,
        "black {black} vs expected {expected}"
    );
    assert!(gray[0] == 255, "corner stays white");
}

#[test]
fn landscape_page_rotates_to_media() {
    // 6×4 in solid page on 4×6 in media → rotated 90°, fills the target.
    let backend = FakeBackend {
        pages: vec![FakePage::solid(432.0, 288.0)],
    };
    let target = common::page_setup_in(4.0, 6.0, 203);
    let mut src = source(&backend, Bytes::new(), &target, opts(CropMode::None)).unwrap();
    let (_, _, gray) = common::collect_page(&mut *src).unwrap();
    assert!(
        gray.iter().all(|&p| p == 0),
        "rotated 1:1 page must fill the target"
    );
}

#[test]
fn auto_label_crop_crops_to_content() {
    // Letter page with a centred 4×6 in black region on 4×6 in media → crop
    // detects the label and the target prints 1:1 black.
    let backend = FakeBackend {
        pages: vec![FakePage::letter_with((160.0, 178.0, 452.0, 614.0))],
    };
    let target = common::page_setup_in(4.0, 6.0, 203);
    let mut src = source(&backend, Bytes::new(), &target, opts(CropMode::AutoLabel)).unwrap();
    let (_, _, gray) = common::collect_page(&mut *src).unwrap();
    assert!(
        gray.iter().all(|&p| p == 0),
        "auto-cropped carrier label must print 1:1"
    );
}

#[test]
fn auto_label_crop_ignores_oversized_content() {
    // Content twice the media width: no crop, so the page falls back to Fit.
    let backend = FakeBackend {
        pages: vec![FakePage::letter_with((36.0, 36.0, 576.0, 756.0))],
    };
    let target = common::page_setup(102, Some(152), 203);
    let mut src = source(&backend, Bytes::new(), &target, opts(CropMode::AutoLabel)).unwrap();
    let (_, _, gray) = common::collect_page(&mut *src).unwrap();
    // Fitted Letter: the content region keeps its share of the page area
    // (540×720 pt of 612×792 pt ≈ 80 %).
    let black = gray.iter().filter(|&&p| p == 0).count();
    let fraction = black as f64 / gray.len() as f64;
    assert!(
        (0.60..0.78).contains(&fraction),
        "black fraction {fraction}"
    );
}

#[test]
fn no_crop_mode_renders_full_letter() {
    let backend = FakeBackend {
        pages: vec![FakePage::letter_with((160.0, 178.0, 452.0, 614.0))],
    };
    let target = common::page_setup(102, Some(152), 203);
    let mut src = source(&backend, Bytes::new(), &target, opts(CropMode::None)).unwrap();
    let (_, _, gray) = common::collect_page(&mut *src).unwrap();
    // Letter fit onto 4×6: the 4×6 content region occupies (6/11.7)² of the
    // fitted area.
    let black = gray.iter().filter(|&&p| p == 0).count();
    assert!(black > 0);
    assert!(black < gray.len() / 3, "most of the page must stay white");
}

#[test]
fn page_limit_is_enforced() {
    let backend = FakeBackend {
        pages: vec![FakePage::blank(288.0, 432.0); 600],
    };
    let target = common::page_setup(102, Some(152), 203);
    let err = match source(&backend, Bytes::new(), &target, opts(CropMode::None)) {
        Ok(_) => panic!("600-page document must be rejected by default"),
        Err(e) => e,
    };
    assert_eq!(err.code, ErrorCode::EDocumentTooLarge);

    // Raising the limit accepts the document.
    let options = PdfOptions {
        max_pages: 600,
        ..opts(CropMode::None)
    };
    let mut src = source(&backend, Bytes::new(), &target, options).unwrap();
    let mut count = 0;
    while src.next_page().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 600);
}

#[test]
fn pixel_cap_rejects_absurd_pages() {
    // 40×40 in page at 203 dpi = 8100×8100 ≈ 66 MP > 64 MP cap.
    let backend = FakeBackend {
        pages: vec![FakePage::blank(2880.0, 2880.0)],
    };
    let target = common::page_setup(102, Some(152), 203);
    let mut src = source(&backend, Bytes::new(), &target, opts(CropMode::None)).unwrap();
    let err = src.next_page().unwrap_err();
    assert_eq!(err.code, ErrorCode::EDocumentTooLarge);
}

#[test]
fn multi_page_iteration() {
    let backend = FakeBackend {
        pages: vec![
            FakePage::solid(288.0, 432.0),
            FakePage::blank(288.0, 432.0),
            FakePage::solid(432.0, 288.0),
        ],
    };
    let target = common::page_setup_in(4.0, 6.0, 203);
    let mut src = source(&backend, Bytes::new(), &target, opts(CropMode::None)).unwrap();
    let (_, _, p1) = common::collect_page(&mut *src).unwrap();
    let (_, _, p2) = common::collect_page(&mut *src).unwrap();
    let (_, _, p3) = common::collect_page(&mut *src).unwrap();
    assert!(p1.iter().all(|&p| p == 0));
    assert!(p2.iter().all(|&p| p == 255));
    assert!(p3.iter().all(|&p| p == 0));
    assert!(src.next_page().unwrap().is_none());
}

#[test]
fn anisotropic_dpi_is_supported() {
    // 1×1 in page at 203×406 dpi on 1×1 in media: 1:1 maps to a 203×406 dot
    // source that Fitter centres on the 203×406 target.
    let backend = FakeBackend {
        pages: vec![FakePage::solid(72.0, 72.0)],
    };
    let mut target = common::page_setup(25, Some(25), 203);
    target.dpi = Dpi { x: 203, y: 406 };
    target.options.resolution = target.dpi;
    target.length = reyin_model::units::Dots(406);
    let mut src = source(&backend, Bytes::new(), &target, opts(CropMode::None)).unwrap();
    let (_, _, gray) = common::collect_page(&mut *src).unwrap();
    assert!(gray.iter().all(|&p| p == 0));
}
