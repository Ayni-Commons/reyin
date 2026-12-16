//! The safe area: where the content of a label may sit.
//!
//! One owner for the rule "content stays inside the margins". The area is the label minus the
//! document's own margins, or minus 3 mm on every side when the document sets none (the same
//! guard the real-size preview draws). Every edit that places or sizes an element asks this
//! module for the frame it may have, so drag, resize, nudge, paste, duplicate, add, align, the
//! position boxes and a smaller label all stop at the same line. The rule is about the
//! *footprint*: the frame after the quarter turn the renderer draws.
//!
//! Hidden elements are not printed, so they are left alone everywhere here (the Print count, the
//! pull-in on open and on resize). Locked elements are moved like any other: a locked element
//! that prints outside the margins is the problem, and locking only stops hand edits.
//!
//! Everything here is pure. A continuous label has no bottom edge, so its area is open downwards.

use crate::canvas::geometry::{footprint_of, honors_rotation};
use reyin_editor_core::Editor;
use reyin_model::geometry::{Rect, Rotation};
use reyin_model::label::{Element, LabelDocument};
use reyin_model::units::Um;

/// The margin on each side when the label sets no safe area of its own (µm).
pub(crate) const DEFAULT_MARGIN_UM: i32 = 3_000;
/// The depth of a continuous label's safe area, which has no bottom edge (µm).
const OPEN_ENDED_UM: i32 = 1_000_000_000;

/// The margins `[top, right, bottom, left]` in µm: the label's own, or the default (3 mm) on
/// every side. Margins that leave less than half the label across or down are not a usable safe
/// area (a damaged file), so they fall back to the default too.
pub(crate) fn margins_um(doc: &LabelDocument) -> [i32; 4] {
    let m = &doc.margins;
    let own = [m.top.0, m.right.0, m.bottom.0, m.left.0];
    let (width, length) = (doc.media.size.width.0, doc.media.size.length.map(|l| l.0));
    let usable = |label: i32, a: i32, b: i32| a >= 0 && b >= 0 && label - a - b >= label / 2;
    let own_ok = usable(width, own[3], own[1]) && length.is_none_or(|l| usable(l, own[0], own[2]));
    if own.iter().any(|v| *v > 0) && own_ok {
        return own;
    }
    // A tiny label keeps room for its content: the default is at most a tenth of the short side.
    let short = length.map_or(width, |l| l.min(width));
    [DEFAULT_MARGIN_UM.min(short / 10); 4]
}

/// The safe area of the label, in the label's own coordinates.
pub(crate) fn area_of(doc: &LabelDocument) -> Rect {
    let [top, right, bottom, left] = margins_um(doc);
    let width = (doc.media.size.width.0 - left - right).max(1);
    let height = doc
        .media
        .size
        .length
        .map_or(OPEN_ENDED_UM, |l| (l.0 - top - bottom).max(1));
    Rect {
        x: Um(left),
        y: Um(top),
        w: Um(width),
        h: Um(height),
    }
}

/// Where a span `(pos, len)` goes to lie inside `(lo, span)`; it stays put when longer than the
/// span, because moving it could not make it fit.
fn slide_axis(pos: i32, len: i32, lo: i32, span: i32) -> i32 {
    if len > span {
        pos
    } else {
        pos.clamp(lo, lo + span - len)
    }
}

/// The span `(pos, len)` made no longer than `(lo, span)` and moved inside it.
fn clamp_axis(pos: i32, len: i32, lo: i32, span: i32) -> (i32, i32) {
    let len = len.clamp(1, span);
    (pos.clamp(lo, lo + span - len), len)
}

/// The part of the span `(pos, len)` inside `(lo, span)`; the clamp when none of it is.
fn clip_axis(pos: i32, len: i32, lo: i32, span: i32) -> (i32, i32) {
    let (start, end) = (pos.max(lo), pos.saturating_add(len).min(lo + span));
    if end > start {
        (start, end - start)
    } else {
        clamp_axis(pos, len, lo, span)
    }
}

fn rect_of(x: (i32, i32), y: (i32, i32)) -> Rect {
    Rect {
        x: Um(x.0),
        y: Um(y.0),
        w: Um(x.1),
        h: Um(y.1),
    }
}

/// `foot` moved (never resized) to lie inside `area`; an axis it is too long for stays put.
pub(crate) fn slide(area: Rect, foot: Rect) -> Rect {
    let x = slide_axis(foot.x.0, foot.w.0, area.x.0, area.w.0);
    let y = slide_axis(foot.y.0, foot.h.0, area.y.0, area.h.0);
    rect_of((x, foot.w.0), (y, foot.h.0))
}

