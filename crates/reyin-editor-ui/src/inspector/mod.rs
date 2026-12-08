//! The Inspector and element editing.
//!
//! The shell mounts `PropertiesPane` as the Properties pane body (lib.rs
//! `ElementInspector`). It shows the label state when nothing is selected,
//! one element's grouped fields, or the common fields of a multi-selection.
//! Fields are split by kind so the matrix cannot hide a field in one file.

use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_model::label::Element as LabelElement;

use crate::actions;
use crate::inspector::fields::FieldLock;

pub(crate) mod barcode;
pub(crate) mod date_counter;
pub(crate) mod empty;
pub(crate) mod fields;
pub(crate) mod label;
pub(crate) mod layout;
pub(crate) mod qr;
pub(crate) mod selection;
pub(crate) mod shape;
pub(crate) mod style_presets;
pub(crate) mod table;
pub(crate) mod text;
pub(crate) mod title_menu;

/// Notes starting with this are shown as errors (the previous value is kept).
pub(crate) const NOT_APPLIED: &str = "Not applied";

/// The one place the Inspector states how fields apply (Rule 4).
pub(crate) const APPLY_RULE: &str =
    "Changes apply when you leave a field or press Enter. Each one is a single Undo step.";

/// Format a refusal for an inline field error or the pane note.
pub(crate) fn refusal(message: impl std::fmt::Display) -> String {
    format!("{NOT_APPLIED}: {message}.")
}

/// The fold that holds the editable content of an element kind, if it has one.
/// A canvas double-click on anything but text opens the Inspector there.
pub(crate) fn content_fold(element: &LabelElement) -> Option<&'static str> {
    match element {
        LabelElement::Text(_) => Some("insp-text"),
        LabelElement::Qr(_) => Some("insp-qr"),
        LabelElement::Barcode(_) => Some("insp-barcode"),
        LabelElement::Date(_) => Some("insp-date"),
        LabelElement::Counter(_) => Some("insp-counter"),
        LabelElement::Table(_) => Some("insp-table"),
        LabelElement::Rect(_) | LabelElement::Ellipse(_) => Some("insp-shape"),
        LabelElement::Line(_) => Some("insp-line"),
        // A picture, a group, a 2D code or raw printer commands have no editable
        // content section: the Inspector still opens, at its top.
        LabelElement::Image(_)
        | LabelElement::Group(_)
        | LabelElement::Matrix2d(_)
        | LabelElement::RawPassthrough(_) => None,
        // The enum is non-exhaustive: a kind added later starts with no content
        // section, and the Inspector still opens at its top.
        _ => None,
    }
}

/// The Properties pane body: resolves the shell selection (plus a published
/// multi-selection) and draws the Inspector.
#[component]
pub(crate) fn PropertiesPane(
    editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    view: Memo<crate::canvas::PreviewView>,
) -> Element {
    let indices = {
        let ed = editor.read();
        selection::valid(&ed, &selection::effective(selected()))
    };
    // Editing stays with the primary element; say so when others are selected too.
    let also_selected = selection::selected_beyond_primary(
        selected(),
        &crate::canvas::selection::SELECTION().indices(),
    );
    // A published multi-selection that no longer addresses elements (delete,
    // undo that shortened the label) is dropped here; the canvas and the layers panel also call
    // clear_multi on undo/redo of their own selection.
    use_effect(move || {
        if selection::published().is_empty() {
            return;
        }
        // Delete and undo/redo clear the shell selection; a published
        // multi-selection must never outlive it (indices can shift under undo).
        if selected().is_none()
            || selection::valid(&editor.read(), &selection::published()).is_empty()
        {
            selection::clear_multi();
        }
    });
    let warnings = view.read().warnings.clone();
    rsx! {
        if let Some(total) = also_selected {
            p { class: "field-hint", role: "status", "Editing 1 of {total} selected elements: the one shown below." }
        }
        InspectorBody { editor, selected, indices, warnings }
    }
}

