//! `TextCutOff` for dots lost before they reach the label: text clipped by its own
//! box (inverted text, the top of a box, the start edge) or by a table cell. Text
//! that loses no dot never warns.
#![allow(clippy::unwrap_used)]

mod common;

use reyin_model::geometry::{Rect, Rotation};
use reyin_model::label::*;
use reyin_model::units::Um;
use reyin_render::{FontSet, LayoutWarning, NoAssets, Renderer};

use common::*;

const DPI: [u16; 3] = [203, 300, 600];
const ARABIC: &str = "\u{645}\u{631}\u{62d}\u{628}\u{627} \u{628}\u{627}\u{644}\u{639}\u{627}\u{644}\u{645} \u{645}\u{631}\u{62d}\u{628}\u{627}";

fn element_common(x: i32, y: i32, w: i32, h: i32) -> ElementCommon {
    ElementCommon {
        id: "t".into(),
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

/// A text in the middle of a large label, so nothing it draws passes a label edge.
fn text(w: i32, h: i32, body: &str) -> TextElement {
    TextElement {
        common: element_common(30_000, 30_000, w, h),
        text: body.into(),
        font: None,
        size_pt: 12.0,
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
    }
}

fn cell(body: &str, fit: TextFit, invert: bool) -> TableCell {
    TableCell {
        text: body.into(),
        style: reyin_model::label::TextStyle {
            size_pt: 12.0,
            ..Default::default()
        },
        valign: VAlign::Top,
        fit,
        invert,
    }
}

/// A one-row table whose columns are `columns` µm wide, at `x`.
fn table(x: i32, columns: &[i32], row: Vec<TableCell>) -> Element {
    Element::Table(TableElement {
        common: element_common(x, 30_000, columns.iter().sum(), 8_000),
        columns: columns.iter().map(|&w| Um(w)).collect(),
        rows: vec![row],
        borders: true,
    })
}

fn warnings(element: Element) -> Vec<(u16, Vec<LayoutWarning>)> {
    let renderer = Renderer::new(FontSet::bundled());
    let label = doc("cut", &label_media(100, 80), vec![element]);
    DPI.iter()
        .map(|&dpi| {
            let target = device(media(100, 80, dpi), dpi);
            let layout = renderer.layout(&label, &NoAssets, &target, NOW).unwrap();
            (dpi, layout.warnings)
        })
        .collect()
}

#[track_caller]
fn assert_cut(element: Element) {
    let id = element.common().id.clone();
    for (dpi, found) in warnings(element) {
        assert!(
            found.contains(&LayoutWarning::TextCutOff {
                element: id.clone()
            }),
            "no TextCutOff at {dpi} dpi: {found:?}"
        );
    }
}

#[track_caller]
fn assert_whole(element: Element) {
    for (dpi, found) in warnings(element) {
        assert!(
            !found
                .iter()
                .any(|w| matches!(w, LayoutWarning::TextCutOff { .. })),
            "TextCutOff at {dpi} dpi"
        );
    }
}

#[test]
fn inverted_text_wider_or_taller_than_its_box_is_cut_off() {
    let mut wide = text(15_000, 8_000, "Keep refrigerated after opening");
    wide.invert = true;
    assert_cut(Element::Text(wide));
    let mut tall = text(25_000, 8_000, "Keep refrigerated after opening, use soon");
    tall.invert = true;
    tall.fit = TextFit::Wrap;
    assert_cut(Element::Text(tall));
}

/// A ring or a stacked accent reaches above the first line, and an inverted box
/// has nothing to draw it on.
#[test]
fn ink_above_the_top_of_an_inverted_box_is_cut_off() {
    for (body, line_spacing) in [("\u{c5}ngstr\u{f6}m", 1.0), ("\u{c9}t\u{e9}", 0.6)] {
        let mut element = text(60_000, 20_000, body);
        element.size_pt = 24.0;
        element.line_spacing = line_spacing;
        element.invert = true;
        assert_cut(Element::Text(element));
    }
}

#[test]
fn text_overflowing_at_its_start_edge_is_cut_off() {
    for invert in [false, true] {
        for align in [HAlign::Left, HAlign::Right] {
            let mut rtl = text(12_000, 8_000, ARABIC);
            rtl.align = align;
            rtl.invert = invert;
            assert_cut(Element::Text(rtl));
        }
    }
}

#[test]
fn text_that_keeps_every_dot_is_not_cut_off() {
    let body = "\u{c9}gjpqy Wjf 0123";
    for align in [HAlign::Left, HAlign::Center, HAlign::Right, HAlign::Justify] {
        for invert in [false, true] {
            for fit in [TextFit::None, TextFit::Wrap, TextFit::Shrink] {
                for italic in [false, true] {
                    let mut element = text(60_000, 12_000, body);
                    element.align = align;
                    element.invert = invert;
                    element.fit = fit;
                    element.italic = italic;
                    assert_whole(Element::Text(element));
                }
            }
            let mut rtl = text(60_000, 12_000, ARABIC);
            rtl.align = align;
            rtl.invert = invert;
            assert_whole(Element::Text(rtl));
        }
    }
    // Overflow past the box that is still drawn on the label loses nothing.
    for align in [HAlign::Left, HAlign::Center, HAlign::Right] {
        let mut element = text(12_000, 2_000, body);
        element.align = align;
        assert_whole(Element::Text(element));
    }
    // The tail of a large "j" starts just before the text: the font's shape.
    let mut large = text(60_000, 40_000, "jig");
    large.size_pt = 72.0;
    assert_whole(Element::Text(large));
}

/// Clipped and inverted boxes add no room for a slant, so the tip of a slanted
/// last letter reaches past a right-aligned line's end. The line fits, and no
/// change to the box would keep that tip: it is the letter's shape.
#[test]
fn the_slanted_tip_of_a_line_that_fits_is_not_cut_off() {
    for body in ["Shelf", "Ab f", "Ab /", "Ab T", "Ab 7", "Ab r"] {
        for size_pt in [12.0, 24.0] {
            for align in [HAlign::Right, HAlign::Center] {
                let mut element = text(60_000, 20_000, body);
                element.size_pt = size_pt;
                element.align = align;
                element.italic = true;
                element.invert = true;
                assert_whole(Element::Text(element));
            }
        }
    }
    // A line that does not fit is still reported.
    let mut wide = text(15_000, 8_000, "Keep refrigerated after opening");
    wide.italic = true;
    wide.invert = true;
    assert_cut(Element::Text(wide));
}

/// The tail of a large "j" hangs before the line in any box; a box too narrow for
/// the line cuts no more of it, and the overflow is still on the label.
#[test]
fn a_leading_tail_is_not_cut_off_when_the_line_overflows_at_its_end() {
    for w in [70_000, 15_000] {
        let mut element = text(w, 40_000, "jam");
        element.size_pt = 72.0;
        assert_whole(Element::Text(element));
    }
}

/// "Cut off" is a choice the person made for a text element.
#[test]
fn a_text_element_set_to_clip_is_not_reported() {
    for invert in [false, true] {
        let mut element = text(12_000, 8_000, "Keep refrigerated after opening");
        element.fit = TextFit::Clip;
        element.invert = invert;
        assert_whole(Element::Text(element));
    }
}

#[test]
fn text_clipped_inside_a_table_cell_is_cut_off() {
    let long = "Keep refrigerated after opening";
    for (fit, invert) in [
        (TextFit::Clip, false),
        (TextFit::None, true),
        (TextFit::Clip, true),
    ] {
        assert_cut(table(
            30_000,
            &[15_000, 30_000],
            vec![cell(long, fit, invert), cell("ok", TextFit::None, false)],
        ));
    }
    // Lost at the start edge of a cell.
    assert_cut(table(
        30_000,
        &[15_000],
        vec![cell(ARABIC, TextFit::None, false)],
    ));
    // A column narrower than its padding draws none of its text.
    assert_cut(table(
        30_000,
        &[800, 20_000],
        vec![
            cell("gone", TextFit::None, false),
            cell("ok", TextFit::None, false),
        ],
    ));
}

#[test]
fn table_text_drawn_past_the_label_edge_is_cut_off() {
    assert_cut(table(
        80_000,
        &[18_000],
        vec![cell(
            "Keep refrigerated after opening",
            TextFit::None,
            false,
        )],
    ));
}

#[test]
fn table_text_that_fits_its_cell_is_not_cut_off() {
    for fit in [TextFit::None, TextFit::Wrap, TextFit::Shrink, TextFit::Clip] {
        for invert in [false, true] {
            assert_whole(table(
                30_000,
                &[30_000, 20_000],
                vec![cell("Fits gjy", fit, invert), cell("", fit, invert)],
            ));
        }
    }
}

/// A cell has no line spacing, so the person could not make room for the accent.
#[test]
fn a_tall_accent_in_an_inverted_cell_is_not_reported() {
    for body in ["\u{c5}ngstr\u{f6}m", ARABIC] {
        assert_whole(table(
            20_000,
            &[60_000],
            vec![cell(body, TextFit::None, true)],
        ));
    }
}

#[test]
fn a_table_cell_that_shrinks_its_text_says_how_small() {
    let element = table(
        30_000,
        &[15_000],
        vec![cell("Refrigerated", TextFit::Shrink, false)],
    );
    for (dpi, found) in warnings(element) {
        assert!(
            found.iter().any(|w| matches!(
                w,
                LayoutWarning::TextShrunk { element, to_pt } if element == "t" && *to_pt < 12.0
            )),
            "no TextShrunk at {dpi} dpi: {found:?}"
        );
    }
}
