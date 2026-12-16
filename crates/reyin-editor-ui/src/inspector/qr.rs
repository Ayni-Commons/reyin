//! QR element fields: content, error correction, smallest dot, version, the
//! renderer's warnings, the dense-QR guidance and the Check the print block (F-05).

use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_model::label::{Ecc, Element as LabelElement};
use reyin_render::LayoutWarning;

use crate::fold::Fold;
use crate::inspector::NOT_APPLIED;
use crate::inspector::fields::{
    CheckField, NumberField, SegmentedField, TextAreaField, ValueField,
};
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
    Wifi,
    Contact,
    Email,
    Phone,
}

impl ContentType {
    /// The chips, in the order they are offered.
    pub(crate) const ALL: [Self; 6] = [
        Self::Text,
        Self::Link,
        Self::Wifi,
        Self::Contact,
        Self::Email,
        Self::Phone,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Link => "Link",
            Self::Wifi => "Wi-Fi",
            Self::Contact => "Contact",
            Self::Email => "Email",
            Self::Phone => "Phone",
        }
    }

    /// Whether the content is typed in one box (text or a link) rather than a form.
    fn typed(self) -> bool {
        matches!(self, Self::Text | Self::Link)
    }

    /// An empty payload of this kind, for its form to fill in.
    pub(crate) fn blank(self) -> serde_json::Value {
        use reyin_qr::{Contact, Payload, VcardVersion, WifiSecurity};
        let payload = match self {
            Self::Text => Payload::Text {
                text: String::new(),
            },
            Self::Link => Payload::Url { url: String::new() },
            Self::Wifi => Payload::Wifi {
                ssid: String::new(),
                security: WifiSecurity::Wpa,
                password: None,
                hidden: false,
            },
            Self::Contact => Payload::Vcard {
                version: VcardVersion::V3,
                contact: Contact::default(),
            },
            Self::Email => Payload::Email {
                to: String::new(),
                subject: None,
                body: None,
            },
            Self::Phone => Payload::Phone {
                number: String::new(),
            },
        };
        serde_json::to_value(payload).unwrap_or_default()
    }
}

/// The chip a payload shows as selected (None for kinds this editor cannot edit).
pub(crate) fn content_type(payload: &serde_json::Value) -> Option<ContentType> {
    match payload.get("format").and_then(|f| f.as_str()) {
        Some("url") => Some(ContentType::Link),
        Some("text") => Some(ContentType::Text),
        Some("wifi") => Some(ContentType::Wifi),
        Some("vcard" | "mecard") => Some(ContentType::Contact),
        Some("email") => Some(ContentType::Email),
        Some("phone") => Some(ContentType::Phone),
        _ => None,
    }
}

/// A field of a structured payload, as the forms show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Field {
    NetworkName,
    Security,
    ContactName,
    ContactPhone,
    ContactEmail,
    EmailTo,
    EmailSubject,
    PhoneNumber,
}

/// The JSON location of a field: the object that holds it and its name there.
fn place(field: Field) -> (Option<&'static str>, &'static str) {
    match field {
        Field::NetworkName => (None, "ssid"),
        Field::Security => (None, "security"),
        Field::ContactName => (Some("contact"), "first_name"),
        Field::ContactPhone => (Some("contact"), "phones"),
        Field::ContactEmail => (Some("contact"), "emails"),
        Field::EmailTo => (None, "to"),
        Field::EmailSubject => (None, "subject"),
        Field::PhoneNumber => (None, "number"),
    }
}

/// The text a form box shows for `field` (the first phone or address of a contact; its
/// given and family names together).
pub(crate) fn field_text(payload: &serde_json::Value, field: Field) -> String {
    let (holder, name) = place(field);
    let holder = holder.map_or(Some(payload), |h| payload.get(h));
    let value = holder.and_then(|h| h.get(name));
    let text = match value {
        Some(serde_json::Value::Array(items)) => items.first().and_then(|v| v.as_str()),
        Some(v) => v.as_str(),
        None => None,
    }
    .unwrap_or_default()
    .to_string();
    if field != Field::ContactName {
        return text;
    }
    let family = holder
        .and_then(|h| h.get("last_name"))
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    format!("{text} {family}").trim().to_string()
}

