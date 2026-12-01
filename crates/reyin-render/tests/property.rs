//! Property test: an element placed fully inside the safe area never draws black
//! dots outside its frame (masks exactly; stroked shapes within their stroke halo,
//! because strokes are centred on the path — see the crate spec).

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

mod common;

use proptest::prelude::*;
use reyin_model::geometry::{Rect, Rotation};
use reyin_model::label::*;
use reyin_model::units::Um;
use reyin_render::NoAssets;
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

#[derive(Debug, Clone, Copy)]
enum Kind {
    Barcode,
    Qr,
    ClipText,
    FilledRect,
    FilledEllipse,
    InvertedText,
}

fn arbitrary_element() -> impl Strategy<Value = (Kind, i32, i32, i32, i32)> {
    // Safe area of the 50x30 mm fixture: 2 mm margins → 6..=44 mm × 6..=24 mm,
    // sizes 4..=30 mm, leaving room for the symbol inside the frame.
    (
        0..6u8,
        6000..=20_000i32,
        6000..=9000i32,
        4000..=24_000i32,
        4000..=9000i32,
    )
        .prop_map(|(kind, x, y, w, h)| {
            let kind = match kind {
                0 => Kind::Barcode,
                1 => Kind::Qr,
                2 => Kind::ClipText,
                3 => Kind::FilledRect,
                4 => Kind::FilledEllipse,
                _ => Kind::InvertedText,
            };
            (kind, x, y, w, h)
        })
}

