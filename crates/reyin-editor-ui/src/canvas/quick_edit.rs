//! Contextual controls for the single selected element, anchored off its frame.

use dioxus::prelude::*;
use reyin_editor_core::{Editor, ElementProps, MAX_TABLE_SIDE};
use reyin_model::ids::DocumentId;
use reyin_model::label::{Element as LabelElement, ImageFit};

use crate::inspector::fields::{NumberField, SelectField, TextAreaField, ValueField, mm_to_um};
use crate::inspector::{date_counter::DATE_PRESETS, qr, refusal, table};
use crate::props_panel::{report, try_change_props, try_element_with_settle, um_to_mm};

#[derive(Clone, PartialEq)]
struct Target {
    editor: Signal<Editor>,
    document: DocumentId,
    id: String,
    printer_dpi: Option<u16>,
}

impl Target {
    fn index(&self, allow_locked: bool) -> Result<usize, String> {
        let ed = self.editor.peek();
        let doc = ed.document();
        if doc.id == self.document
            && let Some(index) = doc
                .elements
                .iter()
                .position(|el| el.common().id == self.id && (allow_locked || !el.common().locked))
        {
            return Ok(index);
        }
        Err("The selected layer changed or is locked".into())
    }

    fn change(&self, grow: bool, change: impl FnOnce(&mut ElementProps)) -> Result<(), String> {
        try_change_props(
            self.editor,
            self.index(false)?,
            self.printer_dpi,
            grow,
            change,
        )
    }
}

