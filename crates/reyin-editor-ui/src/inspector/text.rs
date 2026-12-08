//! Text element fields: content, style, layout and the built-in style presets.

use dioxus::prelude::*;
use reyin_editor_core::{Editor, ElementProps, max_text_size_pt};
use reyin_model::label::{Element as LabelElement, HAlign, TextFit, VAlign};

use crate::fold::Fold;
use crate::inspector::fields::{NumberField, TextAreaField};
use crate::inspector::refusal;
use crate::props_panel::{change_props, try_patch_with_settle};
use crate::text_style::TextStyleControls;

/// What the Text Inspector says while the label has no variables: where to create one. The
/// menu that holds Edit variables is "Label data" in the browser and "Automations" on the desktop.
pub(crate) const NO_VARIABLES_HINT: &str = if cfg!(feature = "native-api") {
    "No variables yet. Create one in the Variables panel (left rail), or with Automations > Edit variables, then insert it here."
} else {
    "No variables yet. Create one in the Variables panel (left rail) or from the Label data menu, then insert it here."
};

fn align_key(a: HAlign) -> &'static str {
    match a {
        HAlign::Left => "left",
        HAlign::Center => "center",
        HAlign::Right => "right",
        HAlign::Justify => "justify",
    }
}

fn align_from(v: &str) -> HAlign {
    match v {
        "center" => HAlign::Center,
        "right" => HAlign::Right,
        "justify" => HAlign::Justify,
        _ => HAlign::Left,
    }
}

fn valign_key(a: VAlign) -> &'static str {
    match a {
        VAlign::Top => "top",
        VAlign::Middle => "middle",
        VAlign::Bottom => "bottom",
    }
}

fn valign_from(v: &str) -> VAlign {
    match v {
        "middle" => VAlign::Middle,
        "bottom" => VAlign::Bottom,
        _ => VAlign::Top,
    }
}

fn fit_key(f: TextFit) -> &'static str {
    match f {
        TextFit::None => "none",
        TextFit::Shrink => "shrink",
        TextFit::Wrap => "wrap",
        TextFit::Clip => "clip",
    }
}

fn fit_from(v: &str) -> TextFit {
    match v {
        "shrink" => TextFit::Shrink,
        "wrap" => TextFit::Wrap,
        "clip" => TextFit::Clip,
        _ => TextFit::None,
    }
}

fn opts(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(v, t)| ((*v).to_string(), (*t).to_string()))
        .collect()
}

