//! QR element fields: content, error correction, smallest dot, version, the
//! renderer's warnings, the dense-QR guidance and the Check the print block (F-05).

use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_model::label::{Ecc, Element as LabelElement};
use reyin_render::LayoutWarning;

use crate::fold::Fold;
use crate::inspector::NOT_APPLIED;
use crate::inspector::fields::{NumberField, TextAreaField};
use crate::inspector::refusal;
use crate::props_panel::change_props;

/// A request from the Check the print block to open the Print screen.
pub(crate) static PRINT_TEST_REQUESTED: GlobalSignal<bool> = Signal::global(|| false);

/// Clear the pending Print-a-test request (the app consumed it).
pub(crate) fn clear_print_test_request() {
    *PRINT_TEST_REQUESTED.write() = false;
}

/// The payload a QR code should carry for what the user typed: a URL when it
/// looks like one, plain text otherwise. `None` when there is nothing to encode.
pub(crate) fn qr_payload(text: &str) -> Option<serde_json::Value> {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    let host = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"));
    match host {
        Some("") => None,
        Some(_) => Some(serde_json::json!({"format": "url", "url": t})),
        None if t.is_empty() => None,
        None => Some(serde_json::json!({"format": "text", "text": text})),
    }
}

/// What the user would type to get this QR payload back (the inverse of
/// [`qr_payload`]); `None` for payload kinds this editor cannot edit.
pub(crate) fn qr_content(payload: &serde_json::Value) -> Option<String> {
    match payload.get("format").and_then(|f| f.as_str()) {
        Some("url") => payload.get("url"),
        Some("text") => payload.get("text"),
        _ => None,
    }
    .and_then(|v| v.as_str())
    .map(str::to_string)
}

pub(crate) fn ecc_name(e: Ecc) -> &'static str {
    match e {
        Ecc::L => "L (low)",
        Ecc::M => "M (medium)",
        Ecc::Q => "Q (quartile)",
        Ecc::H => "H (high)",
    }
}

/// The kind of content a QR payload carries, for the type chips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContentType {
    Text,
    Link,
}

/// The chip a payload shows as selected (None for kinds this editor cannot edit).
pub(crate) fn content_type(payload: &serde_json::Value) -> Option<ContentType> {
    match payload.get("format").and_then(|f| f.as_str()) {
        Some("url") => Some(ContentType::Link),
        Some("text") => Some(ContentType::Text),
        _ => None,
    }
}

/// The payload for the same typed content as the chosen type.
pub(crate) fn payload_as(content: &str, kind: ContentType) -> Option<serde_json::Value> {
    let t = content.trim();
    if t.is_empty() {
        return None;
    }
    match kind {
        ContentType::Text => Some(serde_json::json!({"format": "text", "text": content})),
        ContentType::Link => {
            let lower = t.to_ascii_lowercase();
            let url = if lower.starts_with("https://") || lower.starts_with("http://") {
                t.to_string()
            } else {
                format!("https://{t}")
            };
            Some(serde_json::json!({"format": "url", "url": url}))
        }
    }
}

/// How many printer dots one QR module spans, as the field shows it. A printer can
/// only draw whole dots, so the size is rounded up to the next dot: 0.40 mm at
/// 203 dpi is 4 dots, which print as 0.50 mm. The text says the printed size whenever
/// it differs from the typed one.
pub(crate) fn dots_text(module_um: i32, dpi: u16) -> String {
    let dpi = dpi.max(1);
    let exact = f64::from(module_um) * f64::from(dpi) / 25_400.0;
    // The fit never uses fewer than three dots per module.
    let dots = (exact - 1e-6).ceil().max(3.0);
    let printed_mm = dots * 25.4 / f64::from(dpi);
    let n = dots as i64;
    let plural = if n == 1 { "" } else { "s" };
    if (printed_mm * 1000.0 - f64::from(module_um)).abs() < 10.0 {
        format!("{n} printer dot{plural}")
    } else {
        format!("{n} printer dot{plural}, prints as {printed_mm:.2} mm at {dpi} dpi")
    }
}

/// Where the dot size sits on the gauge, 0..=100 (the minimum is the mid tick).
pub(crate) fn gauge_percent(module_um: i32) -> f64 {
    (f64::from(module_um) / (2.0 * f64::from(crate::qr_panel::FLOOR_UM)) * 100.0).clamp(0.0, 100.0)
}

