//! Layout semantics: warnings, auto length, multi-up, orientation/feed rotation,
//! hostile geometry (fail-closed), raw passthrough, groups, tables, and the
//! containment property (validate geometry before any write).

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

mod common;

use reyin_model::document::Language;
use reyin_model::geometry::{DotRect, Rect, Rotation};
use reyin_model::label::*;
use reyin_model::units::Um;
use reyin_render::{FontSet, LayoutWarning, NoAssets, RenderError, Renderer};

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

fn text_el(id: &str, x: i32, y: i32, w: i32, h: i32, body: &str) -> Element {
    Element::Text(TextElement {
        common: common(id, x, y, w, h),
        text: body.into(),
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
        invert: false,
        runs: Vec::new(),
    })
}

fn layout_of(
    d: &LabelDocument,
    device: &reyin_render::DeviceTarget,
) -> Result<reyin_render::Layout, RenderError> {
    Renderer::new(FontSet::bundled()).layout(d, &NoAssets, device, NOW)
}

fn warnings_of(layout: &reyin_render::Layout) -> Vec<LayoutWarning> {
    layout.warnings.clone()
}

#[test]
fn zero_dpi_is_rejected() {
    let m = label_media(50, 30);
    let d = doc("t", &m, vec![text_el("t", 3000, 3000, 20_000, 5000, "x")]);
    let mut device = device(media(50, 30, 203), 203);
    device.dpi.x = 0;
    let err = layout_of(&d, &device).unwrap_err();
    assert!(matches!(err, RenderError::InvalidDocument(_)), "{err:?}");
}

#[test]
fn zero_head_is_rejected() {
    let m = label_media(50, 30);
    let d = doc("t", &m, vec![text_el("t", 3000, 3000, 20_000, 5000, "x")]);
    let mut device = device(media(50, 30, 203), 203);
    device.head_width.0 = 0;
    assert!(layout_of(&d, &device).is_err());
}

#[test]
fn outside_safe_area_and_head_warn() {
    let m = label_media(50, 30);
    // Left of the left safe margin, and wider than the head.
    let d = doc("t", &m, vec![text_el("left", 500, 3000, 10_000, 5000, "a")]);
    let device = device(media(50, 30, 203), 203);
    let layout = layout_of(&d, &device).unwrap();
    assert!(
        warnings_of(&layout).contains(&LayoutWarning::OutsideSafeArea {
            element: "left".into()
        })
    );

    // Exactly at the safe margin: no warning.
    let d2 = doc("t", &m, vec![text_el("ok", 2000, 2000, 10_000, 5000, "a")]);
    let layout2 = layout_of(&d2, &device).unwrap();
    assert!(warnings_of(&layout2).is_empty(), "{:?}", layout2.warnings);
}

#[test]
fn missing_glyphs_warn() {
    let m = label_media(50, 30);
    let d = doc(
        "t",
        &m,
        vec![text_el("tofu", 3000, 3000, 20_000, 10_000, "\u{10FFFD}")],
    );
    let layout = layout_of(&d, &device(media(50, 30, 203), 203)).unwrap();
    assert!(
        layout.warnings.iter().any(|warning| matches!(
            warning,
            LayoutWarning::MissingGlyph { element } if element == "tofu"
        )),
        "{:?}",
        layout.warnings
    );
}

#[test]
fn missing_glyph_signal_does_not_fire_for_covered_text() {
    let m = label_media(50, 30);
    for (id, text) in [
        ("spaces", "hello world"),
        ("arabic", "مرحبا بالعالم"),
        ("cjk", "你好世界"),
        ("empty", ""),
    ] {
        let d = doc("t", &m, vec![text_el(id, 3000, 3000, 40_000, 10_000, text)]);
        let layout = layout_of(&d, &device(media(50, 30, 203), 203)).unwrap();
        assert!(
            !layout
                .warnings
                .iter()
                .any(|warning| matches!(warning, LayoutWarning::MissingGlyph { .. })),
            "{id}: {:?}",
            layout.warnings
        );
    }
    // Shrink must not invent a missing-glyph warning either.
    let mut el = text_el("shrunk", 3000, 3000, 4000, 2000, "hello");
    if let Element::Text(text) = &mut el {
        text.fit = TextFit::Shrink;
    }
    let d = doc("t", &m, vec![el]);
    let layout = layout_of(&d, &device(media(50, 30, 203), 203)).unwrap();
    assert!(
        !layout
            .warnings
            .iter()
            .any(|warning| matches!(warning, LayoutWarning::MissingGlyph { .. }))
    );
}

#[test]
fn table_cell_missing_glyph_warns() {
    let m = label_media(50, 30);
    let d = doc(
        "t",
        &m,
        vec![Element::Table(TableElement {
            common: common("tbl", 3000, 3000, 40_000, 10_000),
            columns: vec![Um(40_000)],
            rows: vec![vec![TableCell {
                text: "\u{10FFFD}".into(),
                style: TextStyle::default(),
                valign: VAlign::Top,
                fit: TextFit::None,
                invert: false,
            }]],
            borders: false,
        })],
    );
    let layout = layout_of(&d, &device(media(50, 30, 203), 203)).unwrap();
    assert!(
        layout.warnings.iter().any(|warning| matches!(
            warning,
            LayoutWarning::MissingGlyph { element } if element == "tbl"
        )),
        "{:?}",
        layout.warnings
    );
}

#[test]
fn bottom_edge_elements_warn_on_fixed_media() {
    let m = label_media(50, 30);
    let d = doc(
        "t",
        &m,
        vec![text_el("low", 3000, 35_000, 20_000, 5000, "low")],
    );
    let layout = layout_of(&d, &device(media(50, 30, 203), 203)).unwrap();
    // The label is 30 mm long; the element starts at y=35 mm and would be cut off.
    assert!(
        layout.warnings.iter().any(|warning| matches!(
            warning,
            LayoutWarning::OutsideSafeArea { element } if element == "low"
        )),
        "{:?}",
        layout.warnings
    );
}

#[test]
fn auto_length_absorbs_the_bottom_edge_without_a_warning() {
    let media = continuous_media(50, 203);
    let m = label_media(50, 200);
    let mut d = doc(
        "t",
        &m,
        vec![text_el("low", 3000, 35_000, 20_000, 5000, "low")],
    );
    d.length_mode = LengthMode::Auto {
        end_margin: Um(5000),
        min: Um(10_000),
        max: Um(150_000),
    };
    let layout = layout_of(&d, &device(media, 203)).unwrap();
    assert!(
        !layout.warnings.iter().any(|warning| matches!(
            warning,
            LayoutWarning::OutsideSafeArea { element } if element == "low"
        )),
        "{:?}",
        layout.warnings
    );
    // 35..40 mm plus a 5 mm end margin = 45 mm at 203 dpi.
    assert_eq!(layout.page.length.0, 360);
}

