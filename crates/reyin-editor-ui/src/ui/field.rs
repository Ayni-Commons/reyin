//! Form fields: a visible label, a control,
//! an optional hint and an optional error. Errors are text + icon + border and
//! are associated with the field through aria-describedby and aria-invalid; a
//! placeholder is never the only label.

use super::icons::Alert;
use dioxus::prelude::*;

/// The control id for a field id.
pub(crate) fn control_dom_id(id: &str) -> String {
    format!("{id}-control")
}

/// The hint and error ids for a field id.
pub(crate) fn hint_dom_id(id: &str) -> String {
    format!("{id}-hint")
}

pub(crate) fn error_dom_id(id: &str) -> String {
    format!("{id}-error")
}

/// The aria-describedby value for a field: the hint, the error, or both.
pub(crate) fn described_by(id: &str, has_hint: bool, has_error: bool) -> Option<String> {
    match (has_hint, has_error) {
        (true, true) => Some(format!("{} {}", hint_dom_id(id), error_dom_id(id))),
        (true, false) => Some(hint_dom_id(id)),
        (false, true) => Some(error_dom_id(id)),
        (false, false) => None,
    }
}

/// The keyboard step a number input owns: ArrowUp/ArrowDown step the value.
pub(crate) fn stepper_key(key: &str) -> Option<i32> {
    match key {
        "ArrowUp" => Some(1),
        "ArrowDown" => Some(-1),
        _ => None,
    }
}

/// The visible label for a field.
#[component]
fn FieldLabel(id: String, label: String, #[props(default = false)] required: bool) -> Element {
    let control = control_dom_id(&id);
    rsx! {
        label { r#for: "{control}", class: "field-label",
            "{label}"
            if required {
                span { class: "field-required", "aria-hidden": "true", " *" }
            }
        }
    }
}

/// The hint/error rows below a control.
#[component]
fn FieldMessages(id: String, hint: String, error: String) -> Element {
    rsx! {
        if !hint.is_empty() {
            p { id: "{hint_dom_id(&id)}", class: "field-hint", "{hint}" }
        }
        if !error.is_empty() {
            p { id: "{error_dom_id(&id)}", class: "field-hint error", role: "alert",
                Alert {}
                span { "{error}" }
            }
        }
    }
}

/// A single-line text or number input.
#[component]
pub(crate) fn TextField(
    id: String,
    label: String,
    value: String,
    on_input: EventHandler<String>,
    #[props(default)] on_change: Option<EventHandler<String>>,
    #[props(default)] hint: String,
    #[props(default)] error: String,
    #[props(default)] unit: String,
    #[props(default)] input_type: String,
    #[props(default)] placeholder: String,
    #[props(default = false)] disabled: bool,
    #[props(default = false)] required: bool,
) -> Element {
    let control = control_dom_id(&id);
    let described = described_by(&id, !hint.is_empty(), !error.is_empty());
    let invalid = !error.is_empty();
    let kind = if input_type.is_empty() {
        "text".to_string()
    } else {
        input_type.clone()
    };
    rsx! {
        div { class: "field",
            FieldLabel { id: id.clone(), label, required }
            span { class: "field-control",
                input {
                    id: "{control}",
                    r#type: "{kind}",
                    value: "{value}",
                    placeholder: "{placeholder}",
                    disabled,
                    required,
                    "aria-invalid": "{invalid}",
                    "aria-describedby": described,
                    oninput: move |e| on_input.call(e.value()),
                    onchange: move |e| if let Some(h) = on_change { h.call(e.value()) },
                }
                if !unit.is_empty() {
                    span { class: "field-unit", "{unit}" }
                }
            }
            FieldMessages { id: id.clone(), hint, error }
        }
    }
}

