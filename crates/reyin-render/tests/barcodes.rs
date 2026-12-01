//! Barcode scan tests: render every symbology at its minimum module width, then
//! decode exactly what the printer receives — 1D run-length patterns and 2D module
//! grids with `anyd`, QR with `reyin-qr`'s verify (incl. ±1-dot print growth).

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

mod common;

use anyd::output::{BitMatrix, Encoding, LinearPattern};
use anyd::traits::Decode;
use reyin_model::geometry::{Rect, Rotation};
use reyin_model::label::*;
use reyin_model::units::Um;
use reyin_render::{FontSet, Renderer};

use common::*;

fn common(id: &str, x: i32, y: i32, w: i32, h: i32) -> ElementCommon {
    ElementCommon {
        id: id.into(),
        frame: Rect {
            x: Um(x),
            y: Um(y),
            w: Um(w),
            h: Um(h),
        },
        rotation: Rotation::R0,
        locked: false,
        hidden: false,
        print_if: None,
    }
}

/// Render a one-element document at 203 dpi; returns the page and the element box.
fn render_one(
    el: Element,
    width_mm: i32,
    length_mm: i32,
) -> (Page, reyin_model::geometry::DotRect) {
    let m = label_media(width_mm, length_mm);
    let d = doc("scan", &m, vec![el]);
    let renderer = Renderer::new(FontSet::bundled());
    let assets = MemAssets::default();
    let media = media(width_mm, length_mm, 203);
    let device = device(media, 203);
    let layout = renderer.layout(&d, &assets, &device, NOW).expect("layout");
    assert!(
        layout.warnings.is_empty(),
        "scan fixtures must lay out cleanly: {:?}",
        layout.warnings
    );
    let id = layout.element_boxes[0].0.clone();
    let b = layout
        .element_boxes
        .iter()
        .find(|(e, _)| *e == id)
        .map(|(_, b)| *b)
        .expect("element box");
    let (w, h, stride, data) = render_page(&renderer, &layout);
    (Page { w, h, stride, data }, b)
}

/// Extract the 1D module pattern of a rendered symbol: the row with the most ink,
/// stripped to the first/last black dot, downsampled by `module_dots`.
fn extract_linear(page: &Page, module_dots: u32) -> LinearPattern {
    let (x0, y0, x1, y1) = page.ink_bbox().expect("some ink");
    // The bars are the widest solid runs; the row with the most ink is a bar row.
    let mut best_row = y0;
    let mut best_count = 0;
    for y in y0..=y1 {
        let count = (x0..=x1).filter(|&x| page.dot(x, y)).count();
        if count > best_count {
            best_count = count;
            best_row = y;
        }
    }
    let first = (x0..=x1).find(|&x| page.dot(x, best_row)).unwrap_or(x0);
    let last = (x0..=x1).rfind(|&x| page.dot(x, best_row)).unwrap_or(x1);
    let mut modules = Vec::new();
    let mut x = first;
    while x <= last {
        modules.push(page.dot(x, best_row));
        x += module_dots.max(1);
    }
    LinearPattern {
        modules,
        quiet_zone: 0,
    }
}

/// Extract a 2D module grid from the ink bounding box, sampled at
/// (`x_pitch`, `y_pitch`) dots per module.
fn extract_grid(page: &Page, x_pitch: u32, y_pitch: u32, quiet: usize) -> BitMatrix {
    let (x0, y0, x1, y1) = page.ink_bbox().expect("some ink");
    let w = (x1 - x0 + 1) / x_pitch;
    let h = (y1 - y0 + 1) / y_pitch;
    let mut grid = BitMatrix::new(w as usize, h as usize, quiet);
    for my in 0..h {
        for mx in 0..w {
            // Sample the centre of each module cell.
            let sx = x0 + mx * x_pitch + x_pitch / 2;
            let sy = y0 + my * y_pitch + y_pitch / 2;
            if page.dot(sx, sy) {
                grid.set(mx as usize, my as usize, true);
            }
        }
    }
    grid
}

