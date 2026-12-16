//! Real-size preview maths: the label at true millimetres, an mm
//! ruler, a margin guard and the QR module readout.
//!
//! Everything here is pure. The screen is *assumed* to be 96 dpi, the CSS
//! reference, so the size is approximate and always labelled that way. The
//! whole shell is zoomed by the interface scale, so a length in the zoomed
//! shell is divided by that scale to land on true millimetres again.

use reyin_model::label::{Element, LabelDocument, QR_MIN_MODULE_UM};
use reyin_model::units::{Dots, Dpi, Um};

/// The screen resolution the real-size view assumes (CSS reference pixels).
pub(crate) const SCREEN_DPI: f64 = 96.0;
/// The largest label length drawn at real size (mm); longer labels scroll.
pub(crate) const MAX_REAL_MM: f64 = 400.0;

/// CSS pixels, inside the zoomed shell, for one true millimetre.
pub(crate) fn px_per_mm(scale_percent: u32) -> f64 {
    let zoom = f64::from(scale_percent.max(1)) / 100.0;
    SCREEN_DPI / 25.4 / zoom
}

/// CSS pixels, inside the zoomed shell, for `mm` true millimetres.
pub(crate) fn mm_to_px(mm: f64, scale_percent: u32) -> f64 {
    mm * px_per_mm(scale_percent)
}

/// The sentence that marks the real-size view as approximate.
///
/// A phone or tablet has no "96 dpi screen" or interface scale to talk about, so the mobile app
/// says only that the size is approximate (MO-5L).
pub(crate) fn approx_note(scale_percent: u32) -> String {
    if cfg!(kind_mobile) {
        return "Real size is approximate: this screen is not measured. Hold a printed test label against the ruler to confirm.".to_string();
    }
    format!(
        "Real size is approximate. It assumes a {SCREEN_DPI:.0} dpi screen at {scale_percent}% interface scale. Hold a printed test label against the ruler to confirm."
    )
}

/// One ruler tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Tick {
    /// Position from the left edge, in whole millimetres.
    pub(crate) mm: u32,
    /// A numbered tick (every 10 mm; every 5 mm on labels under 40 mm).
    pub(crate) major: bool,
}

/// The ticks for a ruler `length_mm` long: one per millimetre, numbered every
/// 10 mm (every 5 mm on a short label).
pub(crate) fn ruler_ticks(length_mm: f64) -> Vec<Tick> {
    let length = length_mm.clamp(0.0, MAX_REAL_MM).floor() as u32;
    let step = if length_mm < 40.0 { 5 } else { 10 };
    (0..=length)
        .map(|mm| Tick {
            mm,
            major: mm % step == 0,
        })
        .collect()
}

/// The margin guard on each side, in millimetres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Guard {
    pub(crate) top: f64,
    pub(crate) right: f64,
    pub(crate) bottom: f64,
    pub(crate) left: f64,
}

/// The label's own safe area, or a 3 mm guard when it sets none (see [`crate::safe_area`]).
pub(crate) fn guard_of(doc: &LabelDocument) -> Guard {
    let [top, right, bottom, left] =
        crate::safe_area::margins_um(doc).map(|v| f64::from(v) / 1000.0);
    Guard {
        top,
        right,
        bottom,
        left,
    }
}

/// The size of the safe margin in words: `"3 mm"`, or just `"safe"` when the sides differ.
pub(crate) fn margin_text(guard: Guard) -> String {
    if guard.top == guard.right && guard.right == guard.bottom && guard.bottom == guard.left {
        format!("{} mm", fmt_mm(guard.top))
    } else {
        "safe".to_string()
    }
}

/// The text under the ruler that names the guard.
pub(crate) fn guard_note(guard: Guard) -> String {
    let same =
        guard.top == guard.right && guard.right == guard.bottom && guard.bottom == guard.left;
    if same {
        format!(
            "Dashed line: {} mm safe margin \u{2014} keep content inside it.",
            fmt_mm(guard.top)
        )
    } else {
        format!(
            "Dashed line: safe margin, keep content inside it (top {}, right {}, bottom {}, left {} mm).",
            fmt_mm(guard.top),
            fmt_mm(guard.right),
            fmt_mm(guard.bottom),
            fmt_mm(guard.left)
        )
    }
}

