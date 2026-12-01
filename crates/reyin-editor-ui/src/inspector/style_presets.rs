//! Built-in style presets and Copy/Paste style (D-17).
//!
//! No user style library: the presets are a small built-in set, and Copy/Paste
//! style moves one element's style to the other selected elements.

use dioxus::prelude::*;
use reyin_editor_core::text_runs::{self, TextAttr};
use reyin_editor_core::{Command, Editor, max_text_size_pt};
use reyin_model::label::{Element as LabelElement, Fill, HAlign, TextFit, VAlign};
use reyin_model::units::Um;

use crate::inspector::NOT_APPLIED;
use crate::inspector::fields::mm_to_um;

/// A text style snapshot copied by Copy style.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextStyleClip {
    pub(crate) size_pt: f32,
    pub(crate) weight: u16,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) strikethrough: bool,
    pub(crate) font: Option<String>,
    pub(crate) align: HAlign,
    pub(crate) valign: VAlign,
    pub(crate) line_spacing: f32,
    pub(crate) fit: TextFit,
    pub(crate) invert: bool,
}

/// A shape style snapshot copied by Copy style.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShapeStyleClip {
    pub(crate) stroke_um: Um,
    pub(crate) fill: Fill,
    pub(crate) corner_radius_um: Option<Um>,
}

/// The style on the clipboard.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum StyleClip {
    /// Text style.
    Text(TextStyleClip),
    /// Rectangle or ellipse style.
    Shape(ShapeStyleClip),
}

static STYLE_CLIP: GlobalSignal<Option<StyleClip>> = Signal::global(|| None);

/// The built-in text presets (name, size, weight, fit).
pub(crate) const TEXT_PRESETS: [(&str, f32, u16, TextFit); 4] = [
    ("Heading", 24.0, 700, TextFit::Shrink),
    ("Subhead", 16.0, 600, TextFit::Shrink),
    ("Body", 10.0, 400, TextFit::Wrap),
    ("Caption", 7.0, 400, TextFit::None),
];

/// The built-in shape presets (name, stroke mm, fill, corner radius mm).
pub(crate) const SHAPE_PRESETS: [(&str, f64, Fill, Option<f64>); 4] = [
    ("Hairline", 0.25, Fill::None, None),
    ("Standard", 0.5, Fill::None, None),
    ("Heavy", 1.0, Fill::None, None),
    ("Ink fill", 0.25, Fill::Black, None),
];

/// Apply a built-in text preset to the text element at `index` as one undo step.
pub(crate) fn apply_text_preset(
    ed: &mut Editor,
    index: usize,
    preset: usize,
    max_pt: f32,
) -> Result<(), String> {
    let Some(LabelElement::Text(mut t)) = ed.document().elements.get(index).cloned() else {
        return Err("select a text element first".to_string());
    };
    set_text_preset(&mut t, preset, max_pt)?;
    ed.apply(Command::UpdateElement {
        index,
        element: LabelElement::Text(t),
    })
    .map_err(|e| e.to_string())
}

pub(crate) fn set_text_preset(
    text: &mut reyin_model::label::TextElement,
    preset: usize,
    max_pt: f32,
) -> Result<(), String> {
    let Some((_, size, weight, fit)) = TEXT_PRESETS.get(preset) else {
        return Err("unknown text preset".to_string());
    };
    text.size_pt = size.min(max_pt);
    // For the whole text: no styled part keeps a weight or an italic of its own.
    text_runs::set_whole_weight(text, *weight);
    text_runs::set_whole(text, TextAttr::Italic, false);
    text.align = HAlign::Left;
    text.fit = *fit;
    text.line_spacing = 1.0;
    Ok(())
}

/// Apply a built-in shape preset to the rectangle/ellipse at `index`.
pub(crate) fn apply_shape_preset(
    ed: &mut Editor,
    index: usize,
    preset: usize,
) -> Result<(), String> {
    let Some((_, stroke, fill, corner)) = SHAPE_PRESETS.get(preset) else {
        return Err("unknown shape preset".to_string());
    };
    match ed.document().elements.get(index).cloned() {
        Some(LabelElement::Rect(mut r)) => {
            r.stroke_um = mm_to_um(*stroke);
            r.fill = *fill;
            if let Some(c) = corner {
                r.corner_radius_um = mm_to_um(*c);
            }
            ed.apply(Command::UpdateElement {
                index,
                element: LabelElement::Rect(r),
            })
            .map_err(|e| e.to_string())
        }
        Some(LabelElement::Ellipse(mut e)) => {
            e.stroke_um = mm_to_um(*stroke);
            e.fill = *fill;
            ed.apply(Command::UpdateElement {
                index,
                element: LabelElement::Ellipse(e),
            })
            .map_err(|e| e.to_string())
        }
        _ => Err("select a rectangle or ellipse first".to_string()),
    }
}