fn barcode(
    id: &str,
    symbology: Symbology1d,
    data: &str,
    module_um: i32,
    check_digit: bool,
) -> Element {
    Element::Barcode(BarcodeElement {
        // 3 mm inset and a 14 mm frame keep the symbol inside the 2..18 mm safe
        // area of the 60x20 mm fixtures, so the scan fixtures stay warning-free.
        common: common(id, 3000, 3000, 54_000, 14_000),
        symbology,
        data: data.into(),
        module_um: Um(module_um),
        height_um: Um(8000),
        human_readable: HumanReadable::None,
        check_digit,
        gs1: false,
    })
}

fn decode_1d(pattern: &LinearPattern, kind: Symbology1d, check: bool) -> String {
    let encoding = Encoding::Linear(pattern.clone());
    let symbol = match kind {
        Symbology1d::Code128 | Symbology1d::Gs1_128 => {
            anyd::codes::code128::Code128Decoder::new().decode(&encoding)
        }
        Symbology1d::Code39 => anyd::codes::code39::Code39Decoder::new()
            .with_check_digit(check)
            .decode(&encoding),
        Symbology1d::Itf14 => anyd::codes::itf::ItfDecoder::with_check(check).decode(&encoding),
        Symbology1d::Codabar => anyd::codes::codabar::CodabarDecoder::new().decode(&encoding),
        Symbology1d::Ean13 | Symbology1d::Ean8 | Symbology1d::UpcA | Symbology1d::UpcE => {
            anyd::codes::ean::EanDecoder::new().decode(&encoding)
        }
    };
    let symbol = symbol.unwrap_or_else(|e| panic!("decode {kind:?}: {e:?}"));
    String::from_utf8_lossy(&symbol.payload_bytes()).into_owned()
}

/// The dot pitch of a 1-dot module at 203 dpi.
const MIN_MODULE_UM: i32 = 127;

#[test]
fn code128_roundtrip() {
    let (page, _) = render_one(
        barcode(
            "c",
            Symbology1d::Code128,
            "REYIN-128-OK",
            MIN_MODULE_UM,
            false,
        ),
        60,
        20,
    );
    let pattern = extract_linear(&page, 1);
    assert_eq!(
        decode_1d(&pattern, Symbology1d::Code128, false),
        "REYIN-128-OK"
    );
}

#[test]
fn gs1_128_roundtrip() {
    let mut el = barcode(
        "c",
        Symbology1d::Gs1_128,
        "(01)00614141999996(10)ABC",
        MIN_MODULE_UM,
        false,
    );
    if let Element::Barcode(b) = &mut el {
        b.gs1 = true;
    }
    let (page, _) = render_one(el, 60, 20);
    let pattern = extract_linear(&page, 1);
    let text = decode_1d(&pattern, Symbology1d::Gs1_128, false);
    assert!(text.contains("00614141999996"), "GTIN in {text:?}");
    assert!(text.contains("ABC"), "batch in {text:?}");
}

#[test]
fn ean13_roundtrip() {
    let (page, _) = render_one(
        barcode(
            "c",
            Symbology1d::Ean13,
            "590123412345",
            MIN_MODULE_UM,
            false,
        ),
        60,
        20,
    );
    let pattern = extract_linear(&page, 1);
    assert_eq!(
        decode_1d(&pattern, Symbology1d::Ean13, false),
        "5901234123457"
    );
}

#[test]
fn ean8_roundtrip() {
    let (page, _) = render_one(
        barcode("c", Symbology1d::Ean8, "5512345", MIN_MODULE_UM, false),
        60,
        20,
    );
    let pattern = extract_linear(&page, 1);
    assert_eq!(decode_1d(&pattern, Symbology1d::Ean8, false), "55123457");
}

#[test]
fn upca_roundtrip() {
    let (page, _) = render_one(
        barcode("c", Symbology1d::UpcA, "01234567890", MIN_MODULE_UM, false),
        60,
        20,
    );
    let pattern = extract_linear(&page, 1);
    assert_eq!(
        decode_1d(&pattern, Symbology1d::UpcA, false),
        "012345678905"
    );
}

