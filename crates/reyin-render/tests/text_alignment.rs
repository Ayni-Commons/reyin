//! Preserve frame-local aligned ink through direct and inherited rotations.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;
use common::*;
use reyin_model::{
    geometry::{Rect, Rotation},
    label::*,
    units::Um,
};
use reyin_render::{FontSet, Renderer};
use std::collections::BTreeSet;
fn common(x: i32, y: i32, w: i32, h: i32, rotation: Rotation) -> ElementCommon {
    ElementCommon {
        id: "text".into(),
        frame: Rect {
            x: Um(x),
            y: Um(y),
            w: Um(w),
            h: Um(h),
        },
        rotation,
        hidden: false,
        locked: false,
        print_if: None,
    }
}
fn render(
    align: HAlign,
    fit: TextFit,
    rotation: Rotation,
    inherited: bool,
) -> (Page, reyin_model::geometry::DotRect) {
    let element = Element::Text(TextElement {
        common: common(
            if inherited { 10_000 } else { 20_000 },
            if inherited { 10_000 } else { 20_000 },
            43_000,
            43_000,
            if inherited { Rotation::R0 } else { rotation },
        ),
        text: "STANDARD\nA19".into(),
        font: None,
        size_pt: 13.0,
        weight: 700,
        italic: false,
        underline: false,
        strikethrough: false,
        align,
        valign: VAlign::Top,
        line_spacing: 1.0,
        fit,
        invert: false,
        runs: Vec::new(),
    });
    let element = if inherited {
        let mut placement = common(10_000, 10_000, 63_000, 63_000, rotation);
        placement.id = "group".into();
        Element::Group(GroupElement {
            common: placement,
            children: vec![element],
        })
    } else {
        element
    };
    let r = Renderer::new(FontSet::bundled());
    let d = doc("alignment", &label_media(100, 100), vec![element]);
    let layout = r
        .layout(
            &d,
            &MemAssets::default(),
            &device(media(100, 100, 203), 203),
            NOW,
        )
        .unwrap();
    let frame = layout
        .element_boxes
        .iter()
        .find(|(id, _)| id == "text")
        .unwrap()
        .1;
    let (w, h, stride, data) = render_page(&r, &layout);
    (Page { w, h, stride, data }, frame)
}
fn ink(page: &Page, turns: u8, cx: i64, cy: i64) -> BTreeSet<(i64, i64)> {
    let mut result = BTreeSet::new();
    for y in 0..page.h {
        for x in 0..page.w {
            if page.dot(x, y) {
                let (mut px, mut py) = (i64::from(x), i64::from(y));
                for _ in 0..turns {
                    (px, py) = (cx + cy - py - 1, cy + px - cx);
                }
                result.insert((px, py));
            }
        }
    }
    result
}
#[test]
fn non_square_inverted_middle_stays_inside_its_frame() {
    use reyin_model::units::{Dots, Dpi};
    let element = Element::Text(TextElement {
        common: common(20_000, 20_000, 43_000, 43_000, Rotation::R0),
        text: "STANDARD".into(),
        font: None,
        size_pt: 13.0,
        weight: 700,
        italic: false,
        underline: false,
        strikethrough: false,
        align: HAlign::Center,
        valign: VAlign::Middle,
        line_spacing: 1.0,
        fit: TextFit::None,
        invert: true,
        runs: Vec::new(),
    });
    let r = Renderer::new(FontSet::bundled());
    let m = media(100, 100, 203);
    let mut target = device(m.clone(), 203);
    target.dpi = Dpi { x: 300, y: 600 };
    target.head_width = Dots(m.size.width.to_dots(300).0);
    let d = doc("non-square-invert", &label_media(100, 100), vec![element]);
    let layout = r.layout(&d, &MemAssets::default(), &target, NOW).unwrap();
    let frame = layout
        .element_boxes
        .iter()
        .find(|(id, _)| id == "text")
        .unwrap()
        .1;
    let (w, h, stride, data) = render_page(&r, &layout);
    let page = Page { w, h, stride, data };
    let mut ink = 0;
    for y in 0..page.h {
        for x in 0..page.w {
            if page.dot(x, y) {
                ink += 1;
                assert!(
                    x >= frame.x && y >= frame.y && x < frame.x + frame.w && y < frame.y + frame.h,
                    "inverted middle text at {x},{y} leaves frame {frame:?}"
                );
            }
        }
    }
    assert!(ink > 0, "inverted box must be drawn");
}