fn element(kind: Kind, x: i32, y: i32, w: i32, h: i32) -> Element {
    match kind {
        Kind::Barcode => Element::Barcode(BarcodeElement {
            common: common("p", x, y, w, h),
            symbology: Symbology1d::Code128,
            data: "PROP-1".into(),
            module_um: Um(250),
            height_um: Um(h - 1000),
            human_readable: HumanReadable::None,
            check_digit: false,
            gs1: false,
        }),
        Kind::Qr => Element::Qr(QrElement {
            common: common("p", x, y, w, h),
            payload: serde_json::json!({"format": "text", "text": "prop"}),
            ecc: Ecc::M,
            min_module_um: Um(500),
            version: None,
            logo: None,
        }),
        Kind::ClipText => Element::Text(TextElement {
            common: common("p", x, y, w, h),
            text: "A text run that would overflow without clipping".into(),
            font: None,
            size_pt: 12.0,
            weight: 400,
            italic: false,
            underline: false,
            strikethrough: false,
            align: HAlign::Left,
            valign: VAlign::Top,
            line_spacing: 1.0,
            fit: TextFit::Clip,
            invert: false,
            runs: Vec::new(),
        }),
        Kind::FilledRect => Element::Rect(RectElement {
            common: common("p", x, y, w, h),
            stroke_um: Um(300),
            fill: Fill::Black,
            corner_radius_um: Um(0),
        }),
        Kind::FilledEllipse => Element::Ellipse(EllipseElement {
            common: common("p", x, y, w, h),
            stroke_um: Um(300),
            fill: Fill::Black,
        }),
        Kind::InvertedText => Element::Text(TextElement {
            common: common("p", x, y, w, h),
            text: "inv".into(),
            font: None,
            size_pt: 10.0,
            weight: 400,
            italic: false,
            underline: false,
            strikethrough: false,
            align: HAlign::Left,
            valign: VAlign::Top,
            line_spacing: 1.0,
            fit: TextFit::None,
            invert: true,
            runs: Vec::new(),
        }),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn contained_elements_stay_in_frame(
        (kind, x, y, w, h) in arbitrary_element(),
    ) {
        let m = label_media(50, 30);
        let d = doc("prop", &m, vec![element(kind, x, y, w, h)]);
        let renderer = Renderer::new(FontSet::bundled());
        let device = device(media(50, 30, 203), 203);
        let layout = match renderer.layout(&d, &NoAssets, &device, NOW) {
            Ok(l) => l,
            // Barcodes/QR that cannot fit their frame are a layout error, not an
            // out-of-frame draw; skip those cases.
            Err(
                reyin_render::RenderError::InvalidDocument(m)
                | reyin_render::RenderError::QrDoesNotFit(m),
            ) => {
                return Err(proptest::test_runner::TestCaseError::reject(format!(
                    "does not fit frame: {m}"
                )));
            }
            Err(e) => return Err(proptest::test_runner::TestCaseError::fail(e.to_string())),
        };
        prop_assert!(layout.warnings.is_empty(), "{:?}", layout.warnings);
        let (pw, ph, stride, data) = render_page(&renderer, &layout);
        let page = Page { w: pw, h: ph, stride, data };
        // Mask elements are exact; stroked shapes get their stroke halo.
        let halo = match kind {
            Kind::FilledRect | Kind::FilledEllipse => 1, // stroke 300 µm ≈ 2 dots, centred
            _ => 0,
        };
        // Same conversion the renderer uses (Um::to_dots rounds half away).
        let (fx, fy) = (Um(x).to_dots(203).0, Um(y).to_dots(203).0);
        let (fw, fh) = (Um(w).to_dots(203).0, Um(h).to_dots(203).0);
        for py in 0..page.h {
            for px in 0..page.w {
                if !page.dot(px, py) {
                    continue;
                }
                let in_x = px + halo >= fx && px <= fx + fw + halo;
                let in_y = py + halo >= fy && py <= fy + fh + halo;
                prop_assert!(
                    in_x && in_y,
                    "{kind:?} drew at ({px},{py}) outside frame ({fx},{fy},{fw},{fh})"
                );
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Styled runs are untrusted input: whatever the runs say (out of range,
    /// overlapping, unsorted, empty, a bad weight, far too many), laying the text
    /// out and rendering it returns a page or an error and never panics.
    #[test]
    fn arbitrary_text_runs_never_panic(
        body in prop::sample::select(vec![
            "",
            "a",
            "Plain ASCII text that wraps over lines",
            "Olá, ação — Ελληνικά 中文 العربية",
            "e\u{301}🇧🇷👨‍👩‍👧 zero\u{200d}width",
            "Line one\nline two\r\n\nlast\n",
        ]),
        runs in prop::collection::vec(
            (
                prop_oneof![0..40u32, any::<u32>()],
                prop_oneof![0..12u32, any::<u32>()],
                prop::option::of(prop_oneof![
                    Just(400u16), Just(700), Just(0), Just(1), Just(1000), Just(1001), any::<u16>()
                ]),
                prop::option::of(any::<bool>()),
                prop::option::of(any::<bool>()),
                prop::option::of(any::<bool>()),
            ),
            0..8,
        ),
        // 0: the runs as generated; 1: tidied into valid runs; 2: over the limit.
        shape in 0..3u8,
        fit in prop::sample::select(vec![
            TextFit::None, TextFit::Wrap, TextFit::Shrink, TextFit::Clip,
        ]),
        align in prop::sample::select(vec![
            HAlign::Left, HAlign::Center, HAlign::Right, HAlign::Justify,
        ]),
        invert in any::<bool>(),
        underline in any::<bool>(),
        schema_version in prop::sample::select(vec![3u16, 4]),
    ) {
        let mut runs: Vec<TextRun> = runs
            .into_iter()
            .map(|(start, len, weight, italic, underline, strikethrough)| TextRun {
                start,
                len,
                weight,
                italic,
                underline,
                strikethrough,
            })
            .collect();
        let chars = body.chars().count() as u32;
        if shape == 1 {
            // Sorted, inside the text, with a weight a text may carry and at least
            // one override: runs the renderer must draw, not refuse.
            runs.sort_by_key(|run| run.start % chars.max(1));
            let mut cursor = 0u32;
            runs.retain_mut(|run| {
                run.start = (run.start % chars.max(1)).max(cursor);
                run.len = run.len.clamp(1, 6).min(chars.saturating_sub(run.start));
                run.weight = run.weight.map(|w| if (1..=1000).contains(&w) { w } else { 700 });
                if run.weight.is_none()
                    && run.italic.is_none()
                    && run.underline.is_none()
                    && run.strikethrough.is_none()
                {
                    run.italic = Some(true);
                }
                cursor = run.start.saturating_add(run.len);
                run.len > 0
            });
        }
        if shape == 2 {
            let extra = runs.first().cloned().unwrap_or(TextRun {
                start: 0,
                len: 1,
                weight: Some(700),
                italic: None,
                underline: None,
                strikethrough: None,
            });
            runs.resize(MAX_TEXT_RUNS + 1, extra);
        }
        let drawable = shape == 1;
        let run_count = runs.len();
        let m = label_media(50, 30);
        let mut d = doc(
            "runs",
            &m,
            vec![Element::Text(TextElement {
                common: common("p", 6000, 6000, 30_000, 12_000),
                text: body.into(),
                font: None,
                size_pt: 10.0,
                weight: 400,
                italic: false,
                underline,
                strikethrough: false,
                align,
                valign: VAlign::Middle,
                line_spacing: 1.0,
                fit,
                invert,
                runs,
            })],
        );
        d.schema_version = if drawable { 4 } else { schema_version };
        let renderer = Renderer::new(FontSet::bundled());
        let device = device(media(50, 30, 203), 203);
        match renderer.layout(&d, &NoAssets, &device, NOW) {
            Ok(layout) => {
                let (pw, ph, _, data) = render_page(&renderer, &layout);
                prop_assert!(pw > 0 && ph > 0 && !data.is_empty());
            }
            Err(reyin_render::RenderError::InvalidDocument(reason)) => {
                prop_assert!(!drawable, "{run_count} valid runs were refused: {reason}");
            }
            Err(e) => return Err(proptest::test_runner::TestCaseError::fail(e.to_string())),
        }
    }
}