#[test]
fn upce_roundtrip() {
    let (page, _) = render_one(
        barcode("c", Symbology1d::UpcE, "0123456", MIN_MODULE_UM, false),
        60,
        20,
    );
    let pattern = extract_linear(&page, 1);
    let text = decode_1d(&pattern, Symbology1d::UpcE, false);
    // UPC-E with the computed check digit.
    assert_eq!(text, "01234565", "{text}");
}

#[test]
fn code39_roundtrip_with_check() {
    let (page, _) = render_one(
        barcode("c", Symbology1d::Code39, "REYIN-39", MIN_MODULE_UM, true),
        60,
        20,
    );
    let pattern = extract_linear(&page, 1);
    assert_eq!(decode_1d(&pattern, Symbology1d::Code39, true), "REYIN-39");
}

#[test]
fn itf14_roundtrip() {
    let (page, _) = render_one(
        barcode(
            "c",
            Symbology1d::Itf14,
            "0590123412345",
            MIN_MODULE_UM,
            false,
        ),
        60,
        20,
    );
    let pattern = extract_linear(&page, 1);
    assert_eq!(
        decode_1d(&pattern, Symbology1d::Itf14, true),
        "0590123412345"
    );
}

#[test]
fn codabar_roundtrip() {
    let (page, _) = render_one(
        barcode("c", Symbology1d::Codabar, "A123-45B", MIN_MODULE_UM, false),
        60,
        20,
    );
    let pattern = extract_linear(&page, 1);
    // The decoder strips the start/stop characters from the payload.
    assert_eq!(decode_1d(&pattern, Symbology1d::Codabar, false), "123-45");
}

fn matrix2d(id: &str, sym: Matrix2dSymbology, data: &str, module_um: i32) -> Element {
    Element::Matrix2d(Matrix2dElement {
        common: common(id, 3000, 3000, 54_000, 24_000),
        symbology: sym,
        data: data.into(),
        module_um: Um(module_um),
        options: Default::default(),
    })
}

fn decode_2d(grid: &BitMatrix, sym: Matrix2dSymbology) -> String {
    let encoding = Encoding::Matrix(grid.clone());
    let symbol = match sym {
        Matrix2dSymbology::Datamatrix => {
            anyd::codes::datamatrix::DataMatrixDecoder::new().decode(&encoding)
        }
        Matrix2dSymbology::Pdf417 => anyd::codes::pdf417::Pdf417Decoder::new().decode(&encoding),
        Matrix2dSymbology::Aztec => anyd::codes::aztec::AztecDecoder::new().decode(&encoding),
    };
    let symbol = symbol.unwrap_or_else(|e| panic!("decode {sym:?}: {e:?}"));
    String::from_utf8_lossy(&symbol.payload_bytes()).into_owned()
}

#[test]
fn datamatrix_roundtrip() {
    let (page, _) = render_one(
        matrix2d(
            "m",
            Matrix2dSymbology::Datamatrix,
            "REYIN-DM-2026",
            MIN_MODULE_UM,
        ),
        60,
        30,
    );
    let grid = extract_grid(&page, 1, 1, 1);
    assert_eq!(
        decode_2d(&grid, Matrix2dSymbology::Datamatrix),
        "REYIN-DM-2026"
    );
}

#[test]
fn datamatrix_gs1_renders_valid_symbol() {
    // anyd's Data Matrix decoder has no FNC1 support, so a GS1 symbol cannot be
    // round-tripped with it; assert the structural invariants instead (solid L
    // border, square symbol, decodable size class).
    let mut el = matrix2d("m", Matrix2dSymbology::Datamatrix, "", MIN_MODULE_UM);
    let Element::Matrix2d(m) = &mut el else {
        unreachable!()
    };
    m.data = "(01)00614141999996".into();
    m.options
        .insert("gs1".into(), serde_json::Value::Bool(true));
    let (page, _) = render_one(el, 60, 30);
    let grid = extract_grid(&page, 1, 1, 1);
    let (w, h) = (grid.width(), grid.height());
    assert_eq!(w, h, "square symbol, got {w}x{h}");
    // Solid left column and bottom row (the Data Matrix solid border).
    for y in 0..h {
        assert!(grid.get(0, y), "solid left border at row {y}");
    }
    for x in 0..w {
        assert!(grid.get(x, h - 1), "solid bottom border at col {x}");
    }
}