/// The text content and layout of the text element at `index`.
#[component]
pub(crate) fn TextSettings(
    mut editor: Signal<Editor>,
    index: usize,
    mut note: Signal<String>,
    printer_dpi: Option<u16>,
) -> Element {
    let (text, font, align, valign, line_spacing, fit, invert, max_pt) = {
        let ed = editor.read();
        let max = max_text_size_pt(
            reyin_editor_core::effective_dpi(ed.document().media.dpi, printer_dpi).y,
        );
        match ed.document().elements.get(index) {
            Some(LabelElement::Text(t)) => (
                t.text.clone(),
                t.font.clone().unwrap_or_default(),
                t.align,
                t.valign,
                f64::from(t.line_spacing),
                t.fit,
                t.invert,
                max,
            ),
            _ => return rsx! {},
        }
    };
    let variable_keys: Vec<String> = editor
        .read()
        .document()
        .variables
        .iter()
        .map(|v| v.key.clone())
        .collect();
    let apply_text = move |value: String| {
        try_patch_with_settle(
            editor,
            index,
            reyin_editor_core::ElementPatch::Text { text: value },
            printer_dpi,
            false,
        )
        .map_err(refusal)
    };
    rsx! {
        Fold { id: "insp-text", title: "Content", class: "edit",
            TextAreaField {
                id: "insp-text-content",
                label: "Text",
                value: text,
                placeholder: "Type the label text",
                hint: "Enter applies; Shift+Enter adds a line break.",
                on_apply: move |value: String| apply_text(value),
            }
            if variable_keys.is_empty() {
                p { class: "field-hint", "{NO_VARIABLES_HINT}" }
            } else {
                crate::inspector::fields::SelectField {
                    id: "insp-text-variable",
                    label: "Insert variable",
                    value: String::new(),
                    options: std::iter::once((String::new(), "Choose a variable".to_string()))
                        .chain(variable_keys.iter().map(|k| (k.clone(), format!("{{{{{k}}}}}"))))
                        .collect::<Vec<_>>(),
                    hint: "Adds {{{{name}}}} at the end of the text; the value is filled in when you print, or with the value row in the Variables panel.",
                    on_select: move |key: String| {
                        if key.is_empty() { return; }
                        let current = match editor.read().document().elements.get(index) {
                            Some(LabelElement::Text(t)) => t.text.clone(),
                            _ => return,
                        };
                        let next = format!("{current}{{{{{key}}}}}");
                        let mut note = note;
                        match apply_text(next) {
                            Ok(()) => note.set(String::new()),
                            Err(e) => note.set(e),
                        }
                    },
                }
            }
            button {
                r#type: "button",
                id: "insp-text-manage-variables",
                class: "text-button",
                onclick: move |_| crate::shell::show_variables(),
                "Manage variables"
            }
        }
        Fold { id: "insp-text-style", title: "Font", class: "edit",
            crate::inspector::fields::SelectField {
                id: "insp-text-font",
                label: "Font",
                value: font.trim().to_string(),
                options: crate::text_style::font_options(&font),
                on_select: move |value: String| change_props(editor, note, index, printer_dpi, false, |p| {
                    if let ElementProps::Text { font, .. } = p {
                        *font = Some(value.trim().to_string()).filter(|s| !s.is_empty());
                    }
                }),
            }
            TextStyleControls { editor, index, printer_dpi }
            div { class: "insp-grid2",
                crate::inspector::fields::SelectField {
                    id: "insp-text-align",
                    label: "Align",
                    value: align_key(align).to_string(),
                    options: opts(&[("left", "Left"), ("center", "Centre"), ("right", "Right"), ("justify", "Justify")]),
                    on_select: move |v: String| change_props(editor, note, index, printer_dpi, false, |p| {
                        if let ElementProps::Text { align, .. } = p { *align = align_from(&v) }
                    }),
                }
                crate::inspector::fields::SelectField {
                    id: "insp-text-valign",
                    label: "Vertical align",
                    value: valign_key(valign).to_string(),
                    options: opts(&[("top", "Top"), ("middle", "Middle"), ("bottom", "Bottom")]),
                    on_select: move |v: String| change_props(editor, note, index, printer_dpi, false, |p| {
                        if let ElementProps::Text { valign, .. } = p { *valign = valign_from(&v) }
                    }),
                }
            }
            div { class: "insp-grid2",
                NumberField {
                    id: "insp-text-spacing",
                    label: "Line spacing",
                    value: Some(line_spacing),
                    step: 0.1,
                    min: 0.5,
                    max: 5.0,
                    slider_max: Some(3.0),
                    hint: "A factor: 1 is the normal line height.",
                    on_value: move |v: f64| change_props(editor, note, index, printer_dpi, false, |p| {
                        if let ElementProps::Text { line_spacing, .. } = p { *line_spacing = v as f32 }
                    }),
                }
            }
        }
        Fold { id: "insp-text-fit-block", title: "Fit", class: "edit",
            crate::inspector::fields::SegmentedField {
                id: "insp-text-fit",
                label: "When the text is too long",
                value: fit_key(fit).to_string(),
                options: opts(&[("wrap", "Wrap"), ("shrink", "Shrink"), ("clip", "Cut off"), ("none", "Leave")]),
                hint: "Wrap lines inside the box; Shrink makes long text smaller instead of cutting it.",
                on_select: move |v: String| change_props(editor, note, index, printer_dpi, false, |p| {
                    if let ElementProps::Text { fit, .. } = p { *fit = fit_from(&v) }
                }),
            }
            crate::inspector::fields::CheckField {
                id: "insp-text-invert",
                label: "White text on black",
                checked: invert,
                on_toggle: move |c: bool| change_props(editor, note, index, printer_dpi, false, |p| {
                    if let ElementProps::Text { invert, .. } = p { *invert = c }
                }),
            }
            p { class: "field-hint", "Text size is limited to {max_pt:.0} pt by the label resolution." }
        }
    }
}

#[cfg(test)]
mod hint_tests {
    use super::*;

    /// The hint names the menu that holds Edit variables in this build.
    #[test]
    fn the_no_variables_hint_names_the_menu_of_this_build() {
        if cfg!(feature = "native-api") {
            assert!(NO_VARIABLES_HINT.contains("Automations > Edit variables"));
        } else {
            assert!(NO_VARIABLES_HINT.contains("from the Label data menu"));
            assert!(!NO_VARIABLES_HINT.contains("Automations"));
        }
    }
}