/// `payload` with `field` set to `text`. A contact's name goes into the given name (the
/// family name is cleared); a phone or address replaces the first one and keeps the rest;
/// an empty optional field is removed. The other fields stay as they are.
pub(crate) fn with_field(
    payload: &serde_json::Value,
    field: Field,
    text: &str,
) -> serde_json::Value {
    use serde_json::Value;
    let mut out = payload.clone();
    let (holder, name) = place(field);
    let target = match holder {
        Some(h) => out.get_mut(h),
        None => Some(&mut out),
    };
    let Some(Value::Object(target)) = target else {
        return out;
    };
    match field {
        Field::ContactPhone | Field::ContactEmail => {
            let mut items = match target.get(name) {
                Some(Value::Array(items)) => items.clone(),
                _ => Vec::new(),
            };
            match (items.is_empty(), text.is_empty()) {
                (_, true) if !items.is_empty() => {
                    items.remove(0);
                }
                (_, true) => {}
                (true, false) => items.push(Value::String(text.into())),
                (false, false) => items[0] = Value::String(text.into()),
            }
            target.insert(name.into(), Value::Array(items));
        }
        Field::EmailSubject if text.is_empty() => {
            target.insert(name.into(), Value::Null);
        }
        Field::ContactName => {
            target.insert(name.into(), Value::String(text.into()));
            target.insert("last_name".into(), Value::String(String::new()));
        }
        _ => {
            target.insert(name.into(), Value::String(text.into()));
        }
    }
    out
}

/// What is still missing before a payload makes a code, as an instruction; `None` when
/// it is complete enough to try. A value filled from the label counts as present.
pub(crate) fn missing(payload: &serde_json::Value) -> Option<&'static str> {
    let has = |field| !field_text(payload, field).trim().is_empty();
    let open = payload.get("security").and_then(|v| v.as_str()) == Some("nopass");
    let password = payload
        .get("password")
        .and_then(|v| v.as_str())
        .is_some_and(|p| !p.is_empty());
    match content_type(payload)? {
        ContentType::Wifi if !has(Field::NetworkName) => Some("Type the network name."),
        ContentType::Wifi if !open && !password => Some("Type the password."),
        ContentType::Contact
            if !has(Field::ContactName)
                && !has(Field::ContactPhone)
                && !has(Field::ContactEmail) =>
        {
            Some("Type a name, a phone number or an email address.")
        }
        ContentType::Email if !has(Field::EmailTo) => Some("Type the email address."),
        ContentType::Phone if !has(Field::PhoneNumber) => Some("Type the phone number."),
        _ => None,
    }
}

/// The payload for the same typed content as the chosen type (text or link; the other
/// types have forms).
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
        _ => None,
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

/// A password typed into the label's Wi-Fi payload: anything in the field but an exact
/// reference to one of its Secret variables.
fn typed_password(editor: &Editor, payload: &serde_json::Value) -> bool {
    let field = (payload.get("password").and_then(|v| v.as_str())).unwrap_or_default();
    content_type(payload) == Some(ContentType::Wifi)
        && !field.is_empty()
        && reyin_editor_core::qr_secret::secret_reference(editor.document(), field).is_none()
}

/// The variable a form box reads when it holds nothing but `{{key}}` for a declared
/// variable: its key and the name of its box in Variables.
fn bound_variable(editor: &Editor, text: &str) -> Option<(String, String)> {
    let key = text.strip_prefix("{{")?.strip_suffix("}}")?;
    let decl = (editor.document().variables.iter()).find(|v| v.key == key)?;
    let name = if decl.label.trim().is_empty() {
        &decl.key
    } else {
        &decl.label
    };
    Some((decl.key.clone(), name.clone()))
}