#[test]
fn pdf417_roundtrip() {
    let (page, _) = render_one(
        matrix2d(
            "m",
            Matrix2dSymbology::Pdf417,
            "REYIN-PDF417-ROW-DATA-0123456789",
            MIN_MODULE_UM,
        ),
        90,
        40,
    );
    // anyd expects the physical module grid: 3 module-dots per row at minimum
    // pitch (the decoder checks the height is a multiple of the row height).
    let grid = extract_grid(&page, 1, 1, 2);
    assert_eq!(
        decode_2d(&grid, Matrix2dSymbology::Pdf417),
        "REYIN-PDF417-ROW-DATA-0123456789"
    );
}

#[test]
fn aztec_roundtrip() {
    let (page, _) = render_one(
        matrix2d(
            "m",
            Matrix2dSymbology::Aztec,
            "REYIN-AZTEC-OK",
            MIN_MODULE_UM,
        ),
        60,
        30,
    );
    let grid = extract_grid(&page, 1, 1, 0);
    assert_eq!(decode_2d(&grid, Matrix2dSymbology::Aztec), "REYIN-AZTEC-OK");
}

#[test]
fn aztec_compact_roundtrip() {
    let mut el = matrix2d("m", Matrix2dSymbology::Aztec, "COMPACT", MIN_MODULE_UM);
    let Element::Matrix2d(m) = &mut el else {
        unreachable!()
    };
    m.options
        .insert("compact".into(), serde_json::Value::Bool(true));
    let (page, _) = render_one(el, 60, 30);
    let grid = extract_grid(&page, 1, 1, 0);
    assert_eq!(decode_2d(&grid, Matrix2dSymbology::Aztec), "COMPACT");
}

/// QR goes through reyin-qr's verifier: the rendered symbol plus ±1 dot of print
/// growth must all decode (see docs/standards/qr-code.md "Print growth").
#[test]
fn rasterization_rejects_a_drawn_qr_that_does_not_decode() {
    let m = label_media(50, 40);
    let qr = Element::Qr(QrElement {
        common: common("q", 3000, 3000, 30_000, 30_000),
        payload: serde_json::json!({"format": "text", "text": "covered"}),
        ecc: Ecc::M,
        min_module_um: Um(400),
        version: None,
        logo: None,
    });
    // A black rectangle drawn after the QR covers the symbol.
    let cover = Element::Rect(RectElement {
        common: common("cover", 3000, 3000, 30_000, 30_000),
        fill: Fill::Black,
        stroke_um: Um(0),
        corner_radius_um: Um(0),
    });
    let d = doc("qr", &m, vec![qr, cover]);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer
        .layout(
            &d,
            &MemAssets::default(),
            &device(media(50, 40, 203), 203),
            NOW,
        )
        .expect("layout");
    // The editor preview uses the same pixels without the decode, so a QR being
    // edited/overlapped is still visible.
    renderer
        .preview_png(&layout, reyin_render::PreviewOptions::default())
        .expect("preview renders a covered QR");
    let err = renderer
        .rasterize(&layout, 64, &mut |band| band.validate())
        .expect_err("a covered QR must fail verification");
    assert_eq!(err.code, reyin_model::ErrorCode::EQrVerifyFailed);
}

#[test]
fn qr_in_repeated_cells_verifies_every_copy() {
    let el = Element::Qr(QrElement {
        common: common("q", 3000, 3000, 20_000, 20_000),
        payload: serde_json::json!({"format": "text", "text": "multi-up"}),
        ecc: Ecc::M,
        min_module_um: Um(400),
        version: None,
        logo: None,
    });
    let m = label_media(90, 100);
    let mut d = doc("qr", &m, vec![el]);
    d.repeat = Some(RepeatSpec {
        across: 2,
        column_gap: Um(0),
    });
    let renderer = Renderer::new(FontSet::bundled());
    // A wider virtual head so two 90 mm cells fit side by side.
    let mut target = device(media(90, 100, 203), 203);
    target.head_width = reyin_model::units::Dots(4000);
    let layout = renderer
        .layout(&d, &MemAssets::default(), &target, NOW)
        .expect("layout");
    // Both virtual cells carry a QR check and both decode.
    render_page(&renderer, &layout);
}