/// Copy the style of element `index` to the style clipboard.
pub(crate) fn copy_style(ed: &Editor, index: usize) -> Option<StyleClip> {
    match ed.document().elements.get(index)? {
        LabelElement::Text(t) => Some(StyleClip::Text(TextStyleClip {
            size_pt: t.size_pt,
            weight: t.weight,
            italic: t.italic,
            underline: t.underline,
            strikethrough: t.strikethrough,
            font: t.font.clone(),
            align: t.align,
            valign: t.valign,
            line_spacing: t.line_spacing,
            fit: t.fit,
            invert: t.invert,
        })),
        LabelElement::Rect(r) => Some(StyleClip::Shape(ShapeStyleClip {
            stroke_um: r.stroke_um,
            fill: r.fill,
            corner_radius_um: Some(r.corner_radius_um),
        })),
        LabelElement::Ellipse(e) => Some(StyleClip::Shape(ShapeStyleClip {
            stroke_um: e.stroke_um,
            fill: e.fill,
            corner_radius_um: None,
        })),
        _ => None,
    }
}

/// Paste a copied style onto element `index`; refuses incompatible kinds.
pub(crate) fn paste_style(ed: &mut Editor, index: usize, clip: &StyleClip) -> Result<(), String> {
    match (ed.document().elements.get(index).cloned(), clip) {
        (Some(LabelElement::Text(mut t)), StyleClip::Text(s)) => {
            t.size_pt = s.size_pt;
            // A pasted style is the style of the whole text.
            text_runs::set_whole_weight(&mut t, s.weight);
            text_runs::set_whole(&mut t, TextAttr::Italic, s.italic);
            text_runs::set_whole(&mut t, TextAttr::Underline, s.underline);
            text_runs::set_whole(&mut t, TextAttr::Strikethrough, s.strikethrough);
            t.font = s.font.clone();
            t.align = s.align;
            t.valign = s.valign;
            t.line_spacing = s.line_spacing;
            t.fit = s.fit;
            t.invert = s.invert;
            ed.apply(Command::UpdateElement {
                index,
                element: LabelElement::Text(t),
            })
            .map_err(|e| e.to_string())
        }
        (Some(LabelElement::Rect(mut r)), StyleClip::Shape(s)) => {
            r.stroke_um = s.stroke_um;
            r.fill = s.fill;
            if let Some(c) = s.corner_radius_um {
                r.corner_radius_um = c;
            }
            ed.apply(Command::UpdateElement {
                index,
                element: LabelElement::Rect(r),
            })
            .map_err(|e| e.to_string())
        }
        (Some(LabelElement::Ellipse(mut e)), StyleClip::Shape(s)) => {
            e.stroke_um = s.stroke_um;
            e.fill = s.fill;
            ed.apply(Command::UpdateElement {
                index,
                element: LabelElement::Ellipse(e),
            })
            .map_err(|e| e.to_string())
        }
        _ => Err("that style belongs to another kind of element".to_string()),
    }
}

/// Apply the clipboard style to every selected element that can take it.
pub(crate) fn paste_style_all(
    ed: &mut Editor,
    indices: &[usize],
    clip: &StyleClip,
) -> Result<usize, String> {
    let mut n = 0;
    for i in indices {
        if paste_style(ed, *i, clip).is_ok() {
            n += 1;
        }
    }
    if n == 0 {
        Err("the copied style does not fit the selection".to_string())
    } else {
        Ok(n)
    }
}