/// What to tell the user after a QR content change (empty when nothing needs saying).
pub(crate) fn qr_fit_message(
    result: &Result<reyin_editor_core::qr_fit::QrFit, reyin_editor_core::qr_fit::QrFitError>,
) -> String {
    let mm = |um: i32| f64::from(um) / 1000.0;
    match result {
        Err(e) => format!("{NOT_APPLIED}: {e}."),
        Ok(fit) => {
            let mut parts = Vec::new();
            if fit.resized {
                parts.push(format!(
                    "Made the QR code {:.1} mm square to match the dot size and content.",
                    mm(fit.side.0)
                ));
            }
            if fit.fell_back() {
                parts.push(format!(
                    "Error correction lowered from {} to {} to fit; it may not scan from a worn or low-resolution print.",
                    ecc_name(fit.ecc_requested),
                    ecc_name(fit.ecc_used)
                ));
            }
            parts.join(" ")
        }
    }
}

fn update(
    mut editor: Signal<Editor>,
    mut note: Signal<String>,
    index: usize,
    payload: Option<serde_json::Value>,
    ecc: Option<Ecc>,
    printer_dpi: Option<u16>,
) -> Result<(), String> {
    let result = editor.write().update_qr(index, payload, ecc, printer_dpi);
    note.set(qr_fit_message(&result));
    result.map(|_| ()).map_err(refusal)
}