/// `foot` made no larger than `area` (scaled down keeping its aspect ratio) and moved inside it.
pub(crate) fn clamp(area: Rect, foot: Rect) -> Rect {
    let (w, h) = (i64::from(foot.w.0.max(1)), i64::from(foot.h.0.max(1)));
    let (aw, ah) = (i64::from(area.w.0), i64::from(area.h.0));
    // The tighter axis sets the scale: aw / w or ah / h, whichever is smaller (and at most 1).
    let (num, den) = if aw * h <= ah * w { (aw, w) } else { (ah, h) };
    let (w, h) = if num < den {
        ((w * num / den).max(1), (h * num / den).max(1))
    } else {
        (w, h)
    };
    let x = clamp_axis(foot.x.0, w as i32, area.x.0, area.w.0);
    let y = clamp_axis(foot.y.0, h as i32, area.y.0, area.h.0);
    rect_of(x, y)
}

/// The part of `foot` inside `area`: a resize that stops at the margin.
pub(crate) fn clip(area: Rect, foot: Rect) -> Rect {
    let x = clip_axis(foot.x.0, foot.w.0, area.x.0, area.w.0);
    let y = clip_axis(foot.y.0, foot.h.0, area.y.0, area.h.0);
    rect_of(x, y)
}

/// Whether `foot` lies inside `area`.
#[cfg(test)]
pub(crate) fn contains(area: Rect, foot: Rect) -> bool {
    clamp(area, foot) == foot
}

/// The micrometres to move `foot` by (x, y) to bring it inside `area`.
pub(crate) fn shift_to_inside(area: Rect, foot: Rect) -> (i32, i32) {
    let moved = slide(area, foot);
    (moved.x.0 - foot.x.0, moved.y.0 - foot.y.0)
}

/// Run `bound` on the footprint of `element` placed in `frame`, and give the model frame back.
fn through(
    doc: &LabelDocument,
    element: &Element,
    frame: Rect,
    bound: fn(Rect, Rect) -> Rect,
) -> Rect {
    let rotation = element.common().rotation;
    let honors = honors_rotation(element);
    let foot = footprint_of(frame, rotation, honors);
    // A quarter turn swaps width and height around the centre, so applying it twice is exact.
    footprint_of(bound(area_of(doc), foot), rotation, honors)
}

/// `frame` moved so the element's footprint lies inside the safe area.
pub(crate) fn slide_frame(doc: &LabelDocument, element: &Element, frame: Rect) -> Rect {
    through(doc, element, frame, slide)
}

/// `frame` made smaller if it must be, and moved, so the footprint lies inside the safe area.
pub(crate) fn clamp_frame(doc: &LabelDocument, element: &Element, frame: Rect) -> Rect {
    through(doc, element, frame, clamp)
}

/// `frame` cut back to the safe area: what a resize that reaches the margin keeps.
pub(crate) fn clip_frame(doc: &LabelDocument, element: &Element, frame: Rect) -> Rect {
    through(doc, element, frame, clip)
}

/// Move the frames `(index, frame)` of a group, all by the same amount, until the group's
/// footprint lies inside the safe area (the group stops at the margin as one).
pub(crate) fn slide_together(doc: &LabelDocument, frames: &mut [(usize, Rect)]) {
    let feet = frames.iter().filter_map(|(index, frame)| {
        let element = doc.elements.get(*index)?;
        Some(footprint_of(
            *frame,
            element.common().rotation,
            honors_rotation(element),
        ))
    });
    let Some(group) = feet.reduce(union) else {
        return;
    };
    let (dx, dy) = shift_to_inside(area_of(doc), group);
    for (_, frame) in frames {
        frame.x = Um(frame.x.0 + dx);
        frame.y = Um(frame.y.0 + dy);
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.0.min(b.x.0), a.y.0.min(b.y.0));
    let right = (a.x.0.saturating_add(a.w.0)).max(b.x.0.saturating_add(b.w.0));
    let bottom = (a.y.0.saturating_add(a.h.0)).max(b.y.0.saturating_add(b.h.0));
    rect_of((x, right - x), (y, bottom - y))
}