#[test]
fn auto_length_still_warns_inside_the_bottom_margin() {
    // The page grows to the element's bottom, but with end_margin 0 the element
    // still ends inside the media's 2 mm bottom margin: OutsideSafeArea is the
    // honest warning (nothing is clipped, but the element is outside the safe
    // area). This pins the documented margin rule.
    let media = continuous_media(50, 203);
    let m = label_media(50, 200);
    let mut d = doc(
        "t",
        &m,
        vec![text_el("low", 3000, 35_000, 20_000, 5000, "low")],
    );
    d.length_mode = LengthMode::Auto {
        end_margin: Um(0),
        min: Um(10_000),
        max: Um(150_000),
    };
    let layout = layout_of(&d, &device(media, 203)).unwrap();
    assert!(
        layout.warnings.iter().any(|warning| matches!(
            warning,
            LayoutWarning::OutsideSafeArea { element } if element == "low"
        )),
        "{:?}",
        layout.warnings
    );
}

#[test]
fn text_shrink_warns() {
    let m = label_media(50, 30);
    let mut el = text_el(
        "shrunk",
        3000,
        3000,
        10_000,
        3000,
        "A long line that cannot fit",
    );
    if let Element::Text(t) = &mut el {
        t.fit = TextFit::Shrink;
        t.size_pt = 24.0;
    }
    let d = doc("t", &m, vec![el]);
    let device = device(media(50, 30, 203), 203);
    let layout = layout_of(&d, &device).unwrap();
    assert!(warnings_of(&layout).iter().any(|w| matches!(
        w,
        LayoutWarning::TextShrunk { element, to_pt } if element == "shrunk" && *to_pt < 24.0
    )));
}

#[test]
fn module_rounding_warns_beyond_ten_percent() {
    let m = label_media(50, 30);
    let bc = |module_um: i32| {
        Element::Barcode(BarcodeElement {
            common: common("b", 3000, 3000, 45_000, 10_000),
            symbology: Symbology1d::Code128,
            data: "ABC123".into(),
            module_um: Um(module_um),
            height_um: Um(5000),
            human_readable: HumanReadable::None,
            check_digit: false,
            gs1: false,
        })
    };
    let device = device(media(50, 30, 203), 203);
    // 210 µm at 203 dpi = 1.68 dots → 2 dots: a 19 % change → warning.
    let d = doc("t", &m, vec![bc(210)]);
    let layout = layout_of(&d, &device).unwrap();
    assert!(warnings_of(&layout).iter().any(|w| matches!(
        w,
        LayoutWarning::BarcodeModuleRounded { element, .. } if element == "b"
    )));
    // 250 µm = exactly 2 dots → no rounding → no warning.
    let d = doc("t", &m, vec![bc(250)]);
    let layout = layout_of(&d, &device).unwrap();
    assert!(
        !warnings_of(&layout)
            .iter()
            .any(|w| matches!(w, LayoutWarning::BarcodeModuleRounded { .. }))
    );
}

#[test]
fn quiet_zone_overlap_warns() {
    let m = label_media(50, 30);
    let d = doc(
        "t",
        &m,
        vec![
            Element::Barcode(BarcodeElement {
                common: common("bc", 3000, 3000, 46_000, 12_000),
                symbology: Symbology1d::Code128,
                data: "HELLO".into(),
                module_um: Um(330),
                height_um: Um(8000),
                human_readable: HumanReadable::None,
                check_digit: false,
                gs1: false,
            }),
            text_el("over", 6000, 8000, 30_000, 5000, "overlaps the quiet zone"),
        ],
    );
    let device = device(media(50, 30, 203), 203);
    let layout = layout_of(&d, &device).unwrap();
    assert!(warnings_of(&layout).iter().any(|w| matches!(
        w,
        LayoutWarning::QuietZoneOverlap { element, other }
            if element == "bc" && other == "over"
    )));
}

#[test]
fn auto_length_measures_lowest_element() {
    let media = continuous_media(50, 203);
    let m = label_media(50, 200); // continuous: length filled by auto
    let mut d = doc(
        "t",
        &m,
        vec![text_el("t", 3000, 20_000, 30_000, 10_000, "low")],
    );
    d.length_mode = LengthMode::Auto {
        end_margin: Um(5000),
        min: Um(10_000),
        max: Um(150_000),
    };
    let device = device(media, 203);
    let layout = layout_of(&d, &device).unwrap();
    // lowest = 30 mm + 5 mm margin = 35 mm → 280 dots at 203 dpi.
    assert_eq!(
        layout.page.length.0, 280,
        "measured {:?}",
        layout.page.length
    );
}

#[test]
fn auto_length_clamps_to_min_max() {
    let media = continuous_media(50, 203);
    let m = label_media(50, 200);
    let mut d = doc("t", &m, vec![text_el("t", 3000, 5000, 30_000, 5000, "hi")]);
    let device = device(media, 203);
    d.length_mode = LengthMode::Auto {
        end_margin: Um(1000),
        min: Um(60_000),
        max: Um(150_000),
    };
    let layout = layout_of(&d, &device).unwrap();
    // measured 11 mm clamps up to min 60 mm → 480 dots.
    assert_eq!(layout.page.length.0, 480);

    // A lower element (bottom at 25 mm) exceeds the 20 mm max.
    let mut d2 = d.clone();
    {
        let Element::Text(t) = &mut d2.elements[0] else {
            panic!("not text")
        };
        t.common.frame.y = Um(20_000);
    }
    d2.length_mode = LengthMode::Auto {
        end_margin: Um(1000),
        min: Um(10_000),
        max: Um(20_000),
    };
    let layout = layout_of(&d2, &device).unwrap();
    assert_eq!(layout.page.length.0, 160); // max 20 mm
}

#[test]
fn fixed_length_ignores_elements() {
    let m = label_media(50, 30);
    let d = doc("t", &m, vec![text_el("t", 3000, 3_000, 30_000, 5000, "x")]);
    let device = device(media(50, 30, 203), 203);
    let layout = layout_of(&d, &device).unwrap();
    assert_eq!(layout.page.length.0, 240); // 30 mm at 203 dpi
}

#[test]
fn repeat_grid_renders_side_by_side() {
    let m = label_media(30, 20);
    let mut d = doc(
        "t",
        &m,
        vec![Element::Rect(RectElement {
            common: common("r", 3000, 3000, 10_000, 10_000),
            stroke_um: Um(300),
            fill: Fill::Black,
            corner_radius_um: Um(0),
        })],
    );
    d.repeat = Some(RepeatSpec {
        across: 2,
        column_gap: Um(2000),
    });
    // The stock is one 30 mm cell; the head spans 62 mm.
    let mut device = device(media(30, 20, 203), 203);
    device.head_width.0 = (62f64 * 203f64 / 25.4).round() as u32;
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer.layout(&d, &NoAssets, &device, NOW).unwrap();
    assert_eq!(
        layout.page.width.0,
        ((62f64 * 203f64 / 25.4).round()) as u32
    );
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };
    let (x0, _, x1, _) = page.ink_bbox().expect("ink");
    // The two cells span the full 62 mm grid (both rects drawn).
    assert!(x1 - x0 > 300, "both cells rendered, width {}", x1 - x0);
}

#[test]
fn repeat_grid_wider_than_head_fails() {
    let m = label_media(50, 20);
    let mut d = doc("t", &m, vec![text_el("t", 3000, 3000, 20_000, 5000, "x")]);
    d.repeat = Some(RepeatSpec {
        across: 2,
        column_gap: Um(1000),
    });
    let device = device(media(50, 20, 203), 203); // 2-up needs 101 mm
    let err = layout_of(&d, &device).unwrap_err();
    assert!(matches!(err, RenderError::InvalidDocument(_)), "{err:?}");
}