/// A number input with minus/plus buttons (28 x 28) and the unit inside the row.
#[component]
pub(crate) fn Stepper(
    id: String,
    label: String,
    value: String,
    on_input: EventHandler<String>,
    on_step: EventHandler<i32>,
    #[props(default)] hint: String,
    #[props(default)] error: String,
    #[props(default)] unit: String,
    #[props(default = false)] disabled: bool,
) -> Element {
    let control = control_dom_id(&id);
    let described = described_by(&id, !hint.is_empty(), !error.is_empty());
    let invalid = !error.is_empty();
    rsx! {
        div { class: "field",
            FieldLabel { id: id.clone(), label: label.clone() }
            span { class: "field-control stepper-control",
                button {
                    r#type: "button",
                    class: "step-button",
                    disabled,
                    "aria-label": "Decrease {label}",
                    onclick: move |_| on_step.call(-1),
                    "−"
                }
                span { class: "step-input",
                    input {
                        id: "{control}",
                        r#type: "number",
                        value: "{value}",
                        disabled,
                        "aria-invalid": "{invalid}",
                        "aria-describedby": described,
                        oninput: move |e| on_input.call(e.value()),
                        onkeydown: move |e| {
                            if let Some(delta) = stepper_key(&e.key().to_string()) {
                                e.prevent_default();
                                on_step.call(delta);
                            }
                        },
                    }
                    if !unit.is_empty() {
                        span { class: "field-unit", "{unit}" }
                    }
                }
                button {
                    r#type: "button",
                    class: "step-button",
                    disabled,
                    "aria-label": "Increase {label}",
                    onclick: move |_| on_step.call(1),
                    "+"
                }
            }
            FieldMessages { id: id.clone(), hint, error }
        }
    }
}

/// A native select with the label above and the current value shown by the
/// platform control.
#[component]
pub(crate) fn SelectField(
    id: String,
    label: String,
    value: String,
    options: Vec<(String, String)>,
    on_select: EventHandler<String>,
    #[props(default)] hint: String,
    #[props(default)] error: String,
    #[props(default = false)] disabled: bool,
) -> Element {
    let control = control_dom_id(&id);
    let described = described_by(&id, !hint.is_empty(), !error.is_empty());
    let invalid = !error.is_empty();
    rsx! {
        div { class: "field",
            FieldLabel { id: id.clone(), label }
            select {
                id: "{control}",
                value: "{value}",
                disabled,
                "aria-invalid": "{invalid}",
                "aria-describedby": described,
                onchange: move |e| on_select.call(e.value()),
                for (option_value, option_label) in options {
                    option { value: "{option_value}", selected: value == option_value, "{option_label}" }
                }
            }
            FieldMessages { id: id.clone(), hint, error }
        }
    }
}

/// A checkbox with a clickable label; the focus ring is on the box.
#[component]
pub(crate) fn CheckField(
    id: String,
    label: String,
    checked: bool,
    on_toggle: EventHandler<bool>,
    #[props(default)] hint: String,
) -> Element {
    let control = control_dom_id(&id);
    let described = described_by(&id, !hint.is_empty(), false);
    rsx! {
        div { class: "field check-field",
            label { class: "check-label",
                input {
                    id: "{control}",
                    r#type: "checkbox",
                    checked,
                    "aria-describedby": described,
                    onchange: move |e| on_toggle.call(e.checked()),
                }
                span { "{label}" }
            }
            FieldMessages { id: id.clone(), hint, error: String::new() }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn described_by_points_at_the_visible_messages_only() {
        assert_eq!(described_by("width", false, false), None);
        assert_eq!(
            described_by("width", true, false).as_deref(),
            Some("width-hint")
        );
        assert_eq!(
            described_by("width", false, true).as_deref(),
            Some("width-error")
        );
        assert_eq!(
            described_by("width", true, true).as_deref(),
            Some("width-hint width-error")
        );
        assert_eq!(control_dom_id("width"), "width-control");
    }

    #[test]
    fn arrow_keys_step_the_number_field() {
        assert_eq!(stepper_key("ArrowUp"), Some(1));
        assert_eq!(stepper_key("ArrowDown"), Some(-1));
        assert_eq!(stepper_key("Enter"), None);
    }

    #[test]
    fn every_field_mounts_with_a_label_hint_and_error() {
        fn app() -> Element {
            let mut text = use_signal(|| "62".to_string());
            let mut checked = use_signal(|| true);
            rsx! {
                TextField {
                    id: "width", label: "Width", value: text(),
                    on_input: move |v| text.set(v),
                    hint: "Label size in millimetres",
                    error: "Must be between 5 and 300",
                    unit: "mm",
                }
                Stepper {
                    id: "length", label: "Length", value: "29".to_string(),
                    on_input: move |_| {}, on_step: move |_| {},
                    unit: "mm",
                }
                SelectField {
                    id: "dpi", label: "Resolution", value: "203".to_string(),
                    options: vec![("203".to_string(), "203 dpi".to_string()), ("300".to_string(), "300 dpi".to_string())],
                    on_select: move |_| {},
                }
                CheckField {
                    id: "bold", label: "Bold", checked: checked(),
                    on_toggle: move |v| checked.set(v),
                }
                TextField {
                    id: "disabled", label: "Disabled", value: String::new(),
                    on_input: move |_| {}, disabled: true,
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