#[component]
pub(super) fn QuickEditor(
    mut editor: Signal<Editor>,
    index: usize,
    printer_dpi: Option<u16>,
    zoom: f64,
) -> Element {
    let mut note = use_signal(String::new);
    let (target, element) = {
        let ed = editor.read();
        let doc = ed.document();
        let Some(element) = doc.elements.get(index).cloned() else {
            return rsx! {};
        };
        let target = Target {
            editor,
            document: doc.id,
            id: element.common().id.clone(),
            printer_dpi,
        };
        (target, element)
    };
    let name = crate::layers_panel::kind_name(&element);
    let fold = crate::inspector::content_fold(&element);
    let locked = element.common().locked;
    let tools = if locked {
        rsx! {
            button { r#type: "button", onclick: move |_| {
                if let Ok(index) = target.index(true) {
                    crate::actions::props::toggle_locked(&mut editor.write(), index);
                }
            }, "Unlock" }
        }
    } else {
        match element {
            LabelElement::Text(text) => {
                // A text that is just a variable is edited through its value; words
                // around a variable stay typeable, with the value one click away.
                let ed = editor.read();
                let alone = crate::variables::values_of_text(&ed, &text.text);
                let shown = crate::variables::values_in_text(&ed, &text.text);
                let value_key = shown.first().cloned();
                let value_target = target.clone();
                rsx! {
                    if alone.is_empty() {
                        button { r#type: "button", onclick: move |_| {
                            if target.index(false).is_ok() {
                                *super::TEXT_EDIT.write() = Some(target.id.clone());
                            }
                        }, "Edit text" }
                    }
                    if let Some(key) = value_key {
                        button { r#type: "button", onclick: move |_| {
                            if value_target.index(false).is_ok() {
                                crate::variables::show_value(&key);
                            }
                        }, "Change the value" }
                    }
                }
            }
            LabelElement::Barcode(barcode) => rsx! {
                ValueField { id: "quick-code-data", label: "Barcode data", value: barcode.data,
                    on_commit: move |value: String| target.change(true, |props| {
                        if let ElementProps::Barcode { data, .. } = props { *data = value; }
                    }).map_err(refusal),
                }
            },
            LabelElement::Qr(qr) => {
                if let Some(content) = qr::qr_content(&qr.payload) {
                    rsx! {
                        TextAreaField { id: "quick-qr-content", label: "QR content", value: content,
                            on_apply: move |value: String| {
                                let payload = qr::qr_payload(&value).ok_or_else(|| "Type some text or a full web address".to_string());
                                let index = target.index(false).map_err(refusal)?;
                                let result = editor.write().update_qr(index, Some(payload.map_err(refusal)?), None, printer_dpi);
                                note.set(qr::qr_fit_message(&result));
                                result.map(|_| ()).map_err(refusal)
                            },
                        }
                    }
                } else {
                    rsx! { button { r#type: "button", onclick: move |_| crate::reveal_element_properties(fold), "QR settings" } }
                }
            }
            LabelElement::Matrix2d(matrix) => rsx! {
                ValueField { id: "quick-code-data", label: "Code data", value: matrix.data.clone(),
                    on_commit: move |value: String| {
                        let index = target.index(false).map_err(refusal)?;
                        let Some(LabelElement::Matrix2d(mut current)) = editor.peek().document().elements.get(index).cloned() else { return Ok(()); };
                        current.data = value;
                        try_element_with_settle(editor, index, LabelElement::Matrix2d(current), printer_dpi).map_err(refusal)
                    },
                }
            },
            LabelElement::Line(line) => {
                rsx! { Thickness { target, note, mm: um_to_mm(line.thickness_um) } }
            }
            LabelElement::Rect(rect) => {
                rsx! { Thickness { target, note, mm: um_to_mm(rect.stroke_um) } }
            }
            LabelElement::Ellipse(ellipse) => {
                rsx! { Thickness { target, note, mm: um_to_mm(ellipse.stroke_um) } }
            }
            LabelElement::Date(date) => {
                let mut options = DATE_PRESETS
                    .iter()
                    .map(|(v, name)| (v.to_string(), name.to_string()))
                    .collect::<Vec<_>>();
                if !options.iter().any(|(v, _)| v == &date.format) {
                    options.insert(0, (date.format.clone(), date.format.clone()));
                }
                rsx! {
                    SelectField { id: "quick-date-format", label: "Date format", value: date.format, options,
                        on_select: move |value: String| report(&mut note, target.change(false, |props| {
                            if let ElementProps::Date { format, .. } = props { *format = value; }
                        })),
                    }
                }
            }
            LabelElement::Counter(counter) => rsx! {
                ValueField { id: "quick-counter-start", label: "Start at", value: counter.start.to_string(),
                    on_commit: move |value: String| {
                        let start = value.trim().parse::<i64>().map_err(|_| refusal("Enter a whole number"))?;
                        target.change(false, |props| {
                            if let ElementProps::Counter { start: field, .. } = props { *field = start; }
                        }).map_err(refusal)
                    },
                }
            },
            LabelElement::Table(model) => {
                rsx! { TableTools { target, note, n_rows: model.rows.len(), has_header: table::has_header(&model.rows) } }
            }
            LabelElement::Image(image) => {
                let value = match image.fit {
                    ImageFit::Contain => "contain",
                    ImageFit::Cover => "cover",
                    ImageFit::Stretch => "stretch",
                };
                let options = [
                    ("contain", "Fit inside"),
                    ("cover", "Fill and crop"),
                    ("stretch", "Stretch"),
                ]
                .map(|(key, label)| (key.to_string(), label.to_string()))
                .to_vec();
                rsx! {
                    SelectField { id: "quick-image-fit", label: "Image fit", value: value.to_string(), options,
                        on_select: move |value: String| {
                            let Ok(index) = target.index(false) else { return; };
                            let Some(LabelElement::Image(mut current)) = editor.peek().document().elements.get(index).cloned() else { return; };
                            current.fit = match value.as_str() {
                                "cover" => ImageFit::Cover,
                                "stretch" => ImageFit::Stretch,
                                _ => ImageFit::Contain,
                            };
                            report(&mut note, try_element_with_settle(editor, index, LabelElement::Image(current), printer_dpi));
                        },
                    }
                }
            }
            LabelElement::Group(_) => rsx! {
                button { r#type: "button", onclick: move |_| {
                    *crate::shell::LAYERS_OPEN.write() = true;
                    crate::panel_dock::reveal_location(crate::panel_dock::Panel::Layers.location());
                }, "Layers" }
            },
            LabelElement::RawPassthrough(_) => rsx! {
                button { r#type: "button", onclick: move |_| {
                    if let Ok(index) = target.index(false) {
                        crate::actions::props::toggle_hidden(&mut editor.write(), index);
                    }
                }, "Hide commands" }
            },
            _ => rsx! {},
        }
    };
    rsx! {
        div {
            id: "canvas-quick-editor", class: "canvas-quick-editor",
            role: "group", "aria-label": "Quick edit {name}",
            "data-inverse-zoom": "{1.0 / zoom.max(0.01)}",
            onmounted: move |_| { let _ = super::canvas_dom(super::CanvasDom::PlaceQuickEditor); },
            onmousedown: move |e| e.stop_propagation(),
            onmouseup: move |e| e.stop_propagation(),
            onpointerdown: move |e| e.stop_propagation(),
            onpointermove: move |e| e.stop_propagation(),
            onpointerup: move |e| e.stop_propagation(),
            oncontextmenu: move |e| e.stop_propagation(),
            ondoubleclick: move |e| e.stop_propagation(),
            onwheel: move |e| e.stop_propagation(),
            onkeydown: move |e| {
                let modifiers = e.modifiers();
                let command = modifiers.meta() || modifiers.ctrl();
                let key = e.key().to_string().to_ascii_lowercase();
                // Save, open and print always reach the app. Undo and redo do too
                // unless a text box or list inside the toolbar holds the focus.
                let history = matches!(key.as_str(), "z" | "y") && !*crate::actions::TEXT_EDITING.peek();
                if !e.data().is_composing() && command
                    && (matches!(key.as_str(), "s" | "o" | "p") || history) {
                    return;
                }
                e.stop_propagation();
                if e.key() == Key::Escape && !e.data().is_composing() {
                    e.prevent_default();
                    super::focus_canvas();
                }
            },
            div { class: "canvas-quick-tools", {tools} }
            button {
                class: "small quick-properties", r#type: "button",
                title: "Open Element Properties", "aria-label": "Open Element Properties",
                onclick: move |_| crate::reveal_element_properties(fold), "…"
            }
            if !note().is_empty() {
                p { class: "field-hint", role: "status", "{note}" }
            }
        }
    }
}