#[test]
fn qr_inside_a_rotated_group_verifies() {
    let qr = Element::Qr(QrElement {
        common: common("q", 0, 0, 26_000, 26_000),
        payload: serde_json::json!({"format": "text", "text": "group"}),
        ecc: Ecc::M,
        min_module_um: Um(400),
        version: None,
        logo: None,
    });
    let mut group_common = common("g", 3000, 3000, 26_000, 26_000);
    group_common.rotation = Rotation::R90;
    let group = Element::Group(GroupElement {
        common: group_common,
        children: vec![qr],
    });
    let m = label_media(50, 40);
    let d = doc("qr", &m, vec![group]);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer
        .layout(
            &d,
            &MemAssets::default(),
            &device(media(50, 40, 203), 203),
            NOW,
        )
        .expect("layout");
    render_page(&renderer, &layout);
}

#[test]
fn qr_with_non_ascii_payload_verifies_from_the_raster() {
    let el = Element::Qr(QrElement {
        common: common("q", 3000, 3000, 30_000, 30_000),
        payload: serde_json::json!({"format": "text", "text": "Acentuação 😀"}),
        ecc: Ecc::M,
        min_module_um: Um(400),
        version: None,
        logo: None,
    });
    let m = label_media(50, 40);
    let d = doc("qr", &m, vec![el]);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer
        .layout(
            &d,
            &MemAssets::default(),
            &device(media(50, 40, 203), 203),
            NOW,
        )
        .expect("layout");
    render_page(&renderer, &layout);
}

#[test]
fn ink_outside_the_symbol_quiet_zone_does_not_fail_verification() {
    let el = Element::Qr(QrElement {
        common: common("q", 3000, 3000, 80_000, 30_000),
        payload: serde_json::json!({"format": "text", "text": "hi"}),
        ecc: Ecc::M,
        min_module_um: Um(400),
        version: None,
        logo: None,
    });
    // A small black square in the frame corner, far from the centred symbol and
    // its quiet zone, must not be decoded as part of the QR.
    let mark = Element::Rect(RectElement {
        common: common("mark", 5000, 5000, 2000, 2000),
        fill: Fill::Black,
        stroke_um: Um(0),
        corner_radius_um: Um(0),
    });
    let m = label_media(100, 40);
    let d = doc("qr", &m, vec![el, mark]);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer
        .layout(
            &d,
            &MemAssets::default(),
            &device(media(100, 40, 203), 203),
            NOW,
        )
        .expect("layout");
    render_page(&renderer, &layout);
}

#[test]
fn palette_sized_qr_verifies() {
    let el = Element::Qr(QrElement {
        common: common("qr", 1000, 1000, 30_000, 30_000),
        payload: serde_json::json!({"format": "url", "url": "https://reyin.example.com"}),
        ecc: Ecc::M,
        min_module_um: Um(400),
        version: None,
        logo: None,
    });
    let m = label_media(40, 40);
    let d = doc("qr", &m, vec![el]);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer
        .layout(
            &d,
            &MemAssets::default(),
            &device(media(40, 40, 203), 203),
            NOW,
        )
        .expect("layout");
    render_page(&renderer, &layout);
}

#[test]
fn qr_with_logo_and_rotation_verifies_the_drawn_region() {
    let mut el = Element::Qr(QrElement {
        common: common("q", 6000, 6000, 40_000, 40_000),
        payload: serde_json::json!({"format": "url", "url": "https://example.com/logo"}),
        ecc: Ecc::H,
        min_module_um: Um(400),
        version: None,
        logo: Some("logo".into()),
    });
    if let Element::Qr(qr) = &mut el {
        qr.common.rotation = Rotation::R90;
    }
    let m = label_media(60, 60);
    let d = doc("qr", &m, vec![el]);
    let renderer = Renderer::new(FontSet::bundled());
    let mut assets = MemAssets::default();
    assets.0.insert("logo".into(), tiny_png());
    let layout = renderer
        .layout(&d, &assets, &device(media(60, 60, 203), 203), NOW)
        .expect("layout");
    // Rasterizing decodes the drawn region (logo, rotation and offsets included).
    render_page(&renderer, &layout);
}