/// The `(dx, dy)` that moves the unlocked elements among `indices` by as much as asked of
/// `(dx, dy)` without any part of them passing the margin; the group stops as one.
pub(crate) fn stop_at_margin(
    doc: &LabelDocument,
    indices: &[usize],
    dx: i32,
    dy: i32,
) -> (i32, i32) {
    let feet = |dx: i32, dy: i32| {
        indices
            .iter()
            .filter_map(|i| doc.elements.get(*i))
            .filter(|e| !e.common().locked)
            .map(move |e| {
                let f = e.common().frame;
                let moved = rect_of(
                    (f.x.0.saturating_add(dx), f.w.0),
                    (f.y.0.saturating_add(dy), f.h.0),
                );
                footprint_of(moved, e.common().rotation, honors_rotation(e))
            })
            .reduce(union)
    };
    let (Some(now), Some(next)) = (feet(0, 0), feet(dx, dy)) else {
        return (dx, dy);
    };
    // Content already past the margin may stay where it is, but never goes further out.
    let bound = union(area_of(doc), now);
    let (sx, sy) = shift_to_inside(bound, next);
    (dx + sx, dy + sy)
}

/// Copies of `elements`, all moved by the same amount so that, once a paste puts them `offset`
/// further right and down, the group lies inside the safe area.
pub(crate) fn placed_together(
    doc: &LabelDocument,
    elements: &[Element],
    offset: i32,
) -> Vec<Element> {
    let group = elements
        .iter()
        .map(|e| {
            let f = e.common().frame;
            let moved = rect_of(
                (f.x.0.saturating_add(offset), f.w.0),
                (f.y.0.saturating_add(offset), f.h.0),
            );
            footprint_of(moved, e.common().rotation, honors_rotation(e))
        })
        .reduce(union);
    let (dx, dy) = group.map_or((0, 0), |g| shift_to_inside(area_of(doc), g));
    elements
        .iter()
        .map(|e| {
            let mut copy = e.clone();
            let frame = &mut copy.common_mut().frame;
            frame.x = Um(frame.x.0.saturating_add(dx));
            frame.y = Um(frame.y.0.saturating_add(dy));
            copy
        })
        .collect()
}

/// The text shown when an element is too big to turn inside the margins.
pub(crate) const TOO_BIG_TO_TURN: &str = "It is too big to turn inside the margins.";

/// The element turned to `rotation` and moved inside the margins; `Err` when it is larger than
/// the safe area once turned.
pub(crate) fn turned(
    doc: &LabelDocument,
    element: &Element,
    rotation: Rotation,
) -> Result<Element, &'static str> {
    let mut next = element.clone();
    next.common_mut().rotation = rotation;
    let frame = next.common().frame;
    let fitted = clamp_frame(doc, &next, frame);
    if (fitted.w, fitted.h) != (frame.w, frame.h) {
        return Err(TOO_BIG_TO_TURN);
    }
    next.common_mut().frame = fitted;
    Ok(next)
}

/// Pull every element inside the margins in one undoable step: the Print screen's one action.
pub(crate) fn move_inside(editor: &mut Editor) -> Pulled {
    let mut doc = editor.document().clone();
    let pulled = pull_inside(&mut doc);
    let variables = editor.variables().clone();
    if pulled != Pulled::default() {
        let _ = editor.replace_document(doc, variables);
    }
    pulled
}

/// The indices of the printed (not hidden) elements whose footprint reaches outside the safe area.
pub(crate) fn outside(doc: &LabelDocument) -> Vec<usize> {
    doc.elements
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.common().hidden)
        .filter(|(_, e)| clamp_frame(doc, e, e.common().frame) != e.common().frame)
        .map(|(i, _)| i)
        .collect()
}

/// What pulling the content inside the safe area did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pulled {
    /// Items moved, size kept.
    pub(crate) moved: usize,
    /// Items that were larger than the area and were made smaller.
    pub(crate) shrunk: usize,
}

impl Pulled {
    /// The sentence that tells the person what happened (`None` when nothing did).
    pub(crate) fn message(self) -> Option<String> {
        let items = |n: usize| format!("{n} {}", if n == 1 { "item" } else { "items" });
        match (self.moved, self.shrunk) {
            (0, 0) => None,
            (moved, 0) => Some(format!("Moved {} inside the margins.", items(moved))),
            (0, shrunk) => Some(format!(
                "Made {} smaller to fit inside the margins.",
                items(shrunk)
            )),
            (moved, shrunk) => Some(format!(
                "Moved {} inside the margins; {shrunk} had to be made smaller to fit.",
                items(moved)
            )),
        }
    }
}

