//! Validated Inspector fields shared by every element kind.
//!
//! A field applies its value and shows the result. A typed value that cannot
//! apply (out of range, or refused by the editor/renderer) is shown inline as
//! "Not applied: …"; the previous value stays in the label and the box resyncs
//! from the label when it loses focus. `None` is a Mixed value in a
//! multi-selection; typing a value there applies it to every selected element.
//! Up/Down step number fields, Enter applies, Escape restores the current value.

use dioxus::prelude::*;
use std::{cell::RefCell, rc::Rc};

/// Text typed into a field and not applied yet. Read when the field is removed
/// (the selection changed before the blur could run) so the edit is not lost.
type Pending = Rc<RefCell<Option<String>>>;

/// Micrometres to millimetres.
pub(crate) fn um_to_mm(u: reyin_model::units::Um) -> f64 {
    f64::from(u.0) / 1000.0
}

/// Millimetres to micrometres (rounded).
pub(crate) fn mm_to_um(mm: f64) -> reyin_model::units::Um {
    reyin_model::units::Um((mm * 1000.0).round().clamp(-2.0e9, 2.0e9) as i32)
}

/// A number as shown in a field: no trailing zeros, at most 3 decimals.
pub(crate) fn fmt_num(v: f64) -> String {
    let s = format!("{:.3}", (v * 1000.0).round() / 1000.0);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Parse a typed number (comma or dot as the decimal mark).
pub(crate) fn parse_num(text: &str) -> Option<f64> {
    let v: f64 = text.trim().replace(',', ".").parse().ok()?;
    v.is_finite().then_some(v)
}

/// Check a typed number against a field's range.
pub(crate) fn check_range(value: f64, min: f64, max: f64, unit: &str) -> Result<f64, String> {
    if value < min || value > max {
        return Err(if unit.is_empty() {
            format!("Must be between {} and {}.", fmt_num(min), fmt_num(max))
        } else {
            format!(
                "Must be between {} and {} {}.",
                fmt_num(min),
                fmt_num(max),
                unit
            )
        });
    }
    Ok(value)
}

/// The next value of a step, rounded to 3 decimals and kept in range.
pub(crate) fn step_value(value: f64, step: f64, dir: i32, min: f64, max: f64) -> f64 {
    let next = value + step * f64::from(dir.signum());
    ((next.clamp(min, max)) * 1000.0).round() / 1000.0
}

/// The text a field shows: the value, or an empty box with a Mixed placeholder.
pub(crate) fn shown_value(value: Option<f64>) -> String {
    value.map(fmt_num).unwrap_or_default()
}

/// Lower-case the first letter so a range message reads after "Not applied: ".
trait LowerFirst {
    fn to_lowercase_first(&self) -> String;
}
impl LowerFirst for String {
    fn to_lowercase_first(&self) -> String {
        let mut c = self.chars();
        c.next()
            .map(|f| f.to_lowercase().collect::<String>() + c.as_str())
            .unwrap_or_default()
    }
}

/// What a typed number means for a field.
#[derive(Debug, PartialEq)]
pub(crate) enum NumberEdit {
    /// A new value to apply (one Undo step).
    Apply(f64),
    /// The text equals the current value: nothing to do, no Undo step.
    Unchanged,
    /// Not a number or out of range, with the reason shown under the field.
    Refused(String),
}

/// Decide what a typed number does; shared by blur and Enter.
pub(crate) fn resolve_number(
    text: &str,
    current: Option<f64>,
    min: f64,
    max: f64,
    unit: &str,
) -> NumberEdit {
    let Some(v) = parse_num(text) else {
        return NumberEdit::Refused("Not applied: type a number, for example 12.5.".to_string());
    };
    match check_range(v, min, max, unit) {
        Ok(v) if current.is_some_and(|c| (c - v).abs() < 0.0005) => NumberEdit::Unchanged,
        Ok(v) => NumberEdit::Apply(v),
        Err(e) => NumberEdit::Refused(format!("Not applied: {}", e.to_lowercase_first())),
    }
}

/// What a typed text means for a text field: apply it or leave it.
pub(crate) fn text_changed(typed: &str, current: &str) -> bool {
    typed != current
}

/// The error paragraph id for a field.
fn field_error_text(id: &str) -> String {
    format!("{id}-error")
}

/// The selected element's lock state, shared only by its descendant fields.
#[derive(Clone, Copy)]
pub(crate) struct FieldLock(pub Signal<bool>);

pub(crate) fn read_only() -> bool {
    try_consume_context::<FieldLock>().is_some_and(|state| (state.0)())
}

/// A native select with a label, hint/error and the Inspector read-only state.
#[component]
pub(crate) fn SelectField(
    id: String,
    label: String,
    value: String,
    options: Vec<(String, String)>,
    on_select: EventHandler<String>,
    #[props(default)] hint: String,
    #[props(default = false)] disabled: bool,
) -> Element {
    let disabled = disabled || read_only();
    rsx! {
        div { class: "field insp-field",
            label { r#for: "{id}", class: "field-label", "{label}" }
            select {
                id: "{id}",
                value: "{value}",
                disabled,
                onchange: move |e| on_select.call(e.value()),
                for (option_value, option_label) in options {
                    option { value: "{option_value}", selected: value == option_value, "{option_label}" }
                }
            }
            if !hint.is_empty() {
                p { class: "field-hint", "{hint}" }
            }
        }
    }
}

/// A segmented choice (one of a few short options shown side by side). Each
/// segment is a toggle button; the group carries the id and the name.
#[component]
pub(crate) fn SegmentedField(
    id: String,
    label: String,
    value: String,
    options: Vec<(String, String)>,
    on_select: EventHandler<String>,
    #[props(default)] hint: String,
    #[props(default = false)] disabled: bool,
) -> Element {
    let disabled = disabled || read_only();
    rsx! {
        div { class: "field insp-field",
            span { id: "{id}-label", class: "field-label", "{label}" }
            div { id: "{id}", class: "insp-segmented", role: "group", "aria-labelledby": "{id}-label",
                for (option_value, option_label) in options {
                    button {
                        key: "{option_value}",
                        r#type: "button",
                        class: if value == option_value { "on" } else { "" },
                        "aria-pressed": "{value == option_value}",
                        disabled,
                        onclick: {
                            let option_value = option_value.clone();
                            move |_| on_select.call(option_value.clone())
                        },
                        "{option_label}"
                    }
                }
            }
            if !hint.is_empty() {
                p { class: "field-hint", "{hint}" }
            }
        }
    }
}

/// One choice out of a few, as native radio buttons: a group the arrow keys move
/// through, which reads as "one of these" (a segmented toggle row can read as
/// separate switches). The group carries the id and the name.
#[component]
pub(crate) fn RadioField(
    id: String,
    label: String,
    value: String,
    options: Vec<(String, String)>,
    on_select: EventHandler<String>,
    #[props(default)] hint: String,
    #[props(default = false)] disabled: bool,
) -> Element {
    let disabled = disabled || read_only();
    rsx! {
        div { class: "field insp-field",
            span { id: "{id}-label", class: "field-label", "{label}" }
            div { id: "{id}", class: "insp-radios", role: "radiogroup", "aria-labelledby": "{id}-label",
                for (option_value, option_label) in options {
                    label { key: "{option_value}", class: "insp-radio",
                        input {
                            r#type: "radio",
                            name: "{id}",
                            value: "{option_value}",
                            checked: value == option_value,
                            disabled,
                            onchange: {
                                let option_value = option_value.clone();
                                move |_| on_select.call(option_value.clone())
                            },
                        }
                        span { "{option_label}" }
                    }
                }
            }
            if !hint.is_empty() {
                p { class: "field-hint", "{hint}" }
            }
        }
    }
}

/// A checkbox that also honours the Inspector read-only state.
#[component]
pub(crate) fn CheckField(
    id: String,
    label: String,
    checked: bool,
    on_toggle: EventHandler<bool>,
    #[props(default)] hint: String,
    #[props(default = false)] disabled: bool,
) -> Element {
    let disabled = disabled || read_only();
    rsx! {
        div { class: "field insp-field check-field",
            label { class: "field-label check-label",
                input {
                    id: "{id}",
                    r#type: "checkbox",
                    checked,
                    disabled,
                    onchange: move |e| on_toggle.call(e.checked()),
                }
                span { "{label}" }
            }
            if !hint.is_empty() {
                p { class: "field-hint", "{hint}" }
            }
        }
    }
}

/// A number field with a unit, steps, Mixed support and inline refusal text.
#[component]
pub(crate) fn NumberField(
    id: String,
    label: String,
    value: Option<f64>,
    step: f64,
    min: f64,
    max: f64,
    #[props(default)] unit: String,
    #[props(default)] hint: String,
    #[props(default = false)] disabled: bool,
    #[props(default)] slider_max: Option<f64>,
    on_value: EventHandler<f64>,
) -> Element {
    let disabled = disabled || read_only();
    let mut typed = use_signal(|| None::<String>);
    let mut error = use_signal(String::new);
    let mut focused = use_signal(|| false);
    let pending: Pending = use_hook(Default::default);
    {
        let pending = pending.clone();
        let (min, max, unit, first) = (min, max, unit.clone(), value);
        use_drop(move || {
            let text = pending.borrow_mut().take();
            if let Some(text) = text
                && !disabled
                && let NumberEdit::Apply(v) = resolve_number(&text, first, min, max, &unit)
            {
                on_value.call(v);
            }
        });
    }
    let mixed = value.is_none();
    let shown = typed().unwrap_or_else(|| shown_value(value));
    let err_id = field_error_text(&id);
    let commit_unit = unit.clone();
    let slider_pending = pending.clone();
    // Resync from the label whenever the value changes and the box is not focused
    // (a refused edit leaves the label unchanged, so the blur restores the value).
    use_effect(move || {
        let current = value;
        if !focused() {
            typed.set(None);
            if current.is_some() {
                error.set(String::new());
            }
        }
    });
    // Applies a typed value once: on blur and on Enter, never per keystroke, so
    // one edit is one Undo step. Returns true when the box can show the label's
    // value again (applied, unchanged), false when it was refused.
    let commit_pending = pending.clone();
    let commit = use_callback(move |text: String| -> bool {
        commit_pending.borrow_mut().take();
        match resolve_number(&text, value, min, max, &commit_unit) {
            NumberEdit::Apply(v) => {
                error.set(String::new());
                on_value.call(v);
                true
            }
            NumberEdit::Unchanged => {
                error.set(String::new());
                true
            }
            NumberEdit::Refused(message) => {
                error.set(message);
                false
            }
        }
    });

    rsx! {
        div { class: "field insp-field",
            label { r#for: "{id}", class: "field-label", "{label}" }
            span { class: "field-control insp-number",
                // Compact: no −/+ steppers. Arrow Up/Down still step the value.
                input {
                    id: "{id}",
                    r#type: "text",
                    inputmode: "decimal",
                    value: "{shown}",
                    placeholder: if mixed { "Mixed" } else { "" },
                    disabled,
                    "aria-invalid": "{!error().is_empty()}",
                    "aria-describedby": if error().is_empty() { None } else { Some(err_id.clone()) },
                    oninput: {
                        let pending = pending.clone();
                        move |e| {
                            *pending.borrow_mut() = Some(e.value());
                            typed.set(Some(e.value()));
                        }
                    },
                    onfocus: move |_| {
                        focused.set(true);
                        error.set(String::new());
                    },
                    onblur: move |_| {
                        focused.set(false);
                        if let Some(text) = typed() {
                            commit.call(text);
                        }
                        // The box shows the label's value again; a refusal stays
                        // under the field until the next edit.
                        typed.set(None);
                    },
                    onkeydown: move |e| {
                        if e.data().is_composing() {
                            e.stop_propagation();
                            return;
                        }
                        match e.key().to_string().as_str() {
                            "ArrowUp" => {
                                e.prevent_default();
                                if let Some(v) = typed().as_deref().and_then(parse_num).or(value) {
                                    typed.set(None);
                                    pending.borrow_mut().take();
                                    error.set(String::new());
                                    on_value.call(step_value(v, step, 1, min, max));
                                }
                            }
                            "ArrowDown" => {
                                e.prevent_default();
                                if let Some(v) = typed().as_deref().and_then(parse_num).or(value) {
                                    typed.set(None);
                                    pending.borrow_mut().take();
                                    error.set(String::new());
                                    on_value.call(step_value(v, step, -1, min, max));
                                }
                            }
                            "Enter" => {
                                e.prevent_default();
                                if let Some(text) = typed()
                                    && commit.call(text)
                                {
                                    typed.set(None);
                                }
                            }
                            "Escape" => {
                                e.prevent_default();
                                e.stop_propagation();
                                pending.borrow_mut().take();
                                typed.set(None);
                                error.set(String::new());
                            }
                            _ => {}
                        }
                    },
                }
                if !unit.is_empty() {
                    span { class: "field-unit", "{unit}" }
                }
            }
            if let (Some(value), Some(slider_max)) = (value, slider_max) {
                input {
                    class: "insp-range",
                    r#type: "range",
                    "aria-label": "{label} slider",
                    min: "{min}", max: "{slider_max.max(value).min(max)}", step: "{step}",
                    value: "{value}",
                    disabled,
                    onkeydown: move |e| {
                        if matches!(e.key(), Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight | Key::Home | Key::End | Key::PageUp | Key::PageDown) {
                            e.stop_propagation();
                        }
                    },
                    onchange: move |e| {
                        if let Some(next) = parse_num(&e.value()) && (min..=max).contains(&next) && next != value {
                            slider_pending.borrow_mut().take();
                            typed.set(None);
                            error.set(String::new());
                            on_value.call(next);
                        }
                    },
                }
            }
            if !hint.is_empty() {
                p { class: "field-hint", "{hint}" }
            }
            if !error().is_empty() {
                p { id: "{err_id}", class: "field-hint error", role: "alert", "{error}" }
            }
        }
    }
}

/// The result a text field's commit reports: `Ok` applied, `Err` refused.
pub(crate) type CommitResult = Result<(), String>;

/// A single-line text field applied on Enter or when it loses focus. The
/// callback reports success/failure; a refused value stays in the box with the
/// reason and resyncs when focus leaves.
#[component]
pub(crate) fn ValueField(
    id: String,
    label: String,
    value: String,
    #[props(default)] placeholder: String,
    #[props(default)] hint: String,
    #[props(default = false)] disabled: bool,
    // A password: masked, with a Show/Hide button, and never offered to the browser's
    // autofill or spelling check.
    #[props(default = false)] secret: bool,
    on_commit: Callback<String, CommitResult>,
) -> Element {
    let disabled = disabled || read_only();
    let mut typed = use_signal(|| value.clone());
    let mut error = use_signal(String::new);
    let mut focused = use_signal(|| false);
    let mut shown = use_signal(|| false);
    let mut current = use_signal(|| value.clone());
    let err_id = field_error_text(&id);
    let pending: Pending = use_hook(Default::default);
    {
        let pending = pending.clone();
        let first = value.clone();
        use_drop(move || {
            let text = pending.borrow_mut().take();
            if let Some(text) = text
                && !disabled
                && text_changed(&text, &first)
            {
                let _ = on_commit.call(text);
            }
        });
    }
    // Reactive in the value: the label can change the value from outside (a print moves a
    // Counter on), and the box must follow. While it has the focus, a box the person has
    // not edited follows too, so leaving it never writes the old value back; an edited box
    // keeps what was typed.
    use_effect(use_reactive!(|(value,)| {
        let before = current.peek().clone();
        current.set(value.clone());
        if !focused() {
            typed.set(value);
            error.set(String::new());
        } else if *typed.peek() == before {
            typed.set(value);
        }
    }));
    let commit_pending = pending.clone();
    let commit = use_callback(move |text: String| {
        commit_pending.borrow_mut().take();
        if disabled || !text_changed(&text, &current()) {
            return;
        }
        match on_commit.call(text.clone()) {
            Ok(()) => {
                error.set(String::new());
                // Remember it at once so the blur after Enter is not a second edit.
                current.set(text.clone());
                typed.set(text);
            }
            Err(message) => error.set(message),
        }
    });
    rsx! {
        div { class: "field insp-field",
            label { r#for: "{id}", class: "field-label", "{label}" }
            input {
                id: "{id}",
                r#type: if secret && !shown() { "password" } else { "text" },
                autocomplete: secret.then_some("new-password"),
                spellcheck: secret.then_some("false"),
                "data-1p-ignore": secret.then_some("true"),
                "data-lpignore": secret.then_some("true"),
                "data-bwignore": secret.then_some("true"),
                "data-form-type": secret.then_some("other"),
                value: "{typed}",
                placeholder: "{placeholder}",
                disabled,
                "aria-invalid": "{!error().is_empty()}",
                "aria-describedby": if error().is_empty() { None } else { Some(err_id.clone()) },
                oninput: {
                    let pending = pending.clone();
                    move |e| {
                        *pending.borrow_mut() = Some(e.value());
                        typed.set(e.value());
                    }
                },
                onfocus: move |_| {
                    focused.set(true);
                    error.set(String::new());
                },
                onblur: move |_| {
                    // Leaving the box applies the edit (one Undo step), then shows
                    // the label's value again; a refusal stays under the field.
                    focused.set(false);
                    commit.call(typed());
                    typed.set(current());
                },
                onkeydown: move |e| {
                    if e.data().is_composing() {
                        e.stop_propagation();
                        return;
                    }
                    match e.key().to_string().as_str() {
                        "Enter" => { e.prevent_default(); commit.call(typed()); }
                        "Escape" => {
                            e.prevent_default();
                            e.stop_propagation();
                            pending.borrow_mut().take();
                            typed.set(current());
                            error.set(String::new());
                        }
                        _ => {}
                    }
                },
            }
            if secret {
                button {
                    r#type: "button",
                    class: "text-button",
                    "aria-controls": "{id}",
                    "aria-pressed": "{shown()}",
                    onclick: move |_| shown.toggle(),
                    if shown() { "Hide" } else { "Show" }
                }
            }
            if !hint.is_empty() {
                p { class: "field-hint", "{hint}" }
            }
            if !error().is_empty() {
                p { id: "{err_id}", class: "field-hint error", role: "alert", "{error}" }
            }
        }
    }
}

/// Whether Enter applies a multi-line box. A phone or tablet keyboard has no Shift+Enter, so there
/// Return adds a line break and leaving the box applies it (MO-5L).
pub(crate) const ENTER_APPLIES: bool = !cfg!(kind_mobile);

/// The hint under a multi-line text box that says which keys apply it and which add a line.
pub(crate) const LINE_BREAK_HINT: &str = if ENTER_APPLIES {
    "Enter applies; Shift+Enter adds a line break."
} else {
    "Return adds a line break; tap outside the box to apply."
};

/// A multi-line text box (text content, QR content) applied on blur and on
/// Enter (Shift+Enter adds a line break; on a phone Return adds it). The callback reports
/// success/failure; a refused value stays with the reason.
#[component]
pub(crate) fn TextAreaField(
    id: String,
    label: String,
    value: String,
    #[props(default)] placeholder: String,
    #[props(default)] hint: String,
    #[props(default = false)] autofocus: bool,
    #[props(default = false)] disabled: bool,
    on_apply: Callback<String, CommitResult>,
) -> Element {
    let disabled = disabled || read_only();
    let mut typed = use_signal(|| value.clone());
    let mut error = use_signal(String::new);
    let mut last = use_signal(|| value.clone());
    let err_id = field_error_text(&id);
    let pending: Pending = use_hook(Default::default);
    {
        let pending = pending.clone();
        let first = value.clone();
        use_drop(move || {
            let text = pending.borrow_mut().take();
            if let Some(text) = text
                && !disabled
                && text_changed(&text, &first)
            {
                let _ = on_apply.call(text);
            }
        });
    }
    // Resync the draft only when the editor value changes (undo, a different
    // element). Never resync on focus loss: clicking Apply must read the text
    // the user just typed, and blur fires before the button's click.
    use_effect(move || {
        let now = value.clone();
        if now != last() {
            last.set(now.clone());
            typed.set(now);
            error.set(String::new());
        }
    });
    let apply_pending = pending.clone();
    let apply = use_callback(move |text: String| {
        apply_pending.borrow_mut().take();
        if disabled || !text_changed(&text, &last()) {
            return;
        }
        match on_apply.call(text.clone()) {
            Ok(()) => {
                error.set(String::new());
                last.set(text.clone());
                typed.set(text);
            }
            Err(message) => error.set(message),
        }
    });
    rsx! {
        div { class: "field insp-field",
            label { r#for: "{id}", class: "field-label", "{label}" }
            textarea {
                id: "{id}",
                rows: "3",
                placeholder,
                autofocus,
                disabled,
                "aria-invalid": "{!error().is_empty()}",
                "aria-describedby": if error().is_empty() { None } else { Some(err_id.clone()) },
                oninput: {
                    let pending = pending.clone();
                    move |e| {
                        *pending.borrow_mut() = Some(e.value());
                        typed.set(e.value());
                    }
                },
                onfocus: move |_| error.set(String::new()),
                onblur: move |_| apply.call(typed()),
                onkeydown: move |e| {
                    if e.data().is_composing() {
                        e.stop_propagation();
                        return;
                    }
                    let key = e.key().to_string();
                    if key == "Escape" {
                        e.prevent_default();
                        e.stop_propagation();
                        pending.borrow_mut().take();
                        typed.set(last());
                        error.set(String::new());
                    } else if key == "Enter" && ENTER_APPLIES && !e.modifiers().shift() {
                        e.prevent_default();
                        apply.call(typed());
                    }
                },
                "{typed}"
            }
            if !hint.is_empty() {
                p { class: "field-hint", "{hint}" }
            }
            if !error().is_empty() {
                p { id: "{err_id}", class: "field-hint error", role: "alert", "{error}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::units::Um;

    #[test]
    fn numbers_show_cleanly_and_parse_both_marks() {
        assert_eq!(fmt_num(0.3), "0.3");
        assert_eq!(fmt_num(12.0), "12");
        assert_eq!(fmt_num(0.12345), "0.123");
        assert_eq!(parse_num(" 7,5 "), Some(7.5));
        assert_eq!(parse_num("abc"), None);
        assert_eq!(parse_num("inf"), None);
        assert_eq!(mm_to_um(0.3), Um(300));
        assert_eq!(um_to_mm(Um(1250)), 1.25);
        assert_eq!(shown_value(None), "");
    }

    #[test]
    fn a_typed_number_applies_once_on_blur_or_enter() {
        // Blur and Enter use the same decision, so an edit is one Undo step.
        assert_eq!(
            resolve_number("12,5", Some(10.0), 0.1, 100.0, "mm"),
            NumberEdit::Apply(12.5)
        );
        // Enter and then blur with the same text: the second finds nothing to do.
        assert_eq!(
            resolve_number("12.5", Some(12.5), 0.1, 100.0, "mm"),
            NumberEdit::Unchanged
        );
        assert_eq!(
            resolve_number(" 10 ", Some(10.0), 0.1, 100.0, "mm"),
            NumberEdit::Unchanged
        );
        // A Mixed field takes any valid value.
        assert_eq!(
            resolve_number("3", None, 0.1, 100.0, "mm"),
            NumberEdit::Apply(3.0)
        );
        assert!(matches!(
            resolve_number("abc", Some(1.0), 0.1, 100.0, "mm"),
            NumberEdit::Refused(m) if m.contains("number")
        ));
        assert!(matches!(
            resolve_number("500", Some(1.0), 0.1, 100.0, "mm"),
            NumberEdit::Refused(m) if m.contains("100 mm")
        ));
        assert!(text_changed("a", "b") && !text_changed("a", "a"));
    }

    #[test]
    fn ranges_refuse_with_a_plain_reason() {
        assert_eq!(check_range(7.1, 0.1, 100.0, "mm"), Ok(7.1));
        assert!(
            check_range(0.0, 0.1, 100.0, "mm")
                .expect_err("the value is refused")
                .contains("0.1")
        );
        assert!(
            check_range(999.0, 0.1, 100.0, "mm")
                .expect_err("the value is refused")
                .contains("100 mm")
        );
        assert!(
            check_range(0.0, 5.0, 300.0, "")
                .expect_err("the value is refused")
                .contains("between")
        );
    }

    #[test]
    fn steps_round_and_stay_in_range() {
        assert_eq!(step_value(7.1, 0.5, 1, 0.1, 100.0), 7.6);
        assert_eq!(step_value(7.1, 0.5, -1, 0.1, 100.0), 6.6);
        assert_eq!(step_value(0.2, 0.5, -1, 0.1, 100.0), 0.1);
        assert_eq!(step_value(99.9, 0.5, 1, 0.1, 100.0), 100.0);
    }

    #[test]
    fn fields_mount_with_a_label_unit_and_mixed_placeholder() {
        fn app() -> Element {
            rsx! {
                NumberField { id: "x", label: "X", value: Some(7.1), step: 0.5, min: -100.0, max: 100.0, unit: "mm", on_value: move |_| {} }
                NumberField { id: "w", label: "Width", value: None, step: 0.5, min: 0.1, max: 300.0, unit: "mm", on_value: move |_| {} }
                ValueField { id: "font", label: "Font", value: "Inter".to_string(), on_commit: move |_| Ok(()) }
                TextAreaField { id: "text", label: "Content", value: "Hi".to_string(), on_apply: move |_| Ok(()) }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