#[component]
fn Thickness(target: Target, mut note: Signal<String>, mm: f64) -> Element {
    rsx! {
        NumberField { id: "quick-thickness", label: "Thickness", value: Some(mm),
            step: 0.05, min: 0.05, max: 50.0, unit: "mm", slider_max: Some(3.0),
            on_value: move |value: f64| report(&mut note, target.change(false, |props| {
                match props {
                    ElementProps::Line { thickness_um, .. } => *thickness_um = mm_to_um(value),
                    ElementProps::Rect { stroke_um, .. } | ElementProps::Ellipse { stroke_um, .. } => {
                        *stroke_um = mm_to_um(value);
                    }
                    _ => {}
                }
            })),
        }
    }
}

#[component]
fn TableTools(
    target: Target,
    mut note: Signal<String>,
    n_rows: usize,
    has_header: bool,
) -> Element {
    enum TableAction {
        AddRow,
        RemoveRow,
        AddHeader,
        Variable(String),
    }
    let mut variable_revision = use_signal(|| 0u64);
    let mut chosen = use_signal(String::new);
    let variables = target.editor.read().document().variables.clone();
    let run = use_callback(move |op: TableAction| {
        let result = (|| -> Result<(), String> {
            let index = target.index(false)?;
            let (mut next, valid_variable) = {
                let editor = target.editor.peek();
                let doc = editor.document();
                let Some(LabelElement::Table(current)) = doc.elements.get(index) else {
                    return Ok(());
                };
                let valid_variable = match &op {
                    TableAction::Variable(key) => doc.variables.iter().any(|var| var.key == *key),
                    _ => true,
                };
                (current.clone(), valid_variable)
            };
            if !valid_variable {
                return Err("the variable is no longer defined".into());
            }
            let last = next.rows.len().saturating_sub(1);
            match op {
                TableAction::AddRow
                    if next.rows.len() < MAX_TABLE_SIDE && !next.columns.is_empty() =>
                {
                    table::add_row(&next.columns, &mut next.rows, last)
                }
                TableAction::RemoveRow if next.rows.len() > 1 => {
                    table::remove_row(&mut next.rows, last)
                }
                TableAction::AddHeader
                    if !table::has_header(&next.rows)
                        && next.rows.len() < MAX_TABLE_SIDE
                        && !next.columns.is_empty() =>
                {
                    table::add_header(&next.columns, &mut next.rows)
                }
                TableAction::Variable(key) => {
                    if !table::add_variable(&next.columns, &mut next.rows, &key) {
                        return Err("the table has no empty data cells".into());
                    }
                }
                _ => return Ok(()),
            }
            try_element_with_settle(
                target.editor,
                index,
                LabelElement::Table(next),
                target.printer_dpi,
            )
        })();
        report(&mut note, result);
    });
    rsx! {
        div { class: "quick-table-buttons",
            button { r#type: "button", disabled: n_rows >= MAX_TABLE_SIDE,
                onclick: move |_| run.call(TableAction::AddRow), "+ Row" }
            button { r#type: "button", disabled: n_rows <= 1, title: "Remove the last row",
                onclick: move |_| run.call(TableAction::RemoveRow), "− Row" }
            button { r#type: "button", disabled: has_header || n_rows >= MAX_TABLE_SIDE,
                onclick: move |_| run.call(TableAction::AddHeader), "+ Header" }
        }
        if !variables.is_empty() {
            select {
                key: "{variable_revision}", "aria-label": "Variable to insert in the table",
                value: "",
                onchange: move |e| chosen.set(e.value()),
                option { value: "", "Insert variable…" }
                for variable in variables {
                    option { key: "{variable.key}", value: "{variable.key}", "{variable.label}" }
                }
            }
            button { r#type: "button", disabled: chosen().is_empty(),
                title: "Insert the chosen variable in the first empty cell",
                onclick: move |_| {
                    let key = chosen();
                    if !key.is_empty() {
                        run.call(TableAction::Variable(key));
                        chosen.set(String::new());
                        variable_revision += 1;
                    }
                }, "Insert" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the quick tools of the text `id` say, on the real label of the canvas tests.
    fn tools(id: &str) -> String {
        #[component]
        fn App(id: String) -> Element {
            let editor = use_signal(super::super::tests::variable_texts_editor);
            let index = editor
                .read()
                .document()
                .elements
                .iter()
                .position(|e| e.common().id == id)
                .expect("the element");
            rsx! { QuickEditor { editor, index, printer_dpi: None, zoom: 1.0 } }
        }
        let mut dom = VirtualDom::new_with_props(App, AppProps { id: id.into() });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn a_lone_variable_offers_its_value_and_words_offer_both() {
        let lone = tools("lone");
        assert!(lone.contains("Change the value"), "{lone}");
        assert!(!lone.contains("Edit text"), "{lone}");
        let words = tools("words");
        assert!(
            words.contains("Change the value") && words.contains("Edit text"),
            "{words}"
        );
        for id in ["plain", "secret", "undeclared"] {
            let html = tools(id);
            assert!(
                html.contains("Edit text") && !html.contains("Change the value"),
                "{id}: {html}"
            );
        }
    }
}