/// Apply a structured payload the form changed. An incomplete one stays a draft (or is
/// refused when the code already exists). A Wi-Fi payload goes through the one edit that
/// keeps its password out of the label: typed text becomes a value held in memory and the
/// payload reads it by reference, in a single undo step.
pub(crate) fn apply_structured(
    mut editor: Signal<Editor>,
    mut note: Signal<String>,
    mut draft: Signal<Option<(usize, serde_json::Value)>>,
    index: usize,
    printer_dpi: Option<u16>,
    next: serde_json::Value,
    is_draft: bool,
) -> Result<(), String> {
    if let Some(what) = missing(&next) {
        if is_draft {
            draft.set(Some((index, next)));
            return Ok(());
        }
        return Err(format!("{NOT_APPLIED}. {what}"));
    }
    if content_type(&next) == Some(ContentType::Wifi) {
        let result = editor
            .write()
            .update_wifi_qr(index, next, None, printer_dpi);
        note.set(qr_fit_message(&result));
        result.map_err(refusal)?;
    } else {
        update(editor, note, index, Some(next), None, printer_dpi)?;
    }
    draft.set(None);
    Ok(())
}

/// A form box that reads a variable: says which box in Variables fills it, with a button
/// that goes there.
#[component]
fn BoundLine(id: String, label: String, variable: String, name: String) -> Element {
    rsx! {
        div { class: "field insp-field",
            span { class: "field-label", "{label}" }
            p { class: "field-hint", "Uses the {name} box." }
            button {
                id: "{id}",
                r#type: "button",
                class: "text-button",
                onclick: move |_| crate::variables::show_value(&variable),
                "Go to the {name} box"
            }
        }
    }
}

