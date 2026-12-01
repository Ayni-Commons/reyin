//! Group transforms preserve intrinsic content dimensions and compose once.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;
use common::*;
use reyin_model::{
    geometry::{Rect, Rotation},
    label::*,
    units::Um,
};
use reyin_render::{FontSet, Renderer};

fn placement(x: i32, y: i32, w: i32, h: i32, rotation: Rotation) -> ElementCommon {
    ElementCommon {
        id: "content".into(),
        frame: Rect {
            x: Um(x),
            y: Um(y),
            w: Um(w),
            h: Um(h),
        },
        rotation,
        locked: false,
        hidden: false,
        print_if: None,
    }
}
fn content(kind: u8, common: ElementCommon) -> Element {
    match kind {
        0 => Element::Barcode(BarcodeElement {
            common,
            symbology: Symbology1d::Code128,
            data: "A19Z-7".into(),
            module_um: Um(100),
            height_um: Um(8000),
            human_readable: HumanReadable::Below,
            check_digit: false,
            gs1: false,
        }),
        1 => Element::Text(TextElement {
            common,
            text: "Wide text\nA19Z-7".into(),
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
        _ => Element::Image(ImageElement {
            common,
            source: "sha256:fixture".into(),
            fit: ImageFit::Contain,
            dither: None,
            threshold: None,
        }),
    }
}
fn render(element: Element, dpi: u16) -> (Page, reyin_render::Layout) {
    let renderer = Renderer::new(FontSet::bundled());
    let mut assets = MemAssets::default();
    // Unequal dimensions and asymmetric ink make axis swaps observable.
    let mut png_bytes = Vec::new();
    {
        let mut e = png::Encoder::new(&mut png_bytes, 6, 3);
        e.set_color(png::ColorType::Grayscale);
        e.set_depth(png::BitDepth::Eight);
        let mut w = e.write_header().unwrap();
        w.write_image_data(&[
            0, 0, 0, 255, 255, 255, 0, 255, 255, 255, 255, 255, 0, 0, 255, 255, 255, 255,
        ])
        .unwrap();
    }
    assets.0.insert("sha256:fixture".into(), png_bytes);
    let d = doc("group frames", &label_media(120, 120), vec![element]);
    // 254 gives exact 10-dot millimetres; 203/300 also exercise grid rounding.
    let target = device(media(120, 120, dpi), dpi);
    let layout = renderer.layout(&d, &assets, &target, NOW).expect("layout");
    let (w, h, stride, data) = render_page(&renderer, &layout);
    (Page { w, h, stride, data }, layout)
}
fn group(x: i32, y: i32, w: i32, h: i32, rotation: Rotation, child: Element) -> Element {
    let mut common = placement(x, y, w, h, rotation);
    common.id = format!("group-{x}-{y}");
    Element::Group(GroupElement {
        common,
        children: vec![child],
    })
}
// Reference physical-point mapping, independent of renderer helpers/frame metadata.
fn turn(mut point: (i32, i32), pivot: (i32, i32), turns: u8) -> (i32, i32) {
    for _ in 0..turns {
        point = (pivot.0 + pivot.1 - point.1, pivot.1 + point.0 - pivot.0);
    }
    point
}
fn rotation(turns: u8) -> Rotation {
    match turns % 4 {
        0 => Rotation::R0,
        1 => Rotation::R90,
        2 => Rotation::R180,
        _ => Rotation::R270,
    }
}
fn assert_same(actual: &Page, expected: &Page, context: &str) {
    assert_eq!((actual.w, actual.h), (expected.w, expected.h));
    assert!(actual.ink_bbox().is_some(), "nonempty fixture");
    assert_eq!(
        actual.ink_bbox(),
        expected.ink_bbox(),
        "physical extents: {context}"
    );
    assert!(actual.data == expected.data, "raster differs: {context}");
}
#[test]
fn rectangular_group_children_keep_local_width_and_height() {
    for dpi in [203, 254, 300] {
        for kind in 0..3 {
            for turns in 0..4 {
                // Child is off-centre in a rectangular group.
                let child = content(kind, placement(7000, 5000, 28000, 12000, Rotation::R0));
                let (actual, _) = render(
                    group(20000, 18000, 50000, 30000, rotation(turns), child),
                    dpi,
                );
                let centre = turn((41000, 29000), (45000, 33000), turns);
                let direct = content(
                    kind,
                    placement(
                        centre.0 - 14000,
                        centre.1 - 6000,
                        28000,
                        12000,
                        rotation(turns),
                    ),
                );
                let (expected, _) = render(direct, dpi);
                assert_same(&actual, &expected, &format!("kind {kind} turns {turns}"));
            }
        }
    }
}
#[test]
fn nested_group_transforms_compose_without_pivot_drift() {
    for dpi in [203, 254, 300] {
        for kind in 0..3 {
            for (outer, inner) in [(1, 3), (3, 1), (1, 1), (2, 1), (0, 2)] {
                let child = content(kind, placement(3000, 4000, 22000, 10000, Rotation::R0));
                let nested = group(6000, 3000, 40000, 24000, rotation(inner), child);
                let (actual, _) = render(
                    group(20000, 18000, 60000, 40000, rotation(outer), nested),
                    dpi,
                );
                let inner_centre = turn((14000, 9000), (20000, 12000), inner);
                let parent_point = (6000 + inner_centre.0, 3000 + inner_centre.1);
                let centre = turn(parent_point, (30000, 20000), outer);
                let direct = content(
                    kind,
                    placement(
                        20000 + centre.0 - 11000,
                        18000 + centre.1 - 5000,
                        22000,
                        10000,
                        rotation(outer + inner),
                    ),
                );
                let (expected, _) = render(direct, dpi);
                assert_same(
                    &actual,
                    &expected,
                    &format!("kind {kind}, outer {outer}, inner {inner}"),
                );
            }
        }
    }
}