#[test]
fn fitting_aligned_ink_survives_direct_and_group_quarter_turns() {
    for align in [HAlign::Left, HAlign::Center, HAlign::Right, HAlign::Justify] {
        let (base, frame) = render(align, TextFit::Clip, Rotation::R0, false);
        let (cx, cy) = (
            i64::from(frame.x + frame.w / 2),
            i64::from(frame.y + frame.h / 2),
        );
        for (turns, rotation) in [
            (0, Rotation::R0),
            (1, Rotation::R90),
            (2, Rotation::R180),
            (3, Rotation::R270),
        ] {
            for inherited in [false, true] {
                let (actual, _) = render(align, TextFit::None, rotation, inherited);
                assert!(
                    ink(&actual, 0, 0, 0) == ink(&base, turns, cx, cy),
                    "lost/misplaced ink: {align:?}, {rotation:?}, group {inherited}"
                );
            }
        }
    }
}

/// A slanted first letter leans left of the text origin below the baseline (the
/// tail of "j"). That ink is drawn outside the frame and nothing else moves:
/// the picture is the frame-clipped one plus dots outside the frame, in every
/// rotation.
#[test]
fn a_slanted_first_letter_is_drawn_left_of_the_frame_without_moving_the_text() {
    let render = |fit: TextFit, italic: bool, rotation: Rotation| {
        let element = Element::Text(TextElement {
            common: common(20_000, 20_000, 43_000, 43_000, rotation),
            text: "jf".into(),
            font: None,
            size_pt: 16.0,
            weight: 400,
            italic,
            underline: false,
            strikethrough: false,
            align: HAlign::Left,
            valign: VAlign::Top,
            line_spacing: 1.0,
            fit,
            invert: false,
            runs: Vec::new(),
        });
        let r = Renderer::new(FontSet::bundled());
        let d = doc("lean", &label_media(100, 100), vec![element]);
        let layout = r
            .layout(
                &d,
                &MemAssets::default(),
                &device(media(100, 100, 203), 203),
                NOW,
            )
            .unwrap();
        let frame = layout
            .element_boxes
            .iter()
            .find(|(id, _)| id == "text")
            .unwrap()
            .1;
        let (w, h, stride, data) = render_page(&r, &layout);
        (ink(&Page { w, h, stride, data }, 0, 0, 0), frame)
    };
    for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
        let (free, frame) = render(TextFit::None, true, rotation);
        let (clipped, _) = render(TextFit::Clip, true, rotation);
        assert!(
            clipped.is_subset(&free),
            "a dot moved or was lost: {rotation:?}"
        );
        let added: Vec<_> = free.difference(&clipped).copied().collect();
        assert!(!added.is_empty(), "no lean drawn: {rotation:?}");
        let (x0, y0) = (i64::from(frame.x), i64::from(frame.y));
        let (x1, y1) = (x0 + i64::from(frame.w), y0 + i64::from(frame.h));
        assert!(
            added
                .iter()
                .all(|&(x, y)| x < x0 || y < y0 || x >= x1 || y >= y1),
            "added dots inside the frame: {rotation:?}"
        );
        if rotation == Rotation::R0 {
            assert!(added.iter().all(|&(x, _)| x < x0), "not on the left");
        }
        // Upright text has nothing outside the frame.
        let (upright_free, _) = render(TextFit::None, false, rotation);
        let (upright_clipped, _) = render(TextFit::Clip, false, rotation);
        assert_eq!(upright_free, upright_clipped, "{rotation:?}");
    }
}