/// The style preset row: built-in text/shape styles and Copy/Paste style.
#[component]
pub(crate) fn StylePresetsRow(
    mut editor: Signal<Editor>,
    indices: Vec<usize>,
    mut note: Signal<String>,
) -> Element {
    let printer_dpi = try_consume_context::<crate::PrinterDpi>().and_then(|p| *p.0.peek());
    let (all_text, all_shape, max_pt) = {
        let ed = editor.read();
        let els: Vec<&LabelElement> = indices
            .iter()
            .filter_map(|i| ed.document().elements.get(*i))
            .collect();
        let all_text = !els.is_empty() && els.iter().all(|e| matches!(e, LabelElement::Text(_)));
        let all_shape = !els.is_empty()
            && els
                .iter()
                .all(|e| matches!(e, LabelElement::Rect(_) | LabelElement::Ellipse(_)));
        let max = max_text_size_pt(
            reyin_editor_core::effective_dpi(ed.document().media.dpi, printer_dpi).y,
        );
        (all_text, all_shape, max)
    };
    if !all_text && !all_shape {
        return rsx! {};
    }
    let copy_index = indices[0];
    let stored = STYLE_CLIP.read().clone();
    let paste_ok = stored.as_ref().is_some_and(|clip| match clip {
        StyleClip::Text(_) => all_text,
        StyleClip::Shape(_) => all_shape,
    });
    let (t0, t1, t2, t3) = (
        indices.clone(),
        indices.clone(),
        indices.clone(),
        indices.clone(),
    );
    let (s0, s1, s2, s3) = (
        indices.clone(),
        indices.clone(),
        indices.clone(),
        indices.clone(),
    );
    let paste_idx = indices.clone();
    rsx! {
        crate::fold::Fold { id: "insp-style-presets", title: "Style presets", class: "edit",
            if all_text {
                div { class: "insp-preset-row",
                    button { r#type: "button", class: "chip",
                        onclick: move |_| apply_text_all(editor, note, &t0, 0, max_pt), "Heading" }
                    button { r#type: "button", class: "chip",
                        onclick: move |_| apply_text_all(editor, note, &t1, 1, max_pt), "Subhead" }
                    button { r#type: "button", class: "chip",
                        onclick: move |_| apply_text_all(editor, note, &t2, 2, max_pt), "Body" }
                    button { r#type: "button", class: "chip",
                        onclick: move |_| apply_text_all(editor, note, &t3, 3, max_pt), "Caption" }
                }
            }
            if all_shape {
                div { class: "insp-preset-row",
                    button { r#type: "button", class: "chip",
                        onclick: move |_| apply_shape_all(editor, note, &s0, 0), "Hairline" }
                    button { r#type: "button", class: "chip",
                        onclick: move |_| apply_shape_all(editor, note, &s1, 1), "Standard" }
                    button { r#type: "button", class: "chip",
                        onclick: move |_| apply_shape_all(editor, note, &s2, 2), "Heavy" }
                    button { r#type: "button", class: "chip",
                        onclick: move |_| apply_shape_all(editor, note, &s3, 3), "Ink fill" }
                }
            }
            div { class: "insp-row",
                button {
                    r#type: "button",
                    onclick: move |_| {
                        let ed = editor.read();
                        match copy_style(&ed, copy_index) {
                            Some(clip) => {
                                drop(ed);
                                *STYLE_CLIP.write() = Some(clip);
                                note.set(String::new());
                            }
                            None => note.set(format!("{NOT_APPLIED}: this kind has no copyable style.")),
                        }
                    },
                    "Copy style"
                }
                button {
                    r#type: "button",
                    disabled: !paste_ok,
                    onclick: move |_| {
                        let Some(clip) = STYLE_CLIP.read().clone() else {
                            note.set(format!("{NOT_APPLIED}: copy a style first."));
                            return;
                        };
                        let mut ed = editor.write();
                        match paste_style_all(&mut ed, &paste_idx, &clip) {
                            Ok(_) => note.set(String::new()),
                            Err(e) => note.set(format!("{NOT_APPLIED}: {e}.")),
                        }
                    },
                    "Paste style"
                }
            }
            p { class: "field-hint", "Built-in styles only; a user style library is not planned (D-17)." }
        }
    }
}

/// Apply a text preset to every selected text element (each is one undo step).
fn apply_text_all(
    mut editor: Signal<Editor>,
    mut note: Signal<String>,
    indices: &[usize],
    preset: usize,
    max_pt: f32,
) {
    let mut ed = editor.write();
    let mut failed: Option<String> = None;
    for i in indices {
        if let Err(e) = apply_text_preset(&mut ed, *i, preset, max_pt) {
            failed = Some(e);
        }
    }
    match failed {
        Some(e) => note.set(format!("{NOT_APPLIED}: {e}.")),
        None => note.set(String::new()),
    }
}