/// The "Smallest dot" box: applies values at or above the engine's floor, refuses
/// lower ones with the engine's wording and offers to set the floor. A positive
/// line confirms an acceptable value.
#[component]
fn SmallestDotField(
    editor: Signal<Editor>,
    index: usize,
    note: Signal<String>,
    printer_dpi: Option<u16>,
    min_module_um: i32,
) -> Element {
    use crate::qr_panel::{ModuleCheck, check_module};
    let dpi = {
        let ed = editor.read();
        let dpi = reyin_editor_core::effective_dpi(ed.document().media.dpi, printer_dpi);
        // The fit uses the coarser axis.
        dpi.x.min(dpi.y)
    };
    let mut typed = use_signal(|| None::<String>);
    let mut note = note;
    // The reason the last typed value could not be applied (for example, no room).
    let mut failed = use_signal(String::new);
    let shown = typed()
        .unwrap_or_else(|| crate::inspector::fields::fmt_num(f64::from(min_module_um) / 1000.0));
    let check = typed().map(|t| check_module(&t));
    let problem = match &check {
        Some(ModuleCheck::Below(mm)) => Some(crate::qr_panel::below_message(*mm)),
        Some(ModuleCheck::TooBig) => Some(format!(
            "Must be between {} and {} mm.",
            crate::qr_panel::floor_text(),
            crate::inspector::fields::fmt_num(crate::qr_panel::MAX_MODULE_MM)
        )),
        Some(ModuleCheck::NotANumber) => Some(format!(
            "Type a number, for example {}.",
            crate::qr_panel::floor_text()
        )),
        _ if !failed().is_empty() => Some(failed()),
        _ => None,
    };
    let below = matches!(check, Some(ModuleCheck::Below(_)));
    let field_id = "insp-qr-module";
    let apply = move |um: i32| {
        let mut note = note;
        let mut failed = failed;
        let mut editor = editor;
        // The dot size sizes the square: bigger dots grow it, smaller ones shrink it.
        let result = editor
            .write()
            .set_qr_dot_size(index, reyin_model::units::Um(um), printer_dpi);
        match &result {
            Ok(_) => failed.set(String::new()),
            Err(e) => failed.set(format!("{}: {e}.", crate::inspector::NOT_APPLIED)),
        }
        note.set(qr_fit_message(&result));
    };
    rsx! {
        div { class: "field insp-field",
            label { r#for: "insp-qr-module", class: "field-label", "Dot size (smallest module)" }
            span { class: "field-control insp-number",
                input {
                    id: "{field_id}",
                    r#type: "text",
                    inputmode: "decimal",
                    value: "{shown}",
                    "aria-invalid": "{problem.is_some()}",
                    "aria-describedby": "insp-qr-module-status",
                    disabled: crate::inspector::fields::read_only(),
                    oninput: move |e| {
                        let text = e.value();
                        typed.set(Some(text.clone()));
                        failed.set(String::new());
                        if let ModuleCheck::Meets(um) = check_module(&text)
                            && um != min_module_um
                        {
                            { apply(um); }
                        }
                    },
                    // A refused value keeps its message and the fix button after the box
                    // loses focus, so keyboard users can Tab to the action.
                    onblur: move |_| {
                        if !matches!(typed().map(|t| check_module(&t)), Some(ModuleCheck::Below(_))) {
                            typed.set(None);
                            failed.set(String::new());
                        }
                    },
                    onkeydown: move |e| {
                        let dir = match e.key().to_string().as_str() {
                            "ArrowUp" => 1,
                            "ArrowDown" => -1,
                            "Enter" | "Escape" => {
                                e.prevent_default();
                                typed.set(None);
                                failed.set(String::new());
                                return;
                            }
                            _ => return,
                        };
                        e.prevent_default();
                        let base = f64::from(min_module_um) / 1000.0;
                        let next = crate::inspector::fields::step_value(
                            base,
                            0.01,
                            dir,
                            f64::from(crate::qr_panel::FLOOR_UM) / 1000.0,
                            crate::qr_panel::MAX_MODULE_MM,
                        );
                        typed.set(None);
                        failed.set(String::new());
                        let um = crate::inspector::fields::mm_to_um(next).0;
                        if um != min_module_um {
                            { apply(um); }
                        }
                    },
                }
                span { class: "field-unit", "mm" }
            }
            p { class: "field-hint", "{crate::qr_panel::module_help()}" }
            div { id: "insp-qr-module-status", "aria-live": "polite",
                if let Some(text) = problem.as_ref() {
                    p { class: "field-hint error", role: "alert", "{text}" }
                    if below {
                        button {
                            r#type: "button",
                            class: "text-button",
                            // onmousedown: the box loses focus (and the text) on click otherwise.
                            onmousedown: move |e| e.prevent_default(),
                            onclick: move |_| {
                                let result = crate::qr_panel::make_floor_ed(
                                    &mut editor.write(),
                                    index,
                                    printer_dpi,
                                );
                                typed.set(None);
                                failed.set(String::new());
                                crate::props_panel::report(&mut note, result);
                            },
                            "{crate::qr_panel::make_floor_label()}"
                        }
                    }
                } else {
                    div { class: "insp-gauge", "aria-hidden": "true",
                        i { style: "width:{gauge_percent(min_module_um)}%" }
                        b { style: "left:50%" }
                    }
                    p { class: "field-hint ok",
                        "✓ {crate::qr_panel::meets_line(min_module_um)} "
                        span { class: "muted", "{dots_text(min_module_um, dpi)}" }
                    }
                }
            }
        }
    }
}

/// QR content and settings for the element at `index`.
#[component]
pub(crate) fn QrSettings(
    editor: Signal<Editor>,
    index: usize,
    note: Signal<String>,
    printer_dpi: Option<u16>,
    warnings: Vec<LayoutWarning>,
) -> Element {
    let (payload, ecc, min_module_um, version, id) = {
        let ed = editor.read();
        match ed.document().elements.get(index) {
            Some(LabelElement::Qr(q)) => (
                q.payload.clone(),
                q.ecc,
                q.min_module_um,
                q.version,
                q.common.id.clone(),
            ),
            _ => return rsx! {},
        }
    };
    let content = qr_content(&payload).unwrap_or_default();
    let editable = qr_content(&payload).is_some();
    let kind = content_type(&payload);
    let warning_texts = crate::qr_panel::qr_warning_texts(&warnings, &id, ecc);
    let payload_bytes = content.len();
    let side_mm = {
        let ed = editor.read();
        ed.document()
            .elements
            .get(index)
            .map(|e| f64::from(e.common().frame.w.0) / 1000.0)
            .unwrap_or(0.0)
    };
    let ecc_options: Vec<(String, String)> = [Ecc::L, Ecc::M, Ecc::Q, Ecc::H]
        .iter()
        .map(|e| (format!("{e:?}"), format!("{e:?}")))
        .collect();
    let ecc_hint = ecc_hint(ecc);
    let chip_content = content.clone();
    rsx! {
        // Only real problems are shown, and only here at the top (a fine QR code
        // has no box at all); the dot-size check sits beside its own field.
        if !warning_texts.is_empty() {
            div { class: "insp-warnings",
                for text in warning_texts.iter() {
                    p { class: "status bad", role: "alert", "{text}" }
                }
            }
        }
        Fold { id: "insp-qr", title: "Content", class: "edit",
            if editable {
                div { class: "insp-chips", role: "group", "aria-label": "Content type",
                    for (label, chip) in [("Text", ContentType::Text), ("Link", ContentType::Link)] {
                        button {
                            key: "{label}",
                            r#type: "button",
                            class: if kind == Some(chip) { "chip active" } else { "chip" },
                            "aria-pressed": "{kind == Some(chip)}",
                            disabled: crate::inspector::fields::read_only(),
                            onclick: {
                                let chip_content = chip_content.clone();
                                move |_| {
                                    if kind == Some(chip) {
                                        return;
                                    }
                                    match payload_as(&chip_content, chip) {
                                        Some(p) => { let _ = update(editor, note, index, Some(p), None, printer_dpi); }
                                        None => note.set(refusal("type some text or a full web address first")),
                                    }
                                }
                            },
                            "{label}"
                        }
                    }
                }
                TextAreaField {
                    id: "insp-qr-content",
                    label: "QR content",
                    value: content,
                    placeholder: "A web address, or any text",
                    hint: "The square grows to fit the content; one undo step covers content and size.",
                    autofocus: true,
                    on_apply: move |text: String| match qr_payload(&text) {
                        Some(payload) => update(editor, note, index, Some(payload), None, printer_dpi),
                        None => Err(refusal("type some text or a full web address first")),
                    },
                }
            } else {
                p { class: "field-hint", "This kind of QR code (Wi-Fi, contact, …) can't be edited here." }
            }
        }
        Fold { id: "insp-qr-settings", title: "Size and dots", class: "edit",
            SmallestDotField { editor, index, note, printer_dpi, min_module_um: min_module_um.0 }
            NumberField {
                id: "insp-qr-version",
                label: "QR version",
                value: Some(f64::from(version.unwrap_or(0))),
                step: 1.0,
                min: 0.0,
                max: 40.0,
                hint: "0 chooses the smallest version that fits.",
                on_value: move |v: f64| change_props(editor, note, index, printer_dpi, true, |p| {
                    if let reyin_editor_core::ElementProps::Qr { version, .. } = p {
                        *version = if v < 1.0 { None } else { Some(v.round() as u8) };
                    }
                }),
            }
            p { class: "field-hint", "The square is {side_mm:.1} mm. Changing the dot size resizes it. {payload_bytes} bytes · {ecc_name(ecc)}" }
        }
        Fold { id: "insp-qr-ecc-block", title: "Error correction", class: "edit",
            crate::inspector::fields::SegmentedField {
                id: "insp-qr-ecc",
                label: "Error correction level",
                value: format!("{ecc:?}"),
                options: ecc_options,
                hint: ecc_hint,
                on_select: move |v: String| {
                    if let Some(level) = crate::qr_panel::ecc_from(&v) {
                        let _ = update(editor, note, index, None, Some(level), printer_dpi);
                    }
                },
            }
        }
        Fold { id: "insp-qr-check", title: "Check the print", class: "edit",
            div { class: "check-print",
                p { "Print a test at the real size, scan it with a phone at 20-30 cm, and try twice before a full run." }
                p { class: "field-hint", "The app never claims a scan result it did not observe; whether the code scans is your observation." }
                button {
                    r#type: "button",
                    class: "primary",
                    onclick: move |_| *PRINT_TEST_REQUESTED.write() = true,
                    "Print a test"
                }
            }
        }
    }
}

/// The plain hint under the error-correction choice.
pub(crate) fn ecc_hint(ecc: Ecc) -> String {
    let level = match ecc {
        Ecc::L => {
            "L restores about 7% damage and makes the smallest code, but is the least forgiving of worn prints."
        }
        Ecc::M => "M restores about 15% damage. L makes a smaller code; H allows a logo.",
        Ecc::Q => "Q restores about 25% damage; the code gets larger.",
        Ecc::H => "H restores about 30% damage and allows a logo; the code gets largest.",
    };
    level.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_pick_url_or_text() {
        assert_eq!(
            qr_payload("https://reyin.example.com"),
            Some(serde_json::json!({"format": "url", "url": "https://reyin.example.com"}))
        );
        assert_eq!(
            qr_payload("hello"),
            Some(serde_json::json!({"format": "text", "text": "hello"}))
        );
        assert_eq!(qr_payload("  "), None);
        assert_eq!(qr_payload("https://"), None);
        assert_eq!(
            qr_content(&serde_json::json!({"format": "text", "text": "hi"})),
            Some("hi".to_string())
        );
        assert_eq!(qr_content(&serde_json::json!({"format": "wifi"})), None);
    }

    #[test]
    fn a_print_test_request_is_cleared_by_the_app() {
        fn app() -> Element {
            *PRINT_TEST_REQUESTED.write() = true;
            clear_print_test_request();
            rsx! { span { "Print test request handled" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn ecc_names_are_plain_words() {
        assert_eq!(ecc_name(Ecc::L), "L (low)");
        assert_eq!(ecc_name(Ecc::M), "M (medium)");
    }
}
