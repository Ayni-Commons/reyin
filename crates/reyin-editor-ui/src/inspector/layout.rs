//! The Inspector's Position and size group and the Arrange group.
//!
//! The numeric fields are shared by every kind. In a multi-selection a field
//! whose values differ shows Mixed; typing a value applies it to every selected
//! element. Failed edits say why and keep the previous value.

use dioxus::prelude::*;
use reyin_editor_core::{Command, Editor, ElementPatch};
use reyin_model::geometry::Rect;

use crate::actions;
use crate::fold::Fold;
use crate::inspector::NOT_APPLIED;
use crate::inspector::fields::{NumberField, mm_to_um};
use crate::inspector::selection::{self, FrameField};
use crate::props_panel::{draws, settle, with_frame};

/// The common value of one frame field across the frames, or None (Mixed).
fn common(frames: &[Rect], field: FrameField) -> Option<f64> {
    let values: Vec<f64> = frames.iter().map(|f| field.get(*f)).collect();
    selection::common_value(&values)
}

/// The common value of a frame field for the selection (None = Mixed).
#[cfg(test)]
pub(crate) fn frame_value(ed: &Editor, indices: &[usize], field: FrameField) -> Option<f64> {
    common(&selection::frames(ed, indices), field)
}

/// Set one frame field on every element in the selection (one undo step each;
/// all roll back if the label would stop drawing). Returns the refusal reason.
pub(crate) fn apply_frame_value(
    ed: &mut Editor,
    indices: &[usize],
    dpi: Option<u16>,
    field: FrameField,
    value: f64,
) -> Result<(), String> {
    let was_drawing = draws(ed, dpi).is_ok();
    let mut applied = 0usize;
    for &i in indices {
        let Some(el) = ed.document().elements.get(i).cloned() else {
            continue;
        };
        let old = el.common().frame;
        let mut frame = old;
        match field {
            FrameField::X => frame.x = mm_to_um(value),
            FrameField::Y => frame.y = mm_to_um(value),
            FrameField::W => frame.w = mm_to_um(value),
            FrameField::H => frame.h = mm_to_um(value),
        }
        if frame.w.0 <= 0 || frame.h.0 <= 0 {
            ed.rollback(applied);
            return Err("width and height must be more than 0 mm".to_string());
        }
        // The position and size boxes stop at the margin like a drag does.
        frame = match field {
            FrameField::X | FrameField::Y => {
                crate::safe_area::slide_frame(ed.document(), &el, frame)
            }
            FrameField::W | FrameField::H => {
                crate::safe_area::clip_frame(ed.document(), &el, frame)
            }
        };
        let result = if indices.len() == 1 {
            match with_frame(&el, frame, old) {
                Some(updated) => ed.apply(Command::UpdateElement {
                    index: i,
                    element: updated,
                }),
                None => ed.apply(Command::PatchElement {
                    index: i,
                    patch: ElementPatch::Frame { frame },
                }),
            }
        } else {
            ed.apply(Command::PatchElement {
                index: i,
                patch: ElementPatch::Frame { frame },
            })
        };
        if let Err(e) = result {
            ed.rollback(applied);
            return Err(e.to_string());
        }
        applied += 1;
    }
    if indices.len() == 1 {
        match settle(ed, indices[0], dpi, false, was_drawing) {
            Some(msg) => return Err(msg),
            None => return Ok(()),
        }
    }
    if let Err(msg) = draws(ed, dpi) {
        ed.rollback(applied);
        return Err(msg);
    }
    Ok(())
}

fn apply_frame(
    mut editor: Signal<Editor>,
    mut note: Signal<String>,
    indices: &[usize],
    dpi: Option<u16>,
    field: FrameField,
    value: f64,
) {
    let mut ed = editor.write();
    let result = apply_frame_value(&mut ed, indices, dpi, field, value);
    crate::props_panel::report(&mut note, result);
}

fn apply_rotation(
    mut editor: Signal<Editor>,
    mut note: Signal<String>,
    index: usize,
    degrees: &str,
) {
    let rotation = match degrees {
        "90" => reyin_model::geometry::Rotation::R90,
        "180" => reyin_model::geometry::Rotation::R180,
        "270" => reyin_model::geometry::Rotation::R270,
        _ => reyin_model::geometry::Rotation::R0,
    };
    let mut ed = editor.write();
    let was_drawing = draws(&ed, None).is_ok();
    let Some(element) = ed.document().elements.get(index) else {
        return;
    };
    let element = match crate::safe_area::turned(ed.document(), element, rotation) {
        Ok(element) => element,
        Err(why) => return note.set(format!("{NOT_APPLIED}: {why}")),
    };
    let result = ed.apply(Command::UpdateElement { index, element });
    match result {
        Err(e) => note.set(format!("{NOT_APPLIED}: {e}.")),
        Ok(()) => match settle(&mut ed, index, None, false, was_drawing) {
            Some(msg) => note.set(format!("{NOT_APPLIED}: {msg}.")),
            None => note.set(String::new()),
        },
    }
}