/// The boxes of a Wi-Fi, contact, email or phone QR code.
#[component]
fn StructuredForm(
    editor: Signal<Editor>,
    index: usize,
    note: Signal<String>,
    printer_dpi: Option<u16>,
    draft: Signal<Option<(usize, serde_json::Value)>>,
    is_draft: bool,
    kind: ContentType,
    working: serde_json::Value,
) -> Element {
    let boxes: &[(Field, &str, &str)] = match kind {
        ContentType::Wifi => &[(Field::NetworkName, "Network name", "insp-qr-network")],
        ContentType::Contact => &[
            (Field::ContactName, "Name", "insp-qr-name"),
            (Field::ContactPhone, "Phone number", "insp-qr-phone"),
            (Field::ContactEmail, "Email address", "insp-qr-email"),
        ],
        ContentType::Email => &[
            (Field::EmailTo, "Email address", "insp-qr-email-to"),
            (Field::EmailSubject, "Subject (optional)", "insp-qr-subject"),
        ],
        ContentType::Phone => &[(Field::PhoneNumber, "Phone number", "insp-qr-number")],
        ContentType::Text | ContentType::Link => &[],
    };
    let apply = move |next: serde_json::Value| {
        apply_structured(editor, note, draft, index, printer_dpi, next, is_draft)
    };
    let report = move |result: Result<(), String>| {
        if let Err(e) = result {
            let mut note = note;
            note.set(e);
        }
    };
    let still_missing = if is_draft { missing(&working) } else { None };
    let wifi = kind == ContentType::Wifi;
    let security = field_text(&working, Field::Security);
    let open = security == "nopass";
    let bound = |text: &str| bound_variable(&editor.read(), text);
    let security_bound = if wifi { bound(&security) } else { None };
    let hidden = working
        .get("hidden")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    // The box shows the password held in memory, never text the label holds; a password
    // still typed into the label (an older file) gets a warning until it is typed again.
    let in_file = !is_draft && typed_password(&editor.read(), &working);
    let password = {
        let ed = editor.read();
        match ed.wifi_password_key(index).filter(|_| !is_draft) {
            Some(key) => (ed.variables().get(&key))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            None if is_draft => working
                .get("password")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            None => String::new(),
        }
    };
    let security_options: Vec<(String, String)> = [
        ("wpa", "WPA (most networks)"),
        ("wep", "WEP (older)"),
        ("nopass", "None (open)"),
    ]
    .iter()
    .map(|(v, l)| (v.to_string(), l.to_string()))
    .collect();
    rsx! {
        for (field, label, id) in boxes.iter().copied() {
            if let Some((variable, name)) = bound(&field_text(&working, field)) {
                BoundLine { key: "{id}", id: "{id}-source", label, variable, name }
            } else {
                ValueField {
                    key: "{id}",
                    id,
                    label,
                    value: field_text(&working, field),
                    on_commit: {
                        let working = working.clone();
                        move |text: String| apply(with_field(&working, field, text.trim()))
                    },
                }
            }
        }
        if wifi {
            if let Some((variable, name)) = security_bound.clone() {
                BoundLine { id: "insp-qr-security-source", label: "Security", variable, name }
            }
            SegmentedField {
                id: "insp-qr-security",
                label: if security_bound.is_some() { "Or set it here" } else { "Security" },
                value: security.clone(),
                options: security_options,
                hint: if security_bound.is_some() {
                    "Picking one here stops using that box for this code."
                } else {
                    ""
                },
                on_select: {
                    let working = working.clone();
                    move |v: String| report(apply(with_field(&working, Field::Security, &v)))
                },
            }
            if !open {
                ValueField {
                    id: "insp-qr-password",
                    label: "Password",
                    value: password,
                    secret: true,
                    hint: if in_file {
                        "This label file holds a typed password. Type it again here to take it out of the file."
                    } else {
                        crate::variables::SECRET_HINT
                    },
                    on_commit: {
                        let working = working.clone();
                        move |text: String| {
                            if is_draft {
                                let mut next = working.clone();
                                next["password"] = serde_json::Value::String(text);
                                return apply(next);
                            }
                            let mut editor = editor;
                            let set = editor.write().set_wifi_password(index, &text);
                            set.map_err(refusal)
                        }
                    },
                }
            }
            CheckField {
                id: "insp-qr-hidden",
                label: "Hidden network",
                checked: hidden,
                hint: "Tick it when the network does not show its name.",
                on_toggle: {
                    let working = working.clone();
                    move |on: bool| {
                        let mut next = working.clone();
                        next["hidden"] = serde_json::Value::Bool(on);
                        report(apply(next));
                    }
                },
            }
        }
        if let Some(what) = still_missing {
            p { class: "field-hint", role: "status", "{what} The code is made when the form is complete." }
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
    // A type chosen on a chip whose form is not complete yet: kept here, not in the label.
    let mut draft = use_signal(|| None::<(usize, serde_json::Value)>);
    let is_draft = matches!(&*draft.read(), Some((i, _)) if *i == index);
    let working = match &*draft.read() {
        Some((i, d)) if *i == index => d.clone(),
        _ => payload.clone(),
    };
    let content = qr_content(&working).unwrap_or_default();
    let kind = content_type(&working);
    let warning_texts = crate::qr_panel::qr_warning_texts(&warnings, &id, ecc);
    let payload_bytes = serde_json::from_value::<reyin_qr::Payload>(payload.clone())
        .map_or(content.len(), |p| p.serialize_bytes().len());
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
            div { class: "insp-chips", role: "group", "aria-label": "Content type",
                for chip in ContentType::ALL {
                    button {
                        key: "{chip.label()}",
                        id: format!("insp-qr-chip-{chip:?}").to_lowercase(),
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
                                // Text and link convert in place; any other type starts an
                                // empty form, applied once it makes a code.
                                let in_place = !is_draft && chip.typed() && kind.is_some_and(ContentType::typed);
                                match payload_as(&chip_content, chip).filter(|_| in_place) {
                                    Some(p) => { let _ = update(editor, note, index, Some(p), None, printer_dpi); }
                                    None => {
                                        note.set(String::new());
                                        draft.set(Some((index, chip.blank())));
                                    }
                                }
                            }
                        },
                        "{chip.label()}"
                    }
                }
            }
            match kind {
                Some(typed_kind) if typed_kind.typed() => rsx! {
                    TextAreaField {
                        id: "insp-qr-content",
                        label: "QR content",
                        value: content,
                        placeholder: "A web address, or any text",
                        hint: "The square grows to fit the content; one undo step covers content and size.",
                        autofocus: true,
                        on_apply: move |text: String| {
                            let payload = if is_draft { payload_as(&text, typed_kind) } else { qr_payload(&text) };
                            let Some(payload) = payload else {
                                return Err(refusal("type some text or a full web address first"));
                            };
                            update(editor, note, index, Some(payload), None, printer_dpi)?;
                            draft.set(None);
                            Ok(())
                        },
                    }
                },
                Some(form_kind) => rsx! {
                    StructuredForm { editor, index, note, printer_dpi, draft, is_draft, kind: form_kind, working }
                },
                None => rsx! {
                    p { class: "field-hint", "This kind of QR code can't be edited here. Choose a type above to replace it." }
                },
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

    /// A form filled in, box by box, from an empty payload of `kind`.
    fn filled(kind: ContentType, values: &[(Field, &str)]) -> serde_json::Value {
        values.iter().fold(kind.blank(), |p, (field, text)| {
            with_field(&p, *field, text)
        })
    }

    #[test]
    fn each_qr_type_round_trips_through_its_form_and_a_scan() {
        let cases = [
            (
                ContentType::Wifi,
                vec![(Field::NetworkName, "Home"), (Field::Security, "wpa")],
            ),
            (
                ContentType::Contact,
                vec![
                    (Field::ContactName, "Ada Lovelace"),
                    (Field::ContactPhone, "+5511987654321"),
                    (Field::ContactEmail, "ada@example.com"),
                ],
            ),
            (
                ContentType::Email,
                vec![
                    (Field::EmailTo, "ada@example.com"),
                    (Field::EmailSubject, "Hello"),
                ],
            ),
            (
                ContentType::Phone,
                vec![(Field::PhoneNumber, "+5511987654321")],
            ),
        ];
        for (kind, values) in cases {
            let mut payload = filled(kind, &values);
            if kind == ContentType::Wifi {
                payload["password"] = serde_json::json!("correct horse");
            }
            assert_eq!(content_type(&payload), Some(kind));
            assert_eq!(missing(&payload), None, "{kind:?} is complete");
            for (field, text) in &values {
                assert_eq!(field_text(&payload, *field), *text, "{kind:?} {field:?}");
            }
            let parsed: reyin_qr::Payload =
                serde_json::from_value(payload.clone()).expect("the model reads it");
            let errors: Vec<_> = (parsed.validate().into_iter())
                .filter(|i| i.severity == reyin_qr::Severity::Error)
                .collect();
            assert!(errors.is_empty(), "{kind:?}: {errors:?}");
            // What a phone reads back is the same kind with the same fields.
            let back = reyin_qr::Payload::parse(&parsed.serialize()).expect("parses");
            let back = serde_json::to_value(back).expect("json");
            assert_eq!(content_type(&back), Some(kind), "{kind:?}");
            for (field, text) in &values {
                assert_eq!(
                    field_text(&back, *field),
                    *text,
                    "{kind:?} {field:?} after a scan"
                );
            }
        }
        for kind in [ContentType::Text, ContentType::Link] {
            let payload = payload_as("reyin.example/a", kind).expect("payload");
            assert_eq!(content_type(&payload), Some(kind));
        }
    }

    #[test]
    fn contact_forms_place_fields_in_vcard_and_mecard_alike() {
        let name = r#"Zoë O'Neil; "Jr", \ 1:2"#;
        let values = [
            (Field::ContactName, name),
            (Field::ContactPhone, "+44 20 7946 0958"),
            (Field::ContactEmail, "zoe+labels@example.com"),
        ];
        let vcard = filled(ContentType::Contact, &values);
        let mut mecard = vcard.clone();
        mecard["format"] = serde_json::json!("mecard");
        mecard.as_object_mut().expect("object").remove("version");
        for payload in [vcard, mecard] {
            assert_eq!(content_type(&payload), Some(ContentType::Contact));
            for (field, text) in values {
                assert_eq!(field_text(&payload, field), text, "{field:?}");
            }
            let parsed: reyin_qr::Payload =
                serde_json::from_value(payload.clone()).expect("the model reads it");
            let back = reyin_qr::Payload::parse(&parsed.serialize()).expect("parses");
            let back = serde_json::to_value(back).expect("json");
            for (field, text) in values {
                assert_eq!(field_text(&back, field), text, "{field:?} after a scan");
            }
        }
    }

    #[test]
    fn an_incomplete_form_says_what_is_missing() {
        let wifi = filled(ContentType::Wifi, &[(Field::NetworkName, "Home")]);
        assert_eq!(missing(&wifi), Some("Type the password."));
        let open = with_field(&wifi, Field::Security, "nopass");
        assert_eq!(missing(&open), None, "an open network needs no password");
        assert_eq!(
            missing(&ContentType::Wifi.blank()),
            Some("Type the network name.")
        );
        assert!(missing(&ContentType::Contact.blank()).is_some());
        assert!(missing(&ContentType::Phone.blank()).is_some());
        // A contact edit keeps the second number and the fields the form does not show.
        let mut contact = filled(
            ContentType::Contact,
            &[(Field::ContactPhone, "+1 555 0100")],
        );
        contact["contact"]["phones"]
            .as_array_mut()
            .expect("phones")
            .push(serde_json::json!("+1 555 0101"));
        contact["contact"]["organization"] = serde_json::json!("Reyin");
        let edited = with_field(&contact, Field::ContactPhone, "+1 555 0199");
        assert_eq!(
            edited["contact"]["phones"],
            serde_json::json!(["+1 555 0199", "+1 555 0101"])
        );
        assert_eq!(edited["contact"]["organization"], "Reyin");
    }

    #[test]
    fn a_wifi_code_escapes_its_fields_and_keeps_the_password_in_memory() {
        let mut document = crate::test_label_document(50_000, 30_000);
        let mut payload = filled(
            ContentType::Wifi,
            &[
                (Field::NetworkName, r#"Cafe;1,2:3"\"#),
                (Field::Security, "wpa"),
            ],
        );
        payload["password"] = serde_json::json!("x");
        let index = document.elements.len();
        document.elements.push(
            serde_json::from_value(serde_json::json!({
                "type": "qr", "id": "q", "frame": {"x": 2000, "y": 2000, "w": 20000, "h": 20000},
                "payload": payload, "ecc": "M", "minModuleUm": 400
            }))
            .expect("qr"),
        );
        let mut editor = Editor::new(document);
        editor
            .set_wifi_password(index, r#"p;a,s:s"w\"#)
            .expect("password");
        let saved = reyin_editor_core::store::label_to_json(editor.document());
        assert!(!saved.contains("p;a,s"), "{saved}");
        let label = editor
            .resolve(&reyin_editor_core::DataRecord::new())
            .expect("resolves");
        let qr = label
            .document
            .elements
            .iter()
            .find_map(|e| match e {
                LabelElement::Qr(q) => Some(q.payload.clone()),
                _ => None,
            })
            .expect("qr");
        let text = serde_json::from_value::<reyin_qr::Payload>(qr)
            .expect("payload")
            .serialize();
        assert_eq!(
            text,
            r#"WIFI:T:WPA;S:Cafe\;1\,2\:3\"\\;P:p\;a\,s\:s\"w\\;H:false;;"#
        );
        assert!(label.contains_secrets);
    }

    #[test]
    fn ecc_names_are_plain_words() {
        assert_eq!(ecc_name(Ecc::L), "L (low)");
        assert_eq!(ecc_name(Ecc::M), "M (medium)");
    }
}