#[test]
fn layout_merge_fills_cells_with_records() {
    let m = label_media(30, 20);
    let mk = |name: &str| {
        doc(
            name,
            &m,
            vec![Element::Text(TextElement {
                common: common("t", 3000, 3000, 24_000, 8000),
                text: format!("Record {name}"),
                font: None,
                size_pt: 12.0,
                weight: 700,
                italic: false,
                underline: false,
                strikethrough: false,
                align: HAlign::Left,
                valign: VAlign::Top,
                line_spacing: 1.0,
                fit: TextFit::None,
                invert: false,
                runs: Vec::new(),
            })],
        )
    };
    let mut device = device(media(30, 20, 203), 203);
    device.head_width.0 = (62f64 * 203f64 / 25.4).round() as u32;
    let renderer = Renderer::new(FontSet::bundled());
    let mut r0 = mk("0");
    let mut r1 = mk("1");
    r0.repeat = Some(RepeatSpec {
        across: 2,
        column_gap: Um(2000),
    });
    r1.repeat = r0.repeat;
    let docs = vec![r0, r1];
    let layout = renderer
        .layout_merge(&docs, &NoAssets, &device, NOW)
        .expect("merge layout");
    // One box per record (both cells filled).
    assert_eq!(layout.element_boxes.len(), 2);
    // A merge with too many records fails.
    let err = renderer
        .layout_merge(&[mk("0"), mk("1"), mk("2")], &NoAssets, &device, NOW)
        .unwrap_err();
    assert!(matches!(err, RenderError::InvalidDocument(_)), "{err:?}");
    // Merged pages must rasterize.
    let (w, h, stride, data) = render_page(&renderer, &layout);
    assert!(
        data[..(w as usize) * h as usize / 8]
            .iter()
            .any(|&b| b != 0)
    );
    let _ = stride;
}

#[test]
fn orientation_and_feed_rotation_swap_page() {
    let m = label_media(50, 30);
    let d = doc("t", &m, vec![text_el("t", 3000, 3000, 20_000, 5000, "x")]);
    let media = media(50, 30, 203);
    let mut device = device(media, 203);
    device.feed_rotation = Rotation::R90;
    let layout = layout_of(&d, &device).unwrap();
    // 50×30 mm becomes 30×50 mm at 90°.
    assert_eq!(layout.page.width.0, 240);
    assert_eq!(layout.page.length.0, 400);
}

#[test]
fn rotated_content_lands_on_rotated_grid() {
    // A mark at the top-left corner must move to the top-right at 90°.
    let m = label_media(50, 30);
    let d = doc(
        "t",
        &m,
        vec![Element::Rect(RectElement {
            common: common("mark", 3000, 3000, 10_000, 10_000),
            stroke_um: Um(0),
            fill: Fill::Black,
            corner_radius_um: Um(0),
        })],
    );
    let media = media(50, 30, 203);
    let mut device = device(media, 203);
    device.feed_rotation = Rotation::R90;
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer.layout(&d, &NoAssets, &device, NOW).unwrap();
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };
    let (x0, y0, x1, y1) = page.ink_bbox().unwrap();
    // 90° cw on a 240×400 page: (x, y) → (239-y, x), so the top-left mark at
    // (24..104, 24..104) lands at (136..216, 24..104).
    assert_eq!(
        (x0, y0, x1, y1),
        (136, 24, 215, 103),
        "rotated mark position"
    );
}

#[test]
fn raw_passthrough_attaches_or_fails_on_language() {
    let m = label_media(50, 30);
    let raw = Element::RawPassthrough(RawElement {
        common: common("raw", 0, 0, 10_000, 10_000),
        language: Language::Zpl,
        data: "^FO0,0^FDX^FS".into(),
    });
    let d = doc("t", &m, vec![raw.clone()]);
    let zpl_device = device(media(50, 30, 203), 203);
    let layout = layout_of(&d, &zpl_device).unwrap();
    assert_eq!(layout.raw.len(), 1);

    let mut other_device = device(media(50, 30, 203), 203);
    other_device.language = Language::Epl;
    let err = layout_of(&d, &other_device).unwrap_err();
    assert!(matches!(err, RenderError::UnsupportedFormat(_)), "{err:?}");
}

#[test]
fn print_if_and_hidden_skip_elements() {
    let m = label_media(50, 30);
    let mut hidden = text_el("hidden", 3000, 3000, 20_000, 5000, "no");
    if let Element::Text(t) = &mut hidden {
        t.common.hidden = true;
    }
    let mut skipped = text_el("skip", 3000, 10_000, 20_000, 5000, "no");
    if let Element::Text(t) = &mut skipped {
        t.common.print_if = Some("false".into());
    }
    let d = doc(
        "t",
        &m,
        vec![
            hidden,
            skipped,
            text_el("yes", 3000, 20_000, 20_000, 5000, "yes"),
        ],
    );
    let device = device(media(50, 30, 203), 203);
    let layout = layout_of(&d, &device).unwrap();
    assert_eq!(layout.element_boxes.len(), 1);
    assert_eq!(layout.element_boxes[0].0, "yes");
}

#[test]
fn group_positions_and_rotates_children() {
    let m = label_media(50, 30);
    let group = Element::Group(GroupElement {
        common: ElementCommon {
            rotation: Rotation::R180,
            ..common("g", 10_000, 10_000, 30_000, 20_000)
        },
        children: vec![Element::Rect(RectElement {
            common: common("child", 20_000, 0, 10_000, 5000),
            stroke_um: Um(300),
            fill: Fill::Black,
            corner_radius_um: Um(0),
        })],
    });
    let d = doc("t", &m, vec![group]);
    let device = device(media(50, 30, 203), 203);
    let layout = layout_of(&d, &device).unwrap();
    let b: DotRect = layout
        .element_boxes
        .iter()
        .find(|(id, _)| id == "child")
        .unwrap()
        .1;
    // R180 around the group centre (25, 20) mm flips the child from
    // (30..40, 10..15) mm to (10..20, 25..30) mm.
    assert_eq!((b.x, b.y, b.w), (80, 200, 80), "child flipped: {b:?}");
}