#[test]
fn qr_verifies_with_print_growth() {
    let payload = serde_json::json!({"format": "url", "url": "https://example.com/qr-verify"});
    let el = Element::Qr(QrElement {
        common: common("q", 3000, 3000, 30_000, 30_000),
        payload,
        ecc: Ecc::M,
        min_module_um: Um(400),
        version: None,
        logo: None,
    });
    let m = label_media(50, 40);
    let d = doc("qr", &m, vec![el]);
    let renderer = Renderer::new(FontSet::bundled());
    let assets = MemAssets::default();
    let media = media(50, 40, 203);
    let device = device(media, 203);
    let layout = renderer.layout(&d, &assets, &device, NOW).expect("layout");
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let _ = (w, h);
    // The whole frame is the verify region (the symbol is centred in it).
    let side = layout.element_boxes[0].1.w as usize;
    let y0 = layout.element_boxes[0].1.y as usize;
    let x0 = layout.element_boxes[0].1.x as usize;
    let row_bytes = side.div_ceil(8);
    let mut region = vec![0u8; row_bytes * side];
    for row in 0..side {
        for x in 0..side {
            let px = x0 + x;
            let py = y0 + row;
            let byte = data[py * stride + px / 8];
            if byte & (0x80 >> (px % 8)) != 0 {
                region[row * row_bytes + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    let expected = reyin_qr::Payload::Url {
        url: "https://example.com/qr-verify".into(),
    }
    .encode()
    .expect("payload encodes");
    let region = reyin_qr::RasterRegion {
        width: reyin_model::units::Dots(side as u32),
        height: reyin_model::units::Dots(side as u32),
        stride: row_bytes,
        data: &region,
    };
    reyin_qr::verify(&region, &expected).expect("QR verifies incl. print growth");
}

/// Independent pixel-grid oracle: rotate the already rasterized R0 composite,
/// without calling the renderer's bitmap, box or point rotation helpers.
fn rotate_ink(page: &Page, turns: u8, cx: i64, cy: i64) -> std::collections::BTreeSet<(i64, i64)> {
    let mut ink = std::collections::BTreeSet::new();
    for y in 0..page.h {
        for x in 0..page.w {
            if page.dot(x, y) {
                let (mut px, mut py) = (i64::from(x), i64::from(y));
                for _ in 0..turns {
                    // Pixel centres rotate clockwise; the -1 maps half-open cells.
                    (px, py) = (cx + cy - py - 1, cy + px - cx);
                }
                ink.insert((px, py));
            }
        }
    }
    ink
}

fn render_rotated_barcode(
    hr: HumanReadable,
    element: Rotation,
    group: Rotation,
    orientation: Rotation,
    feed: Rotation,
) -> (Page, reyin_model::geometry::DotRect) {
    render_barcode_with_height(hr, element, group, orientation, feed, 20_000)
}

fn render_barcode_with_height(
    hr: HumanReadable,
    element: Rotation,
    group: Rotation,
    orientation: Rotation,
    feed: Rotation,
    height: i32,
) -> (Page, reyin_model::geometry::DotRect) {
    let mut b = barcode(
        "rotation",
        Symbology1d::Code128,
        "A19Z-7",
        MIN_MODULE_UM,
        false,
    );
    let Element::Barcode(ref mut value) = b else {
        unreachable!()
    };
    value.human_readable = hr;
    value.common = common("rotation", 20_000, 20_000, 40_000, height);
    value.common.rotation = element;
    let elements = if group == Rotation::R0 {
        vec![b]
    } else {
        // The child's frame shares the group pivot. This isolates inherited
        // content rotation from the separate element-box transformation issue.
        value.common.frame.x = Um(0);
        value.common.frame.y = Um(0);
        vec![Element::Group(GroupElement {
            common: ElementCommon {
                rotation: group,
                ..common("group", 20_000, 20_000, 40_000, height)
            },
            children: vec![b],
        })]
    };
    let m = label_media(100, 100);
    let mut d = doc("barcode rotation", &m, elements);
    d.orientation = orientation;
    let mut target = device(media(100, 100, 203), 203);
    target.feed_rotation = feed;
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer
        .layout(&d, &MemAssets::default(), &target, NOW)
        .expect("layout");
    assert!(layout.warnings.is_empty(), "{:?}", layout.warnings);
    let frame = layout
        .element_boxes
        .iter()
        .find(|(id, _)| id == "rotation")
        .unwrap()
        .1;
    let (w, h, stride, data) = render_page(&renderer, &layout);
    (Page { w, h, stride, data }, frame)
}

#[test]
fn barcode_text_and_bars_rotate_as_one_composite() {
    for hr in [
        HumanReadable::Above,
        HumanReadable::Below,
        HumanReadable::None,
    ] {
        let (base, frame) =
            render_rotated_barcode(hr, Rotation::R0, Rotation::R0, Rotation::R0, Rotation::R0);
        let cx = i64::from(frame.x + frame.w / 2);
        let cy = i64::from(frame.y + frame.h / 2);
        if hr != HumanReadable::None {
            let text_y = if hr == HumanReadable::Above {
                frame.y
            } else {
                frame.y + frame.h - frame.h / 5
            };
            assert!(
                (text_y..text_y + frame.h / 5)
                    .any(|y| (frame.x..frame.x + frame.w).any(|x| base.dot(x, y))),
                "fixture must contain HR ink"
            );
        }
        for (turns, rotation) in [
            (0, Rotation::R0),
            (1, Rotation::R90),
            (2, Rotation::R180),
            (3, Rotation::R270),
        ] {
            let (actual, _) =
                render_rotated_barcode(hr, rotation, Rotation::R0, Rotation::R0, Rotation::R0);
            assert!(
                rotate_ink(&actual, 0, 0, 0) == rotate_ink(&base, turns, cx, cy),
                "composite ink differs for {hr:?}, {rotation:?}"
            );
        }
    }
}

#[test]
fn barcode_text_inherits_group_and_final_page_rotations() {
    let (base, frame) = render_rotated_barcode(
        HumanReadable::Below,
        Rotation::R0,
        Rotation::R0,
        Rotation::R0,
        Rotation::R0,
    );
    let pivot = (
        i64::from(frame.x + frame.w / 2),
        i64::from(frame.y + frame.h / 2),
    );
    // A square group frame preserves its dimensions under quarter turns. This
    // checks inherited content rotation separately from non-square group-frame
    // axis handling, which has its own geometry tests.
    let (group_base, group_frame) = render_barcode_with_height(
        HumanReadable::Below,
        Rotation::R0,
        Rotation::R0,
        Rotation::R0,
        Rotation::R0,
        40_000,
    );
    for (turns, rotation) in [(1, Rotation::R90), (2, Rotation::R180), (3, Rotation::R270)] {
        let (inherited, _) = render_barcode_with_height(
            HumanReadable::Below,
            Rotation::R0,
            rotation,
            Rotation::R0,
            Rotation::R0,
            40_000,
        );
        let expected = rotate_ink(
            &group_base,
            turns,
            i64::from(group_frame.x + group_frame.w / 2),
            i64::from(group_frame.y + group_frame.h / 2),
        );
        assert!(
            rotate_ink(&inherited, 0, 0, 0) == expected,
            "group differs for {rotation:?}"
        );
    }
    // Element90 + document90 + feed180 = a frame rotation followed by a
    // page270. Compute each pixel transform independently of layout helpers.
    let frame_ink = rotate_ink(&base, 1, pivot.0, pivot.1);
    let expected = frame_ink
        .into_iter()
        .map(|(x, y)| (y, i64::from(base.w) - x - 1))
        .collect::<std::collections::BTreeSet<_>>();
    let (actual, _) = render_rotated_barcode(
        HumanReadable::Below,
        Rotation::R90,
        Rotation::R0,
        Rotation::R90,
        Rotation::R180,
    );
    assert!(
        rotate_ink(&actual, 0, 0, 0) == expected,
        "document/feed composition differs"
    );
}