/// Position and size of the selected element(s). Starts folded (P-17).
#[component]
pub(crate) fn PositionAndSize(
    editor: Signal<Editor>,
    indices: Vec<usize>,
    note: Signal<String>,
    printer_dpi: Option<u16>,
) -> Element {
    let frames = {
        let ed = editor.read();
        selection::frames(&ed, &indices)
    };
    let x = common(&frames, FrameField::X);
    let y = common(&frames, FrameField::Y);
    let w = common(&frames, FrameField::W);
    let h = common(&frames, FrameField::H);
    let (ix, iy, iw, ih) = (
        indices.clone(),
        indices.clone(),
        indices.clone(),
        indices.clone(),
    );
    rsx! {
        Fold { id: "insp-position-size", title: "Position and size", class: "edit",
            div { class: "insp-grid2",
                NumberField { id: "insp-x", label: "X", value: x, step: 0.5, min: -2000.0, max: 2000.0, unit: "mm",
                    on_value: move |v: f64| apply_frame(editor, note, &ix, printer_dpi, FrameField::X, v) }
                NumberField { id: "insp-y", label: "Y", value: y, step: 0.5, min: -2000.0, max: 2000.0, unit: "mm",
                    on_value: move |v: f64| apply_frame(editor, note, &iy, printer_dpi, FrameField::Y, v) }
                NumberField { id: "insp-w", label: "Width", value: w, step: 0.5, min: 0.1, max: 2000.0, unit: "mm",
                    on_value: move |v: f64| apply_frame(editor, note, &iw, printer_dpi, FrameField::W, v) }
                NumberField { id: "insp-h", label: "Height", value: h, step: 0.5, min: 0.1, max: 2000.0, unit: "mm",
                    on_value: move |v: f64| apply_frame(editor, note, &ih, printer_dpi, FrameField::H, v) }
            }
        }
    }
}

fn run_align(
    mut editor: Signal<Editor>,
    mut note: Signal<String>,
    indices: Vec<usize>,
    align: actions::props::Align,
) {
    let mut ed = editor.write();
    match actions::props::align(&mut ed, &indices, align) {
        Ok(_) => note.set(String::new()),
        Err(e) => note.set(format!("{NOT_APPLIED}: {e}.")),
    }
}

fn run_distribute(
    mut editor: Signal<Editor>,
    mut note: Signal<String>,
    indices: Vec<usize>,
    horizontal: bool,
) {
    let mut ed = editor.write();
    match actions::props::distribute(&mut ed, &indices, horizontal) {
        Ok(_) => note.set(String::new()),
        Err(e) => note.set(format!("{NOT_APPLIED}: {e}.")),
    }
}

fn run_center(
    mut editor: Signal<Editor>,
    mut note: Signal<String>,
    indices: Vec<usize>,
    horizontal: bool,
) {
    let mut ed = editor.write();
    match actions::props::center_on_label(&mut ed, &indices, horizontal) {
        Ok(_) => note.set(String::new()),
        Err(e) => note.set(format!("{NOT_APPLIED}: {e}.")),
    }
}

fn run_order(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
    mut note: Signal<String>,
    index: usize,
    to: reyin_editor_core::LayerMove,
) {
    let result = editor.write().move_layer(index, to);
    match result {
        Ok(next) => {
            selection::clear_multi();
            selected.set(Some(next));
            note.set(String::new());
        }
        Err(e) => note.set(format!("{NOT_APPLIED}: {e}.")),
    }
}