#[test]
fn table_renders_cells_and_borders() {
    let m = label_media(60, 40);
    let cell = |text: &str| TableCell {
        text: text.into(),
        style: TextStyle::default(),
        valign: VAlign::Top,
        fit: TextFit::Wrap,
        invert: false,
    };
    let d = doc(
        "t",
        &m,
        vec![Element::Table(TableElement {
            common: common("tbl", 3000, 3000, 50_000, 30_000),
            columns: vec![Um(20_000), Um(30_000)],
            rows: vec![
                vec![cell("Name"), cell("Value")],
                vec![cell("SKU"), cell("1234")],
            ],
            borders: true,
        })],
    );
    let device = device(media(60, 40, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer.layout(&d, &NoAssets, &device, NOW).unwrap();
    assert!(layout.warnings.is_empty(), "{:?}", layout.warnings);
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };
    // Border lines make long straight runs.
    let row_with_most = (0..page.h)
        .map(|y| (0..page.w).filter(|&x| page.dot(x, y)).count())
        .max()
        .unwrap_or(0);
    assert!(row_with_most > 300, "borders rendered: {row_with_most}");
}

#[test]
fn table_inverted_and_clipped_cells_are_bounded() {
    let m = label_media(60, 40);
    let cell = |text: &str, fit: TextFit, invert: bool| TableCell {
        text: text.into(),
        style: TextStyle::default(),
        valign: VAlign::Top,
        fit,
        invert,
    };
    let d = doc(
        "t",
        &m,
        vec![Element::Table(TableElement {
            common: common("tbl", 3000, 3000, 50_000, 30_000),
            columns: vec![Um(25_000), Um(25_000)],
            rows: vec![
                vec![
                    cell("INVERTED", TextFit::None, true),
                    cell("CLIP THIS LONG LINE", TextFit::Clip, false),
                ],
                vec![
                    cell("plain", TextFit::Wrap, false),
                    cell("other", TextFit::None, false),
                ],
            ],
            borders: true,
        })],
    );
    let device = device(media(60, 40, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer.layout(&d, &NoAssets, &device, NOW).unwrap();
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };

    // The table origin is 3 mm = 24 dots, each column 25 mm = 200 dots, the
    // padding is 500 um at 203 dpi = 3 dots and a 10 pt line gives a 36-dot row.
    let (row_top, row_bottom) = (24u32, 60u32);
    let black = (row_top..row_bottom)
        .map(|y| (24..224u32).filter(|&x| page.dot(x, y)).count())
        .sum::<usize>();
    let area = 200 * 36;
    assert!(
        black as f64 >= 0.8 * f64::from(area),
        "inverted cell should be a black box: {black} of {area}"
    );
    // The glyphs are cleared from the box: white dots inside its glyph area.
    let cleared = (row_top..row_bottom)
        .map(|y| (27..221u32).filter(|&x| !page.dot(x, y)).count())
        .sum::<usize>();
    assert!(cleared > 100, "cleared glyph dots: {cleared}");
    // The box stops at the row boundary (the next row is not filled).
    assert!(
        !page.dot(30, row_bottom + 2),
        "invert box must end at the row"
    );

    // The clipped cell keeps ink inside its content area (227..421) and puts
    // none past the table's right edge.
    assert!(
        (row_top..row_bottom).any(|y| (227..421u32).any(|x| page.dot(x, y))),
        "clipped cell should keep its ink"
    );
    assert!(
        (row_top..row_bottom).all(|y| (425..w).all(|x| !page.dot(x, y))),
        "clipped cell ink must stay inside the table"
    );
}

#[test]
fn empty_inverted_table_cell_is_still_a_black_box() {
    let m = label_media(30, 30);
    let d = doc(
        "t",
        &m,
        vec![Element::Table(TableElement {
            common: common("tbl", 3000, 3000, 25_000, 10_000),
            columns: vec![Um(25_000)],
            rows: vec![vec![TableCell {
                text: String::new(),
                style: TextStyle::default(),
                valign: VAlign::Top,
                fit: TextFit::None,
                invert: true,
            }]],
            borders: false,
        })],
    );
    let device = device(media(30, 30, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer.layout(&d, &NoAssets, &device, NOW).unwrap();
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };
    let black = (24..80u32)
        .map(|y| (24..224u32).filter(|&x| page.dot(x, y)).count())
        .sum::<usize>();
    assert!(
        black >= 5000,
        "empty inverted cell should still be a black box: {black}"
    );
}

#[test]
fn counter_and_date_render_concrete_values() {
    let m = label_media(50, 30);
    let d = doc(
        "t",
        &m,
        vec![
            Element::Counter(CounterElement {
                common: common("c", 3000, 3000, 30_000, 6000),
                name: "s".into(),
                start: 7,
                step: 3,
                pad: 4,
                prefix: "P".into(),
                suffix: "S".into(),
                style: TextStyle::default(),
            }),
            Element::Date(DateElement {
                common: common("d", 3000, 12_000, 30_000, 6000),
                format: "yyyy-MM-dd".into(),
                offset: Some("+3d".into()),
                timezone: Some("UTC".into()),
                style: TextStyle::default(),
            }),
        ],
    );
    let device = device(media(50, 30, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer.layout(&d, &NoAssets, &device, NOW).unwrap();
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };
    assert!(page.ink_bbox().is_some());
}

#[test]
fn invalid_documents_fail_closed() {
    let m = label_media(50, 30);
    let device = device(media(50, 30, 203), 203);
    // Duplicate element ids.
    let mut dup = doc("t", &m, vec![text_el("a", 3000, 3000, 20_000, 5000, "x")]);
    dup.elements
        .push(text_el("a", 3000, 10_000, 20_000, 5000, "y"));
    assert!(matches!(
        layout_of(&dup, &device),
        Err(RenderError::InvalidDocument(_))
    ));

    // Barcode data that cannot encode.
    let bad_bc = doc(
        "t",
        &m,
        vec![Element::Barcode(BarcodeElement {
            common: common("b", 3000, 3000, 40_000, 10_000),
            symbology: Symbology1d::Ean13,
            data: "12ABC".into(),
            module_um: Um(330),
            height_um: Um(5000),
            human_readable: HumanReadable::None,
            check_digit: false,
            gs1: false,
        })],
    );
    assert!(matches!(
        layout_of(&bad_bc, &device),
        Err(RenderError::Barcode(_))
    ));

    // Barcode wider than its frame.
    let wide_bc = doc(
        "t",
        &m,
        vec![Element::Barcode(BarcodeElement {
            common: common("b", 3000, 3000, 5000, 10_000),
            symbology: Symbology1d::Code128,
            data: "THIS-IS-MUCH-TOO-LONG-TO-FIT-IN-A-TINY-FRAME-AT-THIS-SIZE".into(),
            module_um: Um(500),
            height_um: Um(5000),
            human_readable: HumanReadable::None,
            check_digit: false,
            gs1: false,
        })],
    );
    assert!(matches!(
        layout_of(&wide_bc, &device),
        Err(RenderError::InvalidDocument(_))
    ));
}

#[test]
fn element_boxes_hit_testing() {
    let m = label_media(50, 30);
    let d = doc(
        "t",
        &m,
        vec![
            text_el("a", 3000, 3000, 20_000, 5000, "a"),
            Element::Rect(RectElement {
                common: common("b", 3000, 12_000, 10_000, 10_000),
                stroke_um: Um(300),
                fill: Fill::Black,
                corner_radius_um: Um(0),
            }),
        ],
    );
    let device = device(media(50, 30, 203), 203);
    let layout = layout_of(&d, &device).unwrap();
    let a = layout
        .element_boxes
        .iter()
        .find(|(id, _)| id == "a")
        .unwrap()
        .1;
    assert_eq!(a.x, 24); // 3 mm at 203 dpi
    assert_eq!(a.y, 24);
    assert_eq!(a.w, 160); // 20 mm
}

#[test]
fn rotated_element_boxes_report_the_rotated_physical_bounds() {
    let m = label_media(50, 30);
    let rect = |id: &str, rotation: Rotation| {
        Element::Rect(RectElement {
            common: ElementCommon {
                rotation,
                ..common(id, 15_000, 10_000, 20_000, 10_000)
            },
            stroke_um: Um(300),
            fill: Fill::Black,
            corner_radius_um: Um(0),
        })
    };
    // A 20x10 mm frame at 203 dpi is (120,80,160,80); a quarter turn swaps it
    // around the same centre, and a half turn keeps it.
    for (rotation, expected) in [
        (Rotation::R90, (160, 40, 80, 160)),
        (Rotation::R270, (160, 40, 80, 160)),
        (Rotation::R180, (120, 80, 160, 80)),
    ] {
        let d = doc("t", &m, vec![rect("r", rotation)]);
        let layout = layout_of(&d, &device(media(50, 30, 203), 203)).unwrap();
        let b = layout
            .element_boxes
            .iter()
            .find(|(id, _)| id == "r")
            .unwrap()
            .1;
        assert_eq!((b.x, b.y, b.w, b.h), expected, "{rotation:?}");
    }
}

#[test]
fn group_and_own_quarter_turns_compose_in_boxes() {
    let m = label_media(50, 30);
    let group = Element::Group(GroupElement {
        common: ElementCommon {
            rotation: Rotation::R90,
            ..common("g", 5_000, 5_000, 40_000, 20_000)
        },
        children: vec![Element::Rect(RectElement {
            common: ElementCommon {
                rotation: Rotation::R90,
                ..common("child", 10_000, 5_000, 3_000, 7_000)
            },
            stroke_um: Um(300),
            fill: Fill::Black,
            corner_radius_um: Um(0),
        })],
    });
    let d = doc("t", &m, vec![group]);
    let layout = layout_of(&d, &device(media(50, 30, 203), 203)).unwrap();
    let child = layout
        .element_boxes
        .iter()
        .find(|(id, _)| id == "child")
        .unwrap()
        .1;
    // Group R90 plus own R90 is a half turn: the 3x7 mm frame keeps its size
    // (24x56 dots at 203 dpi); the boxes still report the physical footprint.
    assert_eq!((child.w, child.h), (24, 56));
}

#[test]
fn date_counter_and_table_boxes_ignore_rotation() {
    let m = label_media(50, 30);
    let date = Element::Date(DateElement {
        common: ElementCommon {
            rotation: Rotation::R90,
            ..common("d", 15_000, 10_000, 20_000, 10_000)
        },
        format: "dd/MM/yyyy".into(),
        offset: None,
        timezone: None,
        style: Default::default(),
    });
    let d = doc("t", &m, vec![date]);
    let layout = layout_of(&d, &device(media(50, 30, 203), 203)).unwrap();
    let b = layout
        .element_boxes
        .iter()
        .find(|(id, _)| id == "d")
        .unwrap()
        .1;
    // Date content is drawn without rotation, so the box stays unrotated.
    assert_eq!((b.x, b.y, b.w, b.h), (120, 80, 160, 80));
}

#[test]
fn auto_length_uses_a_rotated_elements_physical_bottom() {
    let media = continuous_media(50, 203);
    let m = label_media(50, 200);
    let rect = Element::Rect(RectElement {
        common: ElementCommon {
            rotation: Rotation::R90,
            ..common("r", 10_000, 20_000, 30_000, 5_000)
        },
        stroke_um: Um(300),
        fill: Fill::Black,
        corner_radius_um: Um(0),
    });
    let mut d = doc("t", &m, vec![rect]);
    d.length_mode = LengthMode::Auto {
        end_margin: Um(5000),
        min: Um(10_000),
        max: Um(150_000),
    };
    let layout = layout_of(&d, &device(media, 203)).unwrap();
    // The 30x5 mm frame at y=20 mm turned a quarter reaches y=37.5 mm, so the
    // auto length is 37.5 + 5 mm = 42.5 mm = 340 dots (the unrotated bound would
    // have measured 25 mm and clipped it).
    assert_eq!(layout.page.length.0, 340);
}

#[test]
fn missing_asset_fails_closed() {
    let m = label_media(50, 30);
    let d = doc(
        "t",
        &m,
        vec![Element::Image(ImageElement {
            common: common("img", 3000, 3000, 20_000, 20_000),
            source: "sha256:absent".into(),
            fit: ImageFit::Contain,
            dither: None,
            threshold: None,
        })],
    );
    let device = device(media(50, 30, 203), 203);
    assert!(matches!(
        layout_of(&d, &device),
        Err(RenderError::InvalidDocument(_))
    ));
}

#[test]
fn image_png_and_svg_render() {
    let m = label_media(50, 40);
    let mk = |id: &str, source: &str| {
        Element::Image(ImageElement {
            common: common(id, 3000, 3000, 20_000, 20_000),
            source: source.into(),
            fit: ImageFit::Contain,
            dither: None,
            threshold: None,
        })
    };
    let d = doc(
        "t",
        &m,
        vec![mk("png", "sha256:png"), mk("svg", "sha256:svg")],
    );
    let mut assets = MemAssets::default();
    assets.0.insert("sha256:png".into(), tiny_png());
    assets
        .0
        .insert("sha256:svg".into(), tiny_svg().as_bytes().to_vec());
    let device = device(media(50, 40, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer.layout(&d, &assets, &device, NOW).unwrap();
    assert!(layout.warnings.is_empty(), "{:?}", layout.warnings);
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };
    assert!(page.ink_bbox().is_some(), "images drew something");
}

#[test]
fn qr_logo_svg_renders_at_the_module_side() {
    let m = label_media(50, 30);
    let d = doc(
        "t",
        &m,
        vec![Element::Qr(QrElement {
            common: common("qr", 2000, 2000, 25_000, 25_000),
            payload: serde_json::json!({"format":"text","text":"hello"}),
            ecc: Ecc::H,
            min_module_um: Um(400),
            version: Some(6),
            logo: Some("sha256:svg".into()),
        })],
    );
    let mut assets = MemAssets::default();
    assets
        .0
        .insert("sha256:svg".into(), tiny_svg().as_bytes().to_vec());
    let device = device(media(50, 30, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer
        .layout(&d, &assets, &device, NOW)
        .expect("QR with an SVG logo");
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };
    assert!(page.ink_bbox().is_some(), "QR and logo drew");
}

#[test]
fn huge_frames_are_bounded_not_allocated() {
    // A hostile frame (2.1 m) must fail or clip, never allocate multi-GB masks.
    let m = label_media(50, 30);
    let d = doc(
        "t",
        &m,
        vec![Element::Rect(RectElement {
            common: common("huge", 0, 0, i32::MAX, 1000),
            stroke_um: Um(300),
            fill: Fill::None,
            corner_radius_um: Um(0),
        })],
    );
    let device = device(media(50, 30, 203), 203);
    // Layout either succeeds with the frame clipped to the page or fails with a
    // typed error; it must not try to allocate the frame.
    match layout_of(&d, &device) {
        Ok(layout) => {
            let renderer = Renderer::new(FontSet::bundled());
            let (w, h, stride, data) = render_page(&renderer, &layout);
            assert!(w <= device.head_width.0 + 1);
            assert!(data.len() < 1_000_000, "page stays bounded");
            let _ = h;
            let _ = stride;
        }
        Err(e) => assert!(matches!(
            e,
            RenderError::TooLarge(_) | RenderError::InvalidDocument(_)
        )),
    }
}

#[test]
fn inverted_auto_bounds_and_nonpositive_frames_fail_closed() {
    let m = label_media(50, 30);
    let target = device(media(50, 30, 203), 203);
    let mut d = doc("bad", &m, vec![]);
    d.length_mode = LengthMode::Auto {
        end_margin: Um(0),
        min: Um(2000),
        max: Um(1000),
    };
    assert!(matches!(
        layout_of(&d, &target),
        Err(RenderError::InvalidDocument(_))
    ));
    for (w, h) in [(0, 1000), (-1, 1000), (1000, 0), (1000, -1)] {
        let d = doc("bad", &m, vec![text_el("t", 0, 0, w, h, "x")]);
        assert!(matches!(
            layout_of(&d, &target),
            Err(RenderError::InvalidDocument(_))
        ));
    }
}

#[test]
fn hostile_text_mask_and_preview_are_bounded_before_allocation() {
    let m = label_media(50, 30);
    let target = device(media(50, 30, 203), 203);
    let mut el = text_el("huge", 0, 0, i32::MAX, i32::MAX, "x");
    if let Element::Text(t) = &mut el {
        t.invert = true;
    }
    let d = doc("huge", &m, vec![el]);
    assert!(matches!(
        layout_of(&d, &target),
        Err(RenderError::TooLarge(_))
    ));
    let d = doc("normal", &m, vec![]);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer.layout(&d, &NoAssets, &target, NOW).unwrap();
    let err = renderer
        .preview_png(
            &layout,
            reyin_render::PreviewOptions {
                scale: 255,
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(err.code, reyin_model::ErrorCode::EDocumentTooLarge);
}

#[test]
fn partial_merge_blanks_unused_cells_for_one_and_two_records() {
    let m = label_media(20, 20);
    let mut d = doc(
        "record",
        &m,
        vec![text_el("t", 3000, 3000, 10000, 5000, "X")],
    );
    d.repeat = Some(RepeatSpec {
        across: 3,
        column_gap: Um(0),
    });
    let mut target = device(media(20, 20, 203), 203);
    let cell_w = target.media.size.width.to_dots(203).0;
    target.head_width.0 = cell_w * 3;
    let renderer = Renderer::new(FontSet::bundled());
    for n in [1, 2] {
        let docs = vec![d.clone(); n];
        let layout = renderer
            .layout_merge(&docs, &NoAssets, &target, NOW)
            .unwrap();
        assert_eq!(layout.element_boxes.len(), n);
        let (w, h, stride, data) = render_page(&renderer, &layout);
        let black =
            |x: u32, y: u32| data[y as usize * stride + x as usize / 8] & (0x80 >> (x % 8)) != 0;
        for cell in 0..3 {
            let ink =
                (0..h).any(|y| (cell * cell_w..((cell + 1) * cell_w).min(w)).any(|x| black(x, y)));
            assert_eq!(ink, (cell as usize) < n, "record count {n}, cell {cell}");
        }
    }
}

#[test]
fn version_one_logo_cannot_cover_function_patterns() {
    let m = label_media(40, 30);
    let d = doc(
        "qr",
        &m,
        vec![Element::Qr(QrElement {
            common: common("qr", 4000, 4000, 22000, 22000),
            payload: serde_json::json!({"format":"text", "text":"x"}),
            ecc: Ecc::H,
            min_module_um: Um(400),
            version: Some(1),
            logo: Some("logo".into()),
        })],
    );
    let target = device(media(40, 30, 203), 203);
    assert!(matches!(
        layout_of(&d, &target),
        Err(RenderError::QrDoesNotFit(_))
    ));
}

#[test]
fn unusable_text_styles_are_refused_not_panicked() {
    // `size_pt: 0` once panicked inside cosmic-text and poisoned
    // the renderer for every later label; a negative size never finished.
    let m = label_media(50, 30);
    let device = device(media(50, 30, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    let styles: [(f32, u16, f32); 9] = [
        (0.0, 400, 1.0),
        (-5.0, 400, 1.0),
        (f32::NAN, 400, 1.0),
        (f32::INFINITY, 400, 1.0),
        (5000.0, 400, 1.0),
        // 900 pt is under the point cap but 2537 px tall at 203 dpi.
        (900.0, 400, 1.0),
        (10.0, 0, 1.0),
        (10.0, 400, 0.0),
        (10.0, 400, f32::NAN),
    ];
    for (size_pt, weight, line_spacing) in styles {
        let el = Element::Text(TextElement {
            common: common("t", 3000, 3000, 20_000, 10_000),
            text: "x".into(),
            font: None,
            size_pt,
            weight,
            italic: false,
            underline: false,
            strikethrough: false,
            align: HAlign::Left,
            valign: VAlign::Top,
            line_spacing,
            fit: TextFit::None,
            invert: false,
            runs: Vec::new(),
        });
        let d = doc("t", &m, vec![el]);
        let err = renderer
            .layout(&d, &NoAssets, &device, NOW)
            .expect_err("a bad text style must be refused");
        assert!(
            matches!(err, RenderError::InvalidDocument(_)),
            "{size_pt}/{weight}/{line_spacing}: {err:?}"
        );
    }
    // The same renderer still works afterwards (no poisoned lock).
    let ok = doc(
        "ok",
        &m,
        vec![text_el("t", 3000, 3000, 20_000, 10_000, "x")],
    );
    renderer.layout(&ok, &NoAssets, &device, NOW).unwrap();
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn svg_page(svg: &str) -> Page {
    let m = label_media(50, 40);
    let d = doc(
        "t",
        &m,
        vec![Element::Image(ImageElement {
            common: common("svg", 3000, 3000, 20_000, 20_000),
            source: "sha256:svg".into(),
            fit: ImageFit::Contain,
            dither: None,
            threshold: None,
        })],
    );
    let mut assets = MemAssets::default();
    assets
        .0
        .insert("sha256:svg".into(), svg.as_bytes().to_vec());
    let device = device(media(50, 40, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer.layout(&d, &assets, &device, NOW).unwrap();
    let (w, h, stride, data) = render_page(&renderer, &layout);
    Page { w, h, stride, data }
}

#[test]
fn svg_cannot_read_local_files_but_data_urls_still_work() {
    // A solid black PNG on disk. An SVG that points at its absolute path must
    // not print it (a hostile template would otherwise disclose local images).
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, 8, 8);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[0u8; 8 * 8 * 3]).unwrap();
    }
    let path = std::env::temp_dir().join(format!("reyin-svg-secret-{}.png", std::process::id()));
    std::fs::write(&path, &png_bytes).unwrap();
    let wrap = |href: &str| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="40" height="40" viewBox="0 0 40 40"><image x="0" y="0" width="40" height="40" xlink:href="{href}"/></svg>"#
        )
    };
    let by_path = svg_page(&wrap(&path.display().to_string()));
    let by_data = svg_page(&wrap(&format!(
        "data:image/png;base64,{}",
        base64(&png_bytes)
    )));
    let _ = std::fs::remove_file(&path);
    assert!(
        by_path.ink_bbox().is_none(),
        "a file path inside an SVG must not be read"
    );
    assert!(
        by_data.ink_bbox().is_some(),
        "embedded data: images must still render"
    );
}

#[test]
fn rotated_label_is_checked_against_the_head_on_its_length() {
    // Regression: a 150 x 100 mm label at 90 degrees on an 812-dot head
    // came out 799 x 812 (a third of the label cut off) because the head limit
    // was applied to the unrotated width.
    let m = label_media(150, 100);
    let d = doc("t", &m, vec![text_el("t", 3000, 3000, 20_000, 5000, "x")]);
    let mut device = device(media(150, 100, 203), 203);
    device.head_width = reyin_model::units::Dots(812);
    device.feed_rotation = Rotation::R90;
    let layout = layout_of(&d, &device).unwrap();
    assert_eq!(
        layout.page.width.0, 799,
        "the 100 mm side runs across the head"
    );
    assert_eq!(
        layout.page.length.0, 1199,
        "the 150 mm side runs along the feed"
    );
    // Unrotated, the same label is wider than the head and still clips as before.
    device.feed_rotation = Rotation::R0;
    let clipped = layout_of(&d, &device).unwrap();
    assert_eq!(clipped.page.width.0, 812);
    // A portrait label whose length exceeds the head cannot be turned: refuse.
    let tall = label_media(100, 150);
    let d = doc(
        "t",
        &tall,
        vec![text_el("t", 3000, 3000, 20_000, 5000, "x")],
    );
    let mut device = self::device(media(100, 150, 203), 203);
    device.head_width = reyin_model::units::Dots(812);
    device.feed_rotation = Rotation::R90;
    let err = layout_of(&d, &device).unwrap_err();
    assert!(matches!(err, RenderError::InvalidDocument(_)), "{err:?}");
}

#[test]
fn a_stroked_rectangle_prints_exactly_its_frame() {
    // Regression: strokes were centred on the frame edge, so a
    // full-label border lost its right and bottom edges and every outline
    // printed one stroke wider than its frame.
    let m = label_media(50, 30);
    let device = device(media(50, 30, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    let page_of = |frame: (i32, i32, i32, i32), stroke_um: i32| {
        let d = doc(
            "t",
            &m,
            vec![Element::Rect(RectElement {
                common: common("r", frame.0, frame.1, frame.2, frame.3),
                stroke_um: Um(stroke_um),
                fill: Fill::None,
                corner_radius_um: Um(0),
            })],
        );
        let layout = renderer.layout(&d, &NoAssets, &device, NOW).unwrap();
        let (w, h, stride, data) = render_page(&renderer, &layout);
        Page { w, h, stride, data }
    };
    // A border around the whole label: all four edges present.
    let full = page_of((0, 0, 50_000, 30_000), 250);
    let (x0, y0, x1, y1) = full.ink_bbox().unwrap();
    assert_eq!((x0, y0), (0, 0));
    assert_eq!(
        (x1, y1),
        (full.w - 1, full.h - 1),
        "right and bottom edges kept"
    );
    // An inner outline spans its frame and not one stroke more.
    let inner = page_of((10_000, 5_000, 20_000, 10_000), 500);
    let (x0, y0, x1, y1) = inner.ink_bbox().unwrap();
    let dots = |um: i32| (f64::from(um) * 203.0 / 25_400.0).round() as u32;
    assert_eq!(x0, dots(10_000));
    assert_eq!(y0, dots(5_000));
    assert_eq!(
        x1 + 1 - x0,
        dots(20_000),
        "outline width equals the frame width"
    );
    assert_eq!(
        y1 + 1 - y0,
        dots(10_000),
        "outline height equals the frame height"
    );
}

#[test]
fn thin_outlines_and_table_grids_keep_their_dots() {
    let m = label_media(50, 30);
    let device = device(media(50, 30, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    // A bar exactly as thick as its stroke is solid ink, not an empty path.
    let bar = doc(
        "t",
        &m,
        vec![Element::Rect(RectElement {
            common: common("bar", 5000, 5000, 20_000, 125),
            stroke_um: Um(125),
            fill: Fill::None,
            corner_radius_um: Um(0),
        })],
    );
    let layout = renderer.layout(&bar, &NoAssets, &device, NOW).unwrap();
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };
    let (x0, _, x1, _) = page.ink_bbox().expect("a thin bar is drawn");
    assert!(x1 - x0 > 100, "bar spans its width: {x0}..{x1}");
}

#[test]
fn table_grid_lines_are_one_dot_thick() {
    // Each cell draws its own outline; neighbours must share the common edge
    // instead of drawing it twice side by side.
    let m = label_media(60, 40);
    let cell = |text: &str| TableCell {
        text: text.into(),
        style: TextStyle::default(),
        valign: VAlign::Top,
        fit: TextFit::Wrap,
        invert: false,
    };
    let d = doc(
        "t",
        &m,
        vec![Element::Table(TableElement {
            common: common("tbl", 3000, 3000, 50_000, 30_000),
            columns: vec![Um(20_000), Um(30_000)],
            rows: vec![vec![cell("Hi"), cell("Hi")], vec![cell("Hi"), cell("Hi")]],
            borders: true,
        })],
    );
    let device = device(media(60, 40, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer.layout(&d, &NoAssets, &device, NOW).unwrap();
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };
    let (x0, y0, x1, _) = page.ink_bbox().unwrap();
    // Walk down a column one dot inside the first row: the vertical lines.
    let y = y0 + 1;
    let mut runs = Vec::new();
    let mut x = x0;
    while x <= x1 {
        if page.dot(x, y) {
            let start = x;
            while x <= x1 && page.dot(x, y) {
                x += 1;
            }
            runs.push(x - start);
        } else {
            x += 1;
        }
    }
    assert_eq!(runs, vec![1, 1, 1], "three vertical lines, one dot each");
}

fn qr_text(id: &str, frame_um: (i32, i32), len: usize, ecc: Ecc) -> Element {
    Element::Qr(QrElement {
        common: common(id, 2000, 2000, frame_um.0, frame_um.1),
        payload: serde_json::json!({"format": "text", "text": "a".repeat(len)}),
        ecc,
        min_module_um: Um(400),
        version: None,
        logo: None,
    })
}

fn qr_warnings(label_mm: (i32, i32), element: Element) -> Result<Vec<LayoutWarning>, RenderError> {
    let m = label_media(label_mm.0, label_mm.1);
    let d = doc("qr", &m, vec![element]);
    let target = device(media(label_mm.0, label_mm.1, 203), 203);
    layout_of(&d, &target).map(|layout| layout.warnings)
}

#[test]
fn upward_lines_crossing_a_strip_boundary_are_drawn() {
    // A line starting at y=300 dots and ending 100 dots up has ink in the first
    // 256-row strip (rows 200..256). Culling must use both endpoints, not the
    // frame top.
    let y_um = (300.0_f64 * 25_400.0 / 203.0).round() as i32;
    let line = Element::Line(LineElement {
        common: common("line", 2000, y_um, 20_000, 1_000),
        x2: Um(0),
        y2: Um(-12_512), // ~100 dots up at 203 dpi
        thickness_um: Um(254),
    });
    let m = label_media(50, 40);
    let d = doc("line", &m, vec![line]);
    let renderer = Renderer::new(FontSet::bundled());
    let layout = renderer
        .layout(&d, &NoAssets, &device(media(50, 40, 203), 203), NOW)
        .unwrap();
    let (w, h, stride, data) = render_page(&renderer, &layout);
    let page = Page { w, h, stride, data };
    assert!(
        (200..256).any(|y| (8..30).any(|x| page.dot(x, y))),
        "upward line is missing from the first strip"
    );
}

#[test]
fn a_qr_below_the_module_floor_is_rejected() {
    let mut el = qr_text("q", (30_000, 30_000), 20, Ecc::M);
    if let Element::Qr(qr) = &mut el {
        qr.min_module_um = Um(100);
    }
    let err = qr_warnings((50, 40), el).unwrap_err();
    assert!(format!("{err}").contains("floor"), "{err}");
}

#[test]
fn a_qr_at_level_l_renders_with_a_may_not_scan_warning() {
    let warnings = qr_warnings((50, 40), qr_text("q", (30_000, 30_000), 20, Ecc::L)).unwrap();
    assert!(
        warnings.iter().any(|w| matches!(
            w,
            LayoutWarning::QrLowErrorCorrection {
                used: reyin_qr::Ecc::L,
                ..
            }
        )),
        "{warnings:?}"
    );
}

#[test]
fn a_payload_that_only_fits_at_l_is_rendered_with_a_warning_not_refused() {
    // 107 bytes need level L in a 25.4 mm (203 dot) frame at 203 dpi with the 0.4 mm
    // module floor (4 dots); this used to be a hard QrDoesNotFit.
    let warnings = qr_warnings((50, 40), qr_text("q", (25_400, 25_400), 107, Ecc::M)).unwrap();
    assert!(
        warnings.iter().any(|w| matches!(
            w,
            LayoutWarning::QrLowErrorCorrection {
                used: reyin_qr::Ecc::L,
                requested: reyin_qr::Ecc::M,
                ..
            }
        )),
        "{warnings:?}"
    );
    // A payload that does not fit even at L is still an error.
    let err = qr_warnings((50, 40), qr_text("q", (25_400, 25_400), 300, Ecc::M)).unwrap_err();
    assert!(matches!(err, RenderError::QrDoesNotFit(_)), "{err:?}");
}

#[test]
fn a_qr_module_never_goes_below_the_0_4_mm_floor() {
    // Printed labels showed that phones do not read modules
    // smaller than 0.4 mm. At 203 dpi that is 4 dots, so even the smallest symbol
    // (version 1: 29 modules with the quiet zone) needs 116 dots, about 14.5 mm.
    let err = qr_warnings((50, 40), qr_text("q", (14_000, 14_000), 5, Ecc::M)).unwrap_err();
    let RenderError::QrDoesNotFit(message) = &err else {
        panic!("expected QrDoesNotFit, got {err:?}");
    };
    assert!(message.contains("0.4 mm"), "{message}");
    assert!(message.contains("enlarge the frame"), "{message}");
    // Just above the limit it renders, with 4-dot modules (0.49 mm), never 3.
    let warnings = qr_warnings((50, 40), qr_text("q", (15_000, 15_000), 5, Ecc::M)).unwrap();
    assert!(
        !warnings
            .iter()
            .any(|w| matches!(w, LayoutWarning::QrDense { module_dots, .. } if *module_dots < 4)),
        "{warnings:?}"
    );
}

#[test]
fn a_dense_rsa_sized_qr_does_not_warn_at_m_and_gets_larger_modules_at_l() {
    // About an RSA-2048 private key as PEM (1,675 bytes) on a 100 x 150 mm label at
    // 203 dpi: at M the modules are 4 dots (0.49 mm), at L 5 dots.
    let frame = (95_000, 145_000);
    let at_m = qr_warnings((100, 150), qr_text("q", frame, 1675, Ecc::M)).unwrap();
    // 4-dot modules are 0.49 mm, above the 0.4 mm floor that phones read, so
    // there is no density warning.
    assert!(
        !at_m
            .iter()
            .any(|w| matches!(w, LayoutWarning::QrDense { .. })),
        "{at_m:?}"
    );
    let at_l = qr_warnings((100, 150), qr_text("q", frame, 1675, Ecc::L)).unwrap();
    assert!(
        !at_l
            .iter()
            .any(|w| matches!(w, LayoutWarning::QrDense { .. })),
        "5-dot modules are not flagged: {at_l:?}"
    );
    assert!(
        at_l.iter()
            .any(|w| matches!(w, LayoutWarning::QrLowErrorCorrection { .. }))
    );
}

/// An asset source that panics, standing in for a decoder bug reached by one hostile image.
struct PanickingAssets;

impl reyin_render::AssetSource for PanickingAssets {
    fn asset(&self, _hash: &str) -> Option<&[u8]> {
        panic!("decoder bug reached by a hostile image")
    }
}

#[test]
fn a_panicking_image_does_not_poison_the_shared_renderer() {
    let m = label_media(50, 40);
    let image = Element::Image(ImageElement {
        common: common("img", 3000, 3000, 20_000, 20_000),
        source: "sha256:png".into(),
        fit: ImageFit::Contain,
        dither: None,
        threshold: None,
    });
    let hostile = doc("hostile", &m, vec![image.clone()]);
    let valid_image = doc("image", &m, vec![image]);
    let valid_text = doc(
        "text",
        &m,
        vec![text_el("t", 2000, 2000, 30_000, 8000, "Next")],
    );
    let mut assets = MemAssets::default();
    assets.0.insert("sha256:png".into(), tiny_png());
    let device = device(media(50, 40, 203), 203);
    let renderer = Renderer::new(FontSet::bundled());

    // The panicking label is refused with an internal error, never unwound to the caller.
    let err = renderer
        .layout(&hostile, &PanickingAssets, &device, NOW)
        .unwrap_err();
    assert_eq!(err.code(), reyin_model::ErrorCode::EInternal, "{err}");
    let err = renderer
        .layout_merge(
            std::slice::from_ref(&hostile),
            &PanickingAssets,
            &device,
            NOW,
        )
        .unwrap_err();
    assert_eq!(err.code(), reyin_model::ErrorCode::EInternal, "{err}");

    // The next valid labels lay out with the same renderer: neither lock is poisoned.
    renderer
        .layout(&valid_text, &NoAssets, &device, NOW)
        .unwrap();
    renderer
        .layout_merge(std::slice::from_ref(&valid_image), &assets, &device, NOW)
        .unwrap();
}

/// A box level with the right edge can round to one dot past it. That is within the
/// tolerance the footprint check allows, so it is not reported as cut off.
#[test]
fn an_edge_box_that_rounds_past_the_edge_is_not_cut_off() {
    let mut element = text_el("t", 3100, 2000, 36_900, 8000, "Edge");
    if let Element::Text(text) = &mut element {
        text.invert = true;
    }
    let label = doc("edge", &label_media(40, 30), vec![element]);
    let target = device(media(40, 30, 300), 300);
    let layout = Renderer::new(FontSet::bundled())
        .layout(&label, &NoAssets, &target, NOW)
        .unwrap();
    assert!(
        !layout
            .warnings
            .iter()
            .any(|warning| matches!(warning, LayoutWarning::TextCutOff { .. })),
        "{:?}",
        layout.warnings
    );
}