/// The Inspector body, mountable directly with an explicit selection (tests,
/// and the canvas and layers panel once they publish a multi-selection).
#[component]
pub(crate) fn InspectorBody(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
    indices: Vec<usize>,
    warnings: Vec<reyin_render::LayoutWarning>,
) -> Element {
    let printer_dpi = try_consume_context::<crate::PrinterDpi>().and_then(|p| *p.0.peek());
    let len = editor.read().document().elements.len();
    let indices: Vec<usize> = {
        let mut set: Vec<usize> = indices.iter().copied().filter(|i| *i < len).collect();
        set.sort_unstable();
        set.dedup();
        set
    };
    let state = {
        let ed = editor.read();
        selection::lock_state(&ed, &indices)
    };
    let mut field_lock = use_signal(|| state.any_locked);
    use_context_provider(move || FieldLock(field_lock));
    if *field_lock.peek() != state.any_locked {
        field_lock.set(state.any_locked);
    }
    let mut note = use_signal(String::new);
    if indices.is_empty() {
        return rsx! {
            p { class: "hint", "Select an element to edit its properties." }
        };
    }
    let single = indices.len() == 1;
    let header: Vec<(&'static str, String)> = {
        let ed = editor.read();
        indices
            .iter()
            .filter_map(|i| ed.document().elements.get(*i))
            .map(|e| (crate::layers_panel::kind_name(e), e.common().id.clone()))
            .collect()
    };
    let kinds: Vec<&'static str> = header.iter().map(|(k, _)| *k).collect();
    let same_kind = kinds.windows(2).all(|w| w[0] == w[1]);
    let index = indices[0];
    let selected_names = header
        .iter()
        .map(|(_, id)| id.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    // Dynamic strings so the state's explanation is a live text node (tests and
    // screen readers get the same words).
    let lock_text = if state.all_locked {
        "Locked. This layer is locked and read-only (D-06). Unlock it to change it, or keep editing in Layers.".to_string()
    } else {
        format!(
            "{} of {} selected layers are locked; editing is disabled until they are unlocked.",
            state.locked_count,
            indices.len()
        )
    };
    let hidden_text =
        "Hidden — it will not print. Show it to see it on the label and include it in the print."
            .to_string();
    let unlock_label = "Unlock selected".to_string();
    let show_label = "Show selected".to_string();
    rsx! {
        // Keyed by the selection: switching elements starts every field fresh
        // (local typed text must never leak from the previous element).
        div { key: "{indices:?}", class: "inspector-properties",
            div { class: "insp-header",
                div { class: "insp-title",
                    p { class: "selected-name",
                        span { class: "badge", if single { "{kinds[0]}" } else { "{indices.len()} elements" } }
                        if single {
                            " {header[0].1}"
                        } else {
                            " {selected_names}"
                        }
                    }
                    title_menu::TitleMenu { editor, selected, indices: indices.clone(), note }
                }
                if !single {
                    if same_kind {
                        p { class: "field-hint", "Common fields apply to every selected element; a Mixed value shows where they differ." }
                    } else {
                        p { class: "field-hint", "Mixed kinds: position, size, arrange and delete apply to all. Select elements of one kind to edit Content and Style." }
                    }
                }
            }
            if state.any_locked {
                div { id: "insp-lock-notice", class: "insp-notice warn",
                    p { "{lock_text}" }
                    div { class: "insp-row",
                        button {
                            r#type: "button",
                            onclick: {
                                let indices = indices.clone();
                                move |_| {
                                    let mut ed = editor.write();
                                    match actions::props::set_locked_all(&mut ed, &indices, false) {
                                        Ok(_) => note.set(String::new()),
                                        Err(e) => note.set(refusal(e)),
                                    }
                                }
                            },
                            "{unlock_label}"
                        }
                    }
                }
            }
            if state.any_hidden {
                div { id: "insp-hidden-notice", class: "insp-notice hidden-notice",
                    p { "{hidden_text}" }
                    div { class: "insp-row",
                        button {
                            r#type: "button",
                            onclick: {
                                let indices = indices.clone();
                                move |_| {
                                    let mut ed = editor.write();
                                    match actions::props::set_hidden_all(&mut ed, &indices, false) {
                                        Ok(_) => note.set(String::new()),
                                        Err(e) => note.set(refusal(e)),
                                    }
                                }
                            },
                            "{show_label}"
                        }
                    }
                }
            }
            // Locked layers are read-only: the fieldset disables every control in
            // one place (fields kept showing their values, D-06).
            fieldset { id: "insp-fields", class: "insp-fields", disabled: state.any_locked, "aria-describedby": "insp-apply-rule",
            p { id: "insp-apply-rule", class: "sr-only", "{APPLY_RULE}" }
            if !single {
                layout::AlignGroup { editor, indices: indices.clone(), note }
            }
            if single {
                if kinds[0] == "Text" {
                    text::TextSettings { editor, index, note, printer_dpi }
                } else if kinds[0] == "QR code" {
                    qr::QrSettings { editor, index, note, printer_dpi, warnings }
                } else if kinds[0] == "Barcode" {
                    barcode::BarcodeSettings { editor, index, note, printer_dpi }
                } else if kinds[0] == "Rectangle" || kinds[0] == "Ellipse" || kinds[0] == "Line" {
                    shape::ShapeSettings { editor, index, note }
                } else if kinds[0] == "Date" {
                    date_counter::DateSettings { editor, index, note, printer_dpi }
                } else if kinds[0] == "Counter" {
                    date_counter::CounterSettings { editor, index, note, printer_dpi }
                } else if kinds[0] == "Table" {
                    table::TableSettings { editor, index, note }
                } else if kinds[0] == "Image" {
                    p { class: "insp-notice", "Use Arrange to size and position the image, or remove it from Layers." }
                } else if kinds[0] == "Group" {
                    p { class: "insp-notice", "A group has no fields of its own: edit its member layers, or use Arrange to move, lock, hide or delete it." }
                } else if kinds[0] == "2D code" {
                    p { class: "insp-notice", "2D codes have no editable fields yet. Position and size, Arrange and Layers work." }
                } else if kinds[0] == "Printer code" {
                    p { class: "insp-notice", "Raw printer commands print as-is; there is nothing to edit." }
                } else {
                    p { class: "insp-notice", "This element has no editable fields yet." }
                }
                if kinds[0] == "Text" || kinds[0] == "Rectangle" || kinds[0] == "Ellipse" {
                    style_presets::StylePresetsRow { editor, indices: indices.clone(), note }
                }
            } else if same_kind && (kinds[0] == "Text" || kinds[0] == "Rectangle" || kinds[0] == "Ellipse") {
                style_presets::StylePresetsRow { editor, indices: indices.clone(), note }
            }
            layout::PositionAndSize { editor, indices: indices.clone(), note, printer_dpi }
            if single {
                layout::Arrange { editor, selected, indices: indices.clone(), note }
            }
            }
            if !note().is_empty() {
                p { class: "insp-note status bad", role: "alert", "{note}" }
            }
        }
    }
}