/// Arrange for one element: rotate, centre on the label and the stacking order.
/// Lock, hide, duplicate and delete live in the title menu.
#[component]
pub(crate) fn Arrange(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    indices: Vec<usize>,
    note: Signal<String>,
) -> Element {
    let index = indices.first().copied().unwrap_or(0);
    let rotation = {
        let ed = editor.read();
        ed.document()
            .elements
            .get(index)
            .map(|e| e.common().rotation.degrees().to_string())
            .unwrap_or_else(|| "0".to_string())
    };
    let rotation_opts: Vec<(String, String)> =
        [("0", "0°"), ("90", "90°"), ("180", "180°"), ("270", "270°")]
            .iter()
            .map(|(v, t)| ((*v).to_string(), (*t).to_string()))
            .collect();
    let (c1, c2) = (indices.clone(), indices.clone());
    rsx! {
        Fold { id: "insp-arrange", title: "Arrange", class: "edit",
            crate::ui::field::SelectField {
                id: "insp-rotation",
                label: "Rotation",
                value: rotation,
                options: rotation_opts,
                hint: "Quarter turns only (the model has no arbitrary angle).",
                on_select: move |v: String| apply_rotation(editor, note, index, &v),
            }
            div { class: "insp-arrange-row",
                button { r#type: "button",
                    onclick: move |_| run_center(editor, note, c1.clone(), true),
                    "Centre on label" }
                button { r#type: "button",
                    onclick: move |_| run_center(editor, note, c2.clone(), false),
                    "Middle of label" }
            }
            div { class: "insp-arrange-row", role: "group", "aria-label": "Order",
                button { r#type: "button",
                    onclick: move |_| run_order(editor, selected, note, index, reyin_editor_core::LayerMove::Forward),
                    "Bring forward" }
                button { r#type: "button",
                    onclick: move |_| run_order(editor, selected, note, index, reyin_editor_core::LayerMove::Backward),
                    "Send back" }
                button { r#type: "button",
                    onclick: move |_| run_order(editor, selected, note, index, reyin_editor_core::LayerMove::ToFront),
                    "To front" }
                button { r#type: "button",
                    onclick: move |_| run_order(editor, selected, note, index, reyin_editor_core::LayerMove::ToBack),
                    "To back" }
            }
        }
    }
}

/// Align and Distribute-and-match for several selected elements (the first
/// blocks of that panel: alignment is why you select more than one).
#[component]
pub(crate) fn AlignGroup(
    editor: Signal<Editor>,
    indices: Vec<usize>,
    note: Signal<String>,
) -> Element {
    let distribute = indices.len() > 2;
    let (a1, a2, a3, a4, a5, a6) = (
        indices.clone(),
        indices.clone(),
        indices.clone(),
        indices.clone(),
        indices.clone(),
        indices.clone(),
    );
    let (d1, d2) = (indices.clone(), indices.clone());
    let (c1, c2) = (indices.clone(), indices.clone());
    rsx! {
        Fold { id: "insp-align", title: "Align", class: "edit",
            p { class: "field-hint", "Align uses the selection's outer bounds. A Mixed value shows where the elements differ." }
            div { class: "insp-arrange-row",
                button { r#type: "button",
                    onclick: move |_| run_align(editor, note, a1.clone(), actions::props::Align::Left),
                    "Align left" }
                button { r#type: "button",
                    onclick: move |_| run_align(editor, note, a2.clone(), actions::props::Align::CenterH),
                    "Centre" }
                button { r#type: "button",
                    onclick: move |_| run_align(editor, note, a3.clone(), actions::props::Align::Right),
                    "Align right" }
            }
            div { class: "insp-arrange-row",
                button { r#type: "button",
                    onclick: move |_| run_align(editor, note, a4.clone(), actions::props::Align::Top),
                    "Top" }
                button { r#type: "button",
                    onclick: move |_| run_align(editor, note, a5.clone(), actions::props::Align::CenterV),
                    "Middle" }
                button { r#type: "button",
                    onclick: move |_| run_align(editor, note, a6.clone(), actions::props::Align::Bottom),
                    "Bottom" }
            }
        }
        Fold { id: "insp-distribute", title: "Distribute and place", class: "edit",
            div { class: "insp-arrange-row",
                button { r#type: "button", disabled: !distribute,
                    title: if distribute { "" } else { "Select three or more elements to space them evenly." },
                    onclick: move |_| run_distribute(editor, note, d1.clone(), true),
                    "Distribute horizontally" }
                button { r#type: "button", disabled: !distribute,
                    title: if distribute { "" } else { "Select three or more elements to space them evenly." },
                    onclick: move |_| run_distribute(editor, note, d2.clone(), false),
                    "Distribute vertically" }
            }
            div { class: "insp-arrange-row",
                button { r#type: "button",
                    onclick: move |_| run_center(editor, note, c1.clone(), true),
                    "Centre on label" }
                button { r#type: "button",
                    onclick: move |_| run_center(editor, note, c2.clone(), false),
                    "Middle of label" }
            }
        }
    }
}