/// A length in millimetres without trailing zeros.
pub(crate) fn fmt_mm(mm: f64) -> String {
    let text = format!("{mm:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The pixel size of a PNG, read from its header.
pub(crate) fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(png[20..24].try_into().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

/// The size to draw (width, length in mm). The drawn image is the truth: a
/// label printed rotated is drawn length by width, so the sides swap when the
/// image's orientation differs from the media's, and the length follows the
/// image's proportions (continuous stock has no stock length at all). A die-cut label keeps
/// its stock length when the image agrees with it to within one dot: the raster is a whole
/// number of dots, so 80 mm at 203 dpi is 639 dots and would read as 79.88 mm.
pub(crate) fn true_size_mm(width_um: i32, length_um: i32, image: Option<(u32, u32)>) -> (f64, f64) {
    let mut width = f64::from(width_um) / 1000.0;
    let mut length = f64::from(length_um) / 1000.0;
    let Some((iw, ih)) = image.filter(|(w, h)| *w > 0 && *h > 0) else {
        return (width, if length > 0.0 { length } else { width });
    };
    if length > 0.0 && (iw > ih) != (width > length) && iw != ih && width != length {
        std::mem::swap(&mut width, &mut length);
    }
    let drawn = width * f64::from(ih) / f64::from(iw);
    let one_dot = width / f64::from(iw);
    if length > 0.0 && (drawn - length).abs() <= one_dot {
        return (width, length);
    }
    (width, drawn)
}

/// The CSS `image-rendering` for the label image drawn `css_width` pixels wide.
///
/// Nearest-neighbour (`pixelated`) is right only while every printer dot gets at least one
/// pixel. At real size a 203 or 300 dpi raster is drawn at about 96 dpi, so it is shrunk by two
/// or three, and nearest-neighbour then keeps one dot row in two or three and drops the rest:
/// a thin text stroke can vanish. Shrinking uses the smooth filter, which averages every row.
pub(crate) fn image_rendering(image_width_px: u32, css_width: f64) -> &'static str {
    if f64::from(image_width_px) <= css_width {
        "pixelated"
    } else {
        "auto"
    }
}

/// What the QR module readout says about one symbol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModuleReadout {
    /// The element it is about.
    pub(crate) element: String,
    /// The drawn module in whole printer dots, or None when it does not fit.
    pub(crate) module_dots: Option<u32>,
    /// The drawn module in micrometres at the printer's resolution.
    pub(crate) module_um: Option<i32>,
}

impl ModuleReadout {
    /// Whether the drawn module meets the policy minimum.
    pub(crate) fn meets(&self) -> bool {
        self.module_um.is_some_and(|um| um >= QR_MIN_MODULE_UM)
    }

    /// The module size and the minimum, in millimetres.
    pub(crate) fn sentence(&self) -> String {
        let floor = format!("{:.2}", f64::from(QR_MIN_MODULE_UM) / 1000.0);
        match self.module_um {
            None => format!(
                "QR does not fit at the {floor} mm minimum. Enlarge it or shorten the data."
            ),
            Some(um) => {
                let mm = format!("{:.2}", f64::from(um) / 1000.0);
                if self.meets() {
                    format!("QR module {mm} mm; the minimum is {floor} mm, so it meets it.")
                } else {
                    format!("QR module {mm} mm; the minimum is {floor} mm. Phones may not read it.")
                }
            }
        }
    }
}

#[cfg(test)]
/// One whole-dot module as micrometres at `dpi` (rounded).
pub(crate) fn module_um_of(module_dots: u32, dpi: u16) -> i32 {
    if dpi == 0 {
        return 0;
    }
    (f64::from(module_dots) * 25_400.0 / f64::from(dpi)).round() as i32
}

#[cfg(test)]
/// The readout for a module of `module_dots` printer dots at `dpi`.
pub(crate) fn readout_of_dots(element: &str, module_dots: u32, dpi: u16) -> ModuleReadout {
    ModuleReadout {
        element: element.to_string(),
        module_dots: Some(module_dots),
        module_um: Some(module_um_of(module_dots, dpi)),
    }
}

/// The module readout for every visible QR code of a resolved label, using the
/// same fit the renderer uses so the number is what will be drawn.
pub(crate) fn qr_readouts(doc: &LabelDocument, dpi: Dpi) -> Vec<ModuleReadout> {
    let mut out = Vec::new();
    collect(&doc.elements, dpi, &mut out);
    out
}

fn collect(elements: &[Element], dpi: Dpi, out: &mut Vec<ModuleReadout>) {
    for element in elements {
        match element {
            Element::Qr(q) if !q.common.hidden => out.push(readout_of_qr(q, dpi)),
            Element::Group(g) if !g.common.hidden => collect(&g.children, dpi, out),
            _ => {}
        }
    }
}

fn readout_of_qr(q: &reyin_model::label::QrElement, dpi: Dpi) -> ModuleReadout {
    let none = || ModuleReadout {
        element: q.common.id.clone(),
        module_dots: None,
        module_um: None,
    };
    let Ok(payload) = serde_json::from_value::<reyin_qr::Payload>(q.payload.clone()) else {
        return none();
    };
    let data = payload.serialize_bytes();
    let encoded = reyin_qr::EncodedPayload {
        eci_utf8: !data.is_ascii(),
        data,
    };
    let to_dots = |um: Um, per_inch: u16| -> u32 {
        (f64::from(um.0.max(0)) * f64::from(per_inch) / 25_400.0).round() as u32
    };
    let area = (
        Dots(to_dots(q.common.frame.w, dpi.x)),
        Dots(to_dots(q.common.frame.h, dpi.y)),
    );
    let mut request = reyin_qr::FitRequest::new(encoded, area, dpi);
    let ecc = match q.ecc {
        reyin_model::label::Ecc::L => reyin_qr::Ecc::L,
        reyin_model::label::Ecc::M => reyin_qr::Ecc::M,
        reyin_model::label::Ecc::Q => reyin_qr::Ecc::Q,
        reyin_model::label::Ecc::H => reyin_qr::Ecc::H,
    };
    request.ecc_min = ecc;
    request.min_module = Um(q.min_module_um.0.max(QR_MIN_MODULE_UM));
    request.version = q.version;
    request.structured = Some(payload);
    match reyin_qr::fit(&request) {
        reyin_qr::FitResult::Fits {
            module_dots,
            module_um,
            ..
        } => ModuleReadout {
            element: q.common.id.clone(),
            module_dots: Some(module_dots),
            module_um: Some(module_um.0),
        },
        _ => none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_millimetre_is_96_over_25_4_pixels_at_100_percent() {
        assert!((px_per_mm(100) - 3.779_527_559).abs() < 1e-6);
        // 50 mm is 188.98 px.
        assert!((mm_to_px(50.0, 100) - 188.976_377_95).abs() < 1e-5);
    }

    #[test]
    fn the_interface_scale_zoom_is_taken_out_again() {
        // The shell is zoomed by the scale, so the length in it shrinks by it and
        // the zoomed result is the same true size at every scale.
        for scale in [80_u32, 90, 100, 110, 125, 150] {
            let zoomed = mm_to_px(50.0, scale) * f64::from(scale) / 100.0;
            assert!((zoomed - mm_to_px(50.0, 100)).abs() < 1e-9, "{scale}");
        }
        assert!(px_per_mm(150) < px_per_mm(100));
    }

    #[test]
    fn a_zero_scale_does_not_divide_by_zero() {
        assert!(px_per_mm(0).is_finite());
    }

    #[cfg(not(kind_mobile))]
    #[test]
    fn the_note_calls_real_size_approximate() {
        let note = approx_note(110);
        assert!(note.contains("approximate"));
        assert!(note.contains("96 dpi"));
        assert!(note.contains("110%"));
    }

    /// MO-5L: the mobile app names no dpi or interface scale, and still says "approximate".
    #[cfg(kind_mobile)]
    #[test]
    fn the_mobile_note_names_no_dpi() {
        let note = approx_note(110);
        assert!(note.contains("approximate") && note.contains("test label"));
        assert!(!note.contains("dpi") && !note.contains('%'), "{note}");
    }

    #[test]
    fn ruler_ticks_run_every_millimetre_and_number_every_ten() {
        let ticks = ruler_ticks(50.0);
        assert_eq!(ticks.len(), 51);
        let majors: Vec<u32> = ticks.iter().filter(|t| t.major).map(|t| t.mm).collect();
        assert_eq!(majors, vec![0, 10, 20, 30, 40, 50]);
    }

    #[test]
    fn a_short_label_numbers_every_five_millimetres() {
        let majors: Vec<u32> = ruler_ticks(25.0)
            .iter()
            .filter(|t| t.major)
            .map(|t| t.mm)
            .collect();
        assert_eq!(majors, vec![0, 5, 10, 15, 20, 25]);
    }

    #[test]
    fn the_ruler_is_capped() {
        assert_eq!(ruler_ticks(10_000.0).len() as f64, MAX_REAL_MM + 1.0);
        assert_eq!(ruler_ticks(-3.0).len(), 1);
    }

    #[test]
    fn the_guard_uses_the_label_margins_or_three_millimetres() {
        let mut doc = crate::test_label_document(50_000, 30_000);
        doc.margins = reyin_model::geometry::Margins {
            top: Um(0),
            right: Um(0),
            bottom: Um(0),
            left: Um(0),
        };
        assert_eq!(guard_of(&doc).left, 3.0);
        assert_eq!(
            guard_note(guard_of(&doc)),
            "Dashed line: 3 mm safe margin \u{2014} keep content inside it."
        );
        doc.margins.left = Um(2_500);
        let g = guard_of(&doc);
        assert_eq!((g.left, g.top), (2.5, 0.0));
        assert!(guard_note(g).contains("left 2.5"));
    }

    #[test]
    fn the_png_header_gives_the_pixel_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&406_u32.to_be_bytes());
        png.extend_from_slice(&240_u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((406, 240)));
        assert_eq!(png_size(b"not a png"), None);
    }

    #[test]
    fn the_drawn_image_decides_the_true_size() {
        // Stock size, no image: as set; continuous without image: square.
        assert_eq!(true_size_mm(50_000, 30_000, None), (50.0, 30.0));
        assert_eq!(true_size_mm(50_000, 0, None), (50.0, 50.0));
        // Continuous: the image's proportions give the length.
        assert_eq!(true_size_mm(50_000, 0, Some((400, 200))), (50.0, 25.0));
        // Rotated print: the image is taller than wide, so the sides swap.
        assert_eq!(true_size_mm(50_000, 30_000, Some((240, 400))), (30.0, 50.0));
        // Same orientation: unchanged.
        assert_eq!(true_size_mm(50_000, 30_000, Some((400, 240))), (50.0, 30.0));
        // Whole dots: 50 x 80 mm at 203 dpi is 400 x 639 dots (79.875 mm), but the caption and
        // the drawn box keep the stock's 80 mm.
        assert_eq!(true_size_mm(50_000, 80_000, Some((400, 639))), (50.0, 80.0));
        assert_eq!(true_size_mm(50_000, 30_000, Some((400, 240))), (50.0, 30.0));
        // An image that really differs from the stock (more than a dot) is still believed.
        assert_eq!(true_size_mm(50_000, 80_000, Some((400, 600))), (50.0, 75.0));
    }

    #[test]
    fn module_dots_become_micrometres_at_203_dpi() {
        // 4 dots at 203 dpi are 500 um: the 0.40 mm minimum rounds up to 4 dots.
        assert_eq!(module_um_of(4, 203), 500);
        assert_eq!(module_um_of(3, 203), 375);
        assert_eq!(module_um_of(5, 0), 0);
    }

    #[test]
    fn module_dots_become_micrometres_at_300_dpi() {
        assert_eq!(module_um_of(5, 300), 423);
        assert_eq!(module_um_of(4, 300), 339);
        assert_eq!(module_um_of(6, 300), 508);
    }

    #[test]
    fn the_readout_states_the_module_against_the_minimum_at_203_dpi() {
        let ok = readout_of_dots("qr", 4, 203);
        assert!(ok.meets());
        assert_eq!(
            ok.sentence(),
            "QR module 0.50 mm; the minimum is 0.40 mm, so it meets it."
        );
        let small = readout_of_dots("qr", 3, 203);
        assert!(!small.meets());
        assert_eq!(
            small.sentence(),
            "QR module 0.38 mm; the minimum is 0.40 mm. Phones may not read it."
        );
    }

    #[test]
    fn the_readout_states_the_module_against_the_minimum_at_300_dpi() {
        let ok = readout_of_dots("qr", 5, 300);
        assert!(ok.meets());
        assert!(ok.sentence().starts_with("QR module 0.42 mm"));
        let small = readout_of_dots("qr", 4, 300);
        assert!(!small.meets());
        assert!(small.sentence().contains("0.34 mm"));
    }

    #[test]
    fn a_symbol_that_does_not_fit_says_so() {
        let none = ModuleReadout {
            element: "qr".into(),
            module_dots: None,
            module_um: None,
        };
        assert!(!none.meets());
        assert!(none.sentence().contains("does not fit"));
    }

    fn doc_with_qr(dpi: u16) -> LabelDocument {
        let mut ed = reyin_editor_core::Editor::new(crate::test_label_document(50_000, 50_000));
        crate::palette::add(&mut ed, crate::palette::Kind::Qr).expect("add a QR");
        let mut doc = crate::resolve_at(&ed, Some(dpi)).expect("resolves");
        doc.media.dpi = reyin_model::media::DpiChoice::Fixed(Dpi::square(dpi));
        doc
    }

    #[test]
    fn a_real_qr_code_meets_the_minimum_at_203_and_300_dpi() {
        for dpi in [203_u16, 300] {
            let doc = doc_with_qr(dpi);
            let readouts = qr_readouts(&doc, Dpi::square(dpi));
            assert_eq!(readouts.len(), 1, "{dpi}");
            let r = &readouts[0];
            assert!(r.meets(), "{dpi}: {r:?}");
            // Whole dots at this resolution: the micrometres match the dots.
            assert_eq!(
                r.module_um,
                Some(module_um_of(r.module_dots.expect("fits"), dpi))
            );
        }
    }

    #[test]
    fn a_hidden_qr_code_has_no_readout() {
        let mut doc = doc_with_qr(203);
        for e in &mut doc.elements {
            if let Element::Qr(q) = e {
                q.common.hidden = true;
            }
        }
        assert!(qr_readouts(&doc, Dpi::square(203)).is_empty());
    }
}
