//! Shared Inspector helpers: drawability checks, settle (QR grow, barcode
//! widen, rollback), line and barcode geometry, and the signal-level patch
//! helpers every inspector module uses.
//!
//! The field UI now lives in `crate::inspector::*`; this file keeps
//! the behaviour the tests exercise and the drawing contract.

use dioxus::prelude::*;
use reyin_editor_core::{Command, Editor, ElementPatch, ElementProps};
use reyin_model::geometry::Rect;
use reyin_model::label::{Element as LabelElement, HumanReadable};
use reyin_model::units::Um;

pub(crate) use crate::inspector::fields::{mm_to_um, um_to_mm};

/// A line's length in mm and angle in degrees (0 = to the right, 90 = down).
pub(crate) fn line_polar(x2: Um, y2: Um) -> (f64, f64) {
    let (x, y) = (um_to_mm(x2), um_to_mm(y2));
    (x.hypot(y), y.atan2(x).to_degrees())
}

/// The end point (relative to the start, in micrometres) of a line of `len_mm`
/// at `deg` degrees.
pub(crate) fn line_end(len_mm: f64, deg: f64) -> (Um, Um) {
    let r = deg.to_radians();
    (mm_to_um(len_mm * r.cos()), mm_to_um(len_mm * r.sin()))
}

/// The box (width, height in micrometres) of a line whose end is (`ex`, `ey`)
/// from its start: at least 1 mm each way, so a straight vertical or horizontal
/// line never has a frame that rounds to zero dots.
pub(crate) fn line_box(ex: Um, ey: Um) -> (Um, Um) {
    (Um(ex.0.abs().max(1000)), Um(ey.0.abs().max(1000)))
}

/// The frame height that draws bars `bar` tall. The renderer draws the bars the
/// height of the frame (minus the readable-text line when there is one), so the
/// "Bar height" field has to move the frame too.
pub(crate) fn frame_h_for_bars(bar: Um, hr: HumanReadable) -> Um {
    match hr {
        HumanReadable::None => bar,
        _ => Um(bar.0.saturating_mul(5) / 4 + 1000),
    }
}

/// The bar height that goes with a frame of height `h` (the inverse of [`frame_h_for_bars`]).
pub(crate) fn bars_for_frame_h(h: Um, hr: HumanReadable) -> Um {
    match hr {
        HumanReadable::None => h,
        _ => Um((h.0.saturating_sub(1000).saturating_mul(4) / 5).max(1)),
    }
}

/// The element with `frame` as its frame, when that edit needs more than a frame
/// patch: a barcode whose frame height changed also gets the matching bar height.
pub(crate) fn with_frame(el: &LabelElement, frame: Rect, old: Rect) -> Option<LabelElement> {
    // A line follows its box (its end point scales).
    if let Some(line) = reyin_editor_core::frame_update(el, frame) {
        return Some(line);
    }
    let LabelElement::Barcode(b) = el else {
        return None;
    };
    if frame.h == old.h {
        return None;
    }
    let mut b = b.clone();
    b.common.frame = frame;
    b.height_um = bars_for_frame_h(frame.h, b.human_readable);
    Some(LabelElement::Barcode(b))
}

/// Whether the label draws at all at `printer_dpi` (the error text if not), as the canvas
/// draws it: a label saved without its values still draws its design, so an edit to it is
/// checked like any other.
pub(crate) fn draws(ed: &Editor, printer_dpi: Option<u16>) -> Result<(), String> {
    let (resolved, _) = crate::resolve_for_view(ed, printer_dpi)?;
    crate::render_preview(&resolved).map(|_| ())
}

/// The width in dots the renderer says a barcode needs ("barcode is N dots wide, frame is M").
fn barcode_dots_needed(error: &str) -> Option<u32> {
    let rest = error.split("barcode is ").nth(1)?;
    rest.split_whitespace().next()?.parse().ok()
}

/// After an edit to element `index` (`steps` undo steps were just recorded): keep
/// the label drawable. A QR code whose settings changed grows its square to fit
/// (`grow`), a barcode that got wider than its frame widens the frame (`grow`);
/// anything the renderer still refuses is undone and explained. Returns the
/// message to show, if any. Does nothing when the label did not draw before the edit
/// (`was_drawing` false), so a bad file's problems are never blamed on the user's edit.
pub(crate) fn settle(
    ed: &mut Editor,
    index: usize,
    printer_dpi: Option<u16>,
    grow: bool,
    was_drawing: bool,
) -> Option<String> {
    if !was_drawing {
        return None;
    }
    let mut steps = 1usize;
    let undo_all = |ed: &mut Editor, steps: usize| ed.rollback(steps);
    if grow && matches!(ed.document().elements.get(index), Some(LabelElement::Qr(_))) {
        match ed.update_qr(index, None, None, printer_dpi) {
            Ok(_) => steps += 1,
            Err(e) => {
                undo_all(ed, steps);
                return Some(e.to_string());
            }
        }
    }
    for _ in 0..3 {
        let Err(msg) = draws(ed, printer_dpi) else {
            return None;
        };
        let needed = barcode_dots_needed(&msg).filter(|_| grow);
        let Some(dots) = needed else {
            undo_all(ed, steps);
            return Some(msg);
        };
        let dpi = reyin_editor_core::effective_dpi(ed.document().media.dpi, printer_dpi);
        let el = ed.document().elements.get(index)?;
        let mut frame = el.common().frame;
        let width = (f64::from(dots) * 25_400.0 / f64::from(dpi.x.max(1))).ceil() as i32 + 100;
        let label_w = ed.document().media.size.width.0;
        if width > label_w {
            undo_all(ed, steps);
            return Some(format!(
                "the barcode needs {:.1} mm and the label is only {:.1} mm wide; use a thinner bar width or less data",
                f64::from(width) / 1000.0,
                f64::from(label_w) / 1000.0
            ));
        }
        frame.w = Um(width);
        frame.x = Um(frame.x.0.min(label_w - width).max(0));
        if ed
            .apply(Command::PatchElement {
                index,
                patch: ElementPatch::Frame { frame },
            })
            .is_err()
        {
            undo_all(ed, steps);
            return Some("the barcode does not fit its frame".to_string());
        }
        steps += 1;
    }
    // Still not drawable after widening: refuse rather than leave a broken label.
    match draws(ed, printer_dpi) {
        Ok(()) => None,
        Err(msg) => {
            undo_all(ed, steps);
            Some(msg)
        }
    }
}