/// Apply a shape preset to every selected rectangle/ellipse.
fn apply_shape_all(
    mut editor: Signal<Editor>,
    mut note: Signal<String>,
    indices: &[usize],
    preset: usize,
) {
    let mut ed = editor.write();
    let mut failed: Option<String> = None;
    for i in indices {
        if let Err(e) = apply_shape_preset(&mut ed, *i, preset) {
            failed = Some(e);
        }
    }
    match failed {
        Some(e) => note.set(format!("{NOT_APPLIED}: {e}.")),
        None => note.set(String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::{self, Kind};

    fn one(kind: Kind) -> Editor {
        let mut ed = Editor::new(crate::test_label_document(100_000, 150_000));
        while !ed.document().elements.is_empty() {
            ed.delete_element(0).expect("clear");
        }
        palette::add(&mut ed, kind).expect("add");
        ed
    }

    #[test]
    fn a_text_preset_changes_size_and_weight_and_undoes() {
        let mut ed = one(Kind::Text);
        apply_text_preset(&mut ed, 0, 0, 700.0).expect("applies");
        let LabelElement::Text(t) = &ed.document().elements[0] else {
            panic!("text")
        };
        assert_eq!((t.size_pt, t.weight), (24.0, 700));
        assert!(ed.undo().is_some());
    }

    #[test]
    fn a_shape_preset_changes_stroke_and_fill_and_undoes() {
        let mut ed = one(Kind::Rect);
        apply_shape_preset(&mut ed, 0, 3).expect("applies");
        let LabelElement::Rect(r) = &ed.document().elements[0] else {
            panic!("rect")
        };
        assert_eq!(r.fill, Fill::Black);
        assert!(ed.undo().is_some());
    }

    #[test]
    fn copy_and_paste_style_moves_a_text_style_between_elements() {
        let mut ed = one(Kind::Text);
        ed.duplicate(0).expect("duplicate");
        apply_text_preset(&mut ed, 0, 2, 700.0).expect("preset");
        let clip = copy_style(&ed, 0).expect("copy");
        paste_style(&mut ed, 1, &clip).expect("paste");
        let LabelElement::Text(a) = &ed.document().elements[0] else {
            panic!("text")
        };
        let LabelElement::Text(b) = &ed.document().elements[1] else {
            panic!("text")
        };
        assert_eq!((a.size_pt, a.weight, a.fit), (b.size_pt, b.weight, b.fit));
    }

    #[test]
    fn a_pasted_style_and_a_preset_are_for_the_whole_text() {
        // The second text has a bold, italic, underlined and struck first letter.
        let styled = |ed: &mut Editor| {
            let LabelElement::Text(mut t) = ed.document().elements[1].clone() else {
                panic!("text")
            };
            for attr in [
                TextAttr::Bold,
                TextAttr::Italic,
                TextAttr::Underline,
                TextAttr::Strikethrough,
            ] {
                text_runs::set_range(&mut t, 0..1, attr, true).expect("a styled letter");
            }
            assert_eq!(t.runs.len(), 1);
            ed.apply(Command::UpdateElement {
                index: 1,
                element: LabelElement::Text(t),
            })
            .expect("stored");
        };
        let runs = |ed: &Editor| match &ed.document().elements[1] {
            LabelElement::Text(t) => t.runs.clone(),
            _ => panic!("text"),
        };
        let mut ed = one(Kind::Text);
        ed.duplicate(0).expect("duplicate");
        styled(&mut ed);
        let clip = copy_style(&ed, 0).expect("copy");
        paste_style(&mut ed, 1, &clip).expect("paste");
        assert!(runs(&ed).is_empty(), "no letter keeps a style of its own");
        assert!(ed.document().validate().is_empty());
        // A preset sets weight and italic; underline and strikethrough stay.
        assert!(ed.undo().is_some());
        assert_eq!(runs(&ed).len(), 1);
        apply_text_preset(&mut ed, 1, 2, 700.0).expect("preset");
        let left = runs(&ed);
        assert_eq!(left.len(), 1);
        assert_eq!((left[0].weight, left[0].italic), (None, None));
        assert_eq!(
            (left[0].underline, left[0].strikethrough),
            (Some(true), Some(true))
        );
    }

    #[test]
    fn pasting_a_text_style_onto_a_shape_is_refused() {
        let text = one(Kind::Text);
        let clip = copy_style(&text, 0).expect("copy");
        let mut rect = one(Kind::Rect);
        assert!(paste_style(&mut rect, 0, &clip).is_err());
    }

    #[test]
    fn the_preset_row_mounts() {
        fn app() -> Element {
            let editor = use_signal(|| {
                let mut ed = Editor::new(crate::test_label_document(100_000, 150_000));
                palette::add(&mut ed, Kind::Text).expect("text");
                ed
            });
            let note = use_signal(String::new);
            rsx! { StylePresetsRow { editor, indices: vec![0], note } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