/// Scale the size of a text element with its frame, so shrinking the frame keeps the text
/// inside it instead of clipping it.
pub(crate) fn scale_text(element: &mut Element, old: Rect, new: Rect) {
    if let Element::Text(text) = element
        && old.w.0 > 0
        && new.w.0 < old.w.0
    {
        text.size_pt = (text.size_pt * new.w.0 as f32 / old.w.0 as f32).max(1.0);
    }
}

/// Pull every printed element inside the safe area, keeping its size unless it is larger than
/// the area (then it shrinks keeping its aspect ratio, and text shrinks with it).
pub(crate) fn pull_inside(doc: &mut LabelDocument) -> Pulled {
    let mut pulled = Pulled::default();
    let fitted: Vec<Option<Element>> = doc
        .elements
        .iter()
        .map(|element| {
            let old = element.common().frame;
            let new = clamp_frame(doc, element, old);
            if new == old || element.common().hidden {
                return None;
            }
            // A line follows its box, so a resize scales its end point too.
            let mut fitted = reyin_editor_core::frame_update(element, new).unwrap_or_else(|| {
                let mut moved = element.clone();
                moved.common_mut().frame = new;
                moved
            });
            scale_text(&mut fitted, old, new);
            Some(fitted)
        })
        .collect();
    for (slot, fitted) in doc.elements.iter_mut().zip(fitted) {
        let Some(fitted) = fitted else { continue };
        if (fitted.common().frame.w, fitted.common().frame.h)
            == (slot.common().frame.w, slot.common().frame.h)
        {
            pulled.moved += 1;
        } else {
            pulled.shrunk += 1;
        }
        *slot = fitted;
    }
    pulled
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::geometry::{Margins, Rotation};

    /// A 40 x 30 mm label with the default 3 mm guard: the area is 34 x 24 mm from (3, 3).
    fn doc() -> LabelDocument {
        let mut d = crate::test_label_document(40_000, 30_000);
        d.elements.clear();
        d
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            x: Um(x),
            y: Um(y),
            w: Um(w),
            h: Um(h),
        }
    }

    fn element(frame: Rect, rotation: Rotation) -> Element {
        serde_json::from_value(serde_json::json!({
            "type": "rect", "id": "r", "strokeUm": 300, "rotation": rotation.degrees(),
            "frame": {"x": frame.x.0, "y": frame.y.0, "w": frame.w.0, "h": frame.h.0}
        }))
        .expect("rect parses")
    }

    #[test]
    fn the_area_is_the_label_minus_its_margins_or_three_millimetres() {
        assert_eq!(area_of(&doc()), rect(3_000, 3_000, 34_000, 24_000));
        let mut d = doc();
        d.margins = Margins {
            top: Um(1_000),
            right: Um(2_000),
            bottom: Um(0),
            left: Um(4_000),
        };
        assert_eq!(area_of(&d), rect(4_000, 1_000, 34_000, 29_000));
        d.media.size.length = None;
        assert!(
            area_of(&d).h.0 > 900_000_000,
            "a continuous label is open at the bottom"
        );
    }

    #[test]
    fn a_frame_slides_to_the_margin_and_keeps_its_size() {
        let d = doc();
        let r = element(rect(0, 0, 10_000, 5_000), Rotation::R0);
        assert_eq!(
            slide_frame(&d, &r, r.common().frame),
            rect(3_000, 3_000, 10_000, 5_000)
        );
        let far = rect(60_000, 60_000, 10_000, 5_000);
        assert_eq!(
            slide_frame(&d, &r, far),
            rect(27_000, 22_000, 10_000, 5_000)
        );
    }

    #[test]
    fn a_turned_element_is_kept_inside_by_its_footprint() {
        // 20 x 6 mm turned a quarter: it stands 6 mm wide and 20 mm tall around its centre.
        let d = doc();
        let r = element(rect(0, 0, 20_000, 6_000), Rotation::R90);
        let slid = slide_frame(&d, &r, rect(30_000, 20_000, 20_000, 6_000));
        let foot = footprint_of(slid, Rotation::R90, true);
        assert!(contains(area_of(&d), foot), "{foot:?}");
        assert_eq!(
            (slid.w.0, slid.h.0),
            (20_000, 6_000),
            "the frame keeps its own axes"
        );
        assert_eq!((foot.x.0 + foot.w.0, foot.y.0 + foot.h.0), (37_000, 27_000));
    }

    #[test]
    fn an_element_larger_than_the_area_is_scaled_down_by_clamp_and_left_alone_by_slide() {
        let d = doc();
        let big = rect(0, 0, 50_000, 10_000);
        let r = element(big, Rotation::R0);
        // Scaled by 34/50 keeping the shape, then moved to the margin.
        assert_eq!(clamp_frame(&d, &r, big), rect(3_000, 3_000, 34_000, 6_800));
        assert_eq!(slide_frame(&d, &r, big).w.0, 50_000);
        assert!(!contains(area_of(&d), big));
    }

    #[test]
    fn a_resize_stops_at_the_margin() {
        let d = doc();
        let r = element(rect(10_000, 10_000, 10_000, 5_000), Rotation::R0);
        let pulled = rect(10_000, 10_000, 60_000, 5_000);
        assert_eq!(
            clip_frame(&d, &r, pulled),
            rect(10_000, 10_000, 27_000, 5_000)
        );
        let left = rect(-5_000, 10_000, 25_000, 5_000);
        assert_eq!(clip_frame(&d, &r, left), rect(3_000, 10_000, 17_000, 5_000));
    }

    #[test]
    fn outside_lists_what_reaches_past_the_margin_and_pull_inside_fixes_it() {
        let mut d = doc();
        d.elements = vec![
            element(rect(5_000, 5_000, 10_000, 5_000), Rotation::R0),
            element(rect(1_000, 5_000, 10_000, 5_000), Rotation::R0),
            element(rect(0, 0, 50_000, 5_000), Rotation::R0),
        ];
        assert_eq!(outside(&d), vec![1, 2]);
        let pulled = pull_inside(&mut d);
        assert_eq!(
            pulled,
            Pulled {
                moved: 1,
                shrunk: 1
            }
        );
        assert!(outside(&d).is_empty());
        assert_eq!(
            pulled.message().as_deref(),
            Some("Moved 1 item inside the margins; 1 had to be made smaller to fit.")
        );
        assert_eq!(pull_inside(&mut d).message(), None);
    }

    #[test]
    fn a_nudge_stops_at_the_margin_and_content_already_outside_never_goes_further() {
        let mut d = doc();
        d.elements = vec![
            element(rect(30_000, 10_000, 5_000, 5_000), Rotation::R0),
            element(rect(1_000, 20_000, 5_000, 5_000), Rotation::R0),
        ];
        // Element 0 reaches 35 mm; the margin is at 37 mm, so only 2 mm of a 5 mm nudge is left.
        assert_eq!(stop_at_margin(&d, &[0], 5_000, 0), (2_000, 0));
        assert_eq!(stop_at_margin(&d, &[0], 0, -50_000), (0, -7_000));
        // Element 1 starts 2 mm outside: it cannot go further out, but may move back in.
        assert_eq!(stop_at_margin(&d, &[1], -1_000, 0), (0, 0));
        assert_eq!(stop_at_margin(&d, &[1], 1_000, 0), (1_000, 0));
        // A group stops as one.
        assert_eq!(stop_at_margin(&d, &[0, 1], 5_000, 0), (2_000, 0));
    }

    #[test]
    fn a_drag_of_several_frames_stops_at_the_margin_as_one_group() {
        let mut d = doc();
        d.elements = vec![
            element(rect(5_000, 5_000, 5_000, 5_000), Rotation::R0),
            element(rect(20_000, 5_000, 5_000, 5_000), Rotation::R0),
        ];
        // Dragged 30 mm right and 10 mm up: the pair ends at the right and top margin.
        let mut live = vec![
            (0, rect(35_000, -5_000, 5_000, 5_000)),
            (1, rect(50_000, -5_000, 5_000, 5_000)),
        ];
        slide_together(&d, &mut live);
        assert_eq!(live[1].1, rect(32_000, 3_000, 5_000, 5_000));
        assert_eq!(
            live[0].1,
            rect(17_000, 3_000, 5_000, 5_000),
            "the gap between them is kept"
        );
    }

    #[test]
    fn a_tiny_label_gets_a_smaller_default_margin() {
        let d = crate::test_label_document(20_000, 12_000);
        assert_eq!(margins_um(&d), [1_200; 4]);
    }

    #[test]
    fn margins_that_leave_no_usable_area_fall_back_to_the_default_guard() {
        let mut d = doc();
        // 30 mm of margin on a 40 mm label leaves 10 mm across: less than half.
        d.margins = Margins {
            top: Um(1_000),
            right: Um(15_000),
            bottom: Um(1_000),
            left: Um(15_000),
        };
        assert_eq!(margins_um(&d), [3_000; 4]);
        assert_eq!(area_of(&d), rect(3_000, 3_000, 34_000, 24_000));
        // Margins taller than the label allows fall back too, and so do negative ones.
        d.margins = Margins {
            top: Um(20_000),
            right: Um(1_000),
            bottom: Um(1_000),
            left: Um(1_000),
        };
        assert_eq!(margins_um(&d), [3_000; 4]);
        d.margins = Margins {
            top: Um(-1_000),
            right: Um(1_000),
            bottom: Um(1_000),
            left: Um(1_000),
        };
        assert_eq!(margins_um(&d), [3_000; 4]);
        // Opening such a file keeps a readable size instead of shrinking content to nothing.
        d.margins = Margins {
            top: Um(0),
            right: Um(39_000),
            bottom: Um(0),
            left: Um(1_000),
        };
        d.elements = vec![element(rect(5_000, 5_000, 10_000, 5_000), Rotation::R0)];
        pull_inside(&mut d);
        assert_eq!(d.elements[0].common().frame.w.0, 10_000);
    }

    #[test]
    fn hidden_items_are_skipped_and_locked_ones_are_moved() {
        let mut d = doc();
        let mut hidden = element(rect(0, 0, 5_000, 5_000), Rotation::R0);
        hidden.common_mut().hidden = true;
        let mut locked = element(rect(0, 10_000, 5_000, 5_000), Rotation::R0);
        locked.common_mut().locked = true;
        d.elements = vec![hidden, locked];
        assert_eq!(outside(&d), vec![1]);
        assert_eq!(
            pull_inside(&mut d),
            Pulled {
                moved: 1,
                shrunk: 0
            }
        );
        assert_eq!(
            d.elements[0].common().frame.x.0,
            0,
            "a hidden item is left alone"
        );
        assert_eq!(d.elements[1].common().frame.x.0, 3_000);
    }

    #[test]
    fn shrunk_text_scales_its_size_with_its_frame() {
        let mut d = doc();
        let text: Element = serde_json::from_value(serde_json::json!({
            "type": "text", "id": "t", "text": "Hello", "sizePt": 20.0,
            "frame": {"x": 0, "y": 0, "w": 68_000, "h": 10_000}
        }))
        .expect("text parses");
        d.elements = vec![text];
        assert_eq!(
            pull_inside(&mut d),
            Pulled {
                moved: 0,
                shrunk: 1
            }
        );
        let Element::Text(t) = &d.elements[0] else {
            panic!("text")
        };
        assert_eq!(t.common.frame.w.0, 34_000);
        assert!(
            (t.size_pt - 10.0).abs() < 0.01,
            "half as wide, half the size: {}",
            t.size_pt
        );
    }

    /// Every built-in template is drawn inside its own margins before the editor pulls anything
    /// in, so a person who opens one and a person who prints it see the same label.
    #[test]
    fn every_built_in_template_sits_inside_its_margins() {
        let mut checked = 0;
        let ids: Vec<String> = reyin_editor_core::library::builtin_presets()
            .into_iter()
            .map(|p| p.id)
            .collect();
        for id in [
            "wifi-card-50x80",
            "recovery-codes-50x80",
            "recovery-codes-50x30",
            "router-admin-50x30",
            "shared-account-40x30",
            "key-reference-40x30",
        ] {
            assert!(ids.contains(&format!("builtin:{id}")), "{id} is built in");
        }
        // The calibration sheets (alignment rulers, dense QR tests) draw to the edge on purpose;
        // blank sizes have no content.
        let is_template = |id: &str| !id.starts_with("alignment:") && !id.starts_with("qr-test:");
        for preset in reyin_editor_core::library::builtin_presets()
            .iter()
            .filter(|p| is_template(&p.id) && !p.document.elements.is_empty())
        {
            let doc = &preset.document;
            // A template cannot pass by declaring tiny margins: each side keeps at least 2 mm.
            assert!(
                margins_um(doc).iter().all(|m| *m >= 2_000),
                "{} has a margin under 2 mm",
                preset.id
            );
            let outside: Vec<&str> = super::outside(doc)
                .into_iter()
                .map(|i| doc.elements[i].common().id.as_str())
                .take(5)
                .collect();
            assert!(
                outside.is_empty(),
                "{} has elements outside its margins: {outside:?}",
                preset.id
            );
            checked += 1;
        }
        assert!(checked > 20, "the whole catalog was checked, not {checked}");
    }
}