/// Apply a field patch and keep the label drawable. Returns the refusal reason
/// (the label is unchanged) or \`Ok\` when it applied. \`grow\` keeps the QR/barcode
/// settle behaviour.
pub(crate) fn try_patch_with_settle(
    mut editor: Signal<Editor>,
    index: usize,
    patch: ElementPatch,
    printer_dpi: Option<u16>,
    grow: bool,
) -> Result<(), String> {
    try_patch_with_settle_ed(&mut editor.write(), index, patch, printer_dpi, grow)
}

/// The pure form of [`try_patch_with_settle`] (testable without a runtime).
pub(crate) fn try_patch_with_settle_ed(
    ed: &mut Editor,
    index: usize,
    patch: ElementPatch,
    printer_dpi: Option<u16>,
    grow: bool,
) -> Result<(), String> {
    let was_drawing = draws(ed, printer_dpi).is_ok();
    ed.apply(Command::PatchElement { index, patch })
        .map_err(|e| e.to_string())?;
    match settle(ed, index, printer_dpi, grow, was_drawing) {
        Some(msg) => Err(msg),
        None => Ok(()),
    }
}

/// Show a refusal on the pane note (or clear it after success).
pub(crate) fn report(note: &mut Signal<String>, result: Result<(), String>) {
    match result {
        Ok(()) => note.set(String::new()),
        Err(e) => note.set(format!("{}: {e}.", crate::inspector::NOT_APPLIED)),
    }
}

/// Replace a whole element as one undo step and keep the label drawable.
pub(crate) fn try_element_with_settle(
    mut editor: Signal<Editor>,
    index: usize,
    element: LabelElement,
    printer_dpi: Option<u16>,
) -> Result<(), String> {
    let was_drawing = draws(&editor.read(), printer_dpi).is_ok();
    editor
        .write()
        .apply(Command::UpdateElement { index, element })
        .map_err(|e| e.to_string())?;
    match settle(&mut editor.write(), index, printer_dpi, false, was_drawing) {
        Some(msg) => Err(msg),
        None => Ok(()),
    }
}

/// Replace an element and report the result on the pane note.
pub(crate) fn element_with_settle(
    editor: Signal<Editor>,
    mut note: Signal<String>,
    index: usize,
    element: LabelElement,
    printer_dpi: Option<u16>,
) {
    let result = try_element_with_settle(editor, index, element, printer_dpi);
    report(&mut note, result);
}

/// Change the kind-specific fields of element \`index\` through [\`ElementProps\`].
pub(crate) fn try_change_props<F: FnOnce(&mut ElementProps)>(
    mut editor: Signal<Editor>,
    index: usize,
    printer_dpi: Option<u16>,
    grow: bool,
    change: F,
) -> Result<(), String> {
    try_change_props_ed(&mut editor.write(), index, printer_dpi, grow, change)
}

/// The pure form of [`try_change_props`] (testable without a runtime).
pub(crate) fn try_change_props_ed<F: FnOnce(&mut ElementProps)>(
    ed: &mut Editor,
    index: usize,
    printer_dpi: Option<u16>,
    grow: bool,
    change: F,
) -> Result<(), String> {
    let Some(mut props) = ed.document().elements.get(index).and_then(ElementProps::of) else {
        return Err("this element has no editable fields".to_string());
    };
    change(&mut props);
    try_patch_with_settle_ed(ed, index, ElementPatch::Props(props), printer_dpi, grow)
}

/// Change props and report the result on the pane note.
pub(crate) fn change_props<F: FnOnce(&mut ElementProps)>(
    editor: Signal<Editor>,
    mut note: Signal<String>,
    index: usize,
    printer_dpi: Option<u16>,
    grow: bool,
    change: F,
) {
    let result = try_change_props(editor, index, printer_dpi, grow, change);
    report(&mut note, result);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_turns_by_length_and_angle() {
        assert_eq!(line_end(20.0, 0.0), (Um(20000), Um(0)));
        let (x, y) = line_end(10.0, 90.0);
        assert_eq!((x.0.abs() <= 1, y), (true, Um(10000)));
        let (len, ang) = line_polar(Um(10000), Um(10000));
        assert!((len - 14.142).abs() < 0.01 && (ang - 45.0).abs() < 1e-9);
        let (ex, ey) = line_end(len, ang);
        assert!((ex.0 - 10000).abs() <= 1 && (ey.0 - 10000).abs() <= 1);
    }
}
