//! A Wi-Fi QR code's password, kept out of the label file.
//!
//! The model refuses a stored value for a Secret variable (`LabelDocument::validate`), and the
//! label file holds only the document. So a password typed for a Wi-Fi QR code is never written
//! into the payload, not even for one undo step: the payload's password reads a Secret variable
//! (`{{key}}`), and the typed text is that variable's value, held in the editor's memory for the
//! preview and for printing. A saved file reopens without it (the box asks again), and a batch
//! can still fill it. Undo, Redo, Save, the queue and the clipboard see only the reference.

use reyin_model::label::{Element, LabelDocument, VariableDecl, VariableKind};
use serde_json::Value;

use crate::qr_fit::{QrFit, QrFitError};
use crate::{Command, Editor};

/// The key a new Wi-Fi password variable gets; a number is added when it is taken.
const PASSWORD_KEY: &str = "wifi_password";

/// The key `field` names when it is exactly `{{key}}` and `key` is a single-line Secret
/// variable of `document`. Anything else in a password field is typed text.
pub fn secret_reference(document: &LabelDocument, field: &str) -> Option<String> {
    let key = field.strip_prefix("{{")?.strip_suffix("}}")?;
    document
        .variables
        .iter()
        .any(|v| v.key == key && matches!(v.kind, VariableKind::Secret { multiline: false }))
        .then(|| key.to_string())
}

impl Editor {
    /// The single-line Secret variable the Wi-Fi QR code at `index` reads its password from.
    pub fn wifi_password_key(&self, index: usize) -> Option<String> {
        let Some(Element::Qr(qr)) = self.document().elements.get(index) else {
            return None;
        };
        secret_reference(self.document(), qr.payload.get("password")?.as_str()?)
    }

    /// Set the password of the Wi-Fi QR code at `index` as one undoable edit, never in the
    /// label itself (see [`Editor::update_wifi_qr`]). An empty `password` clears the value.
    pub fn set_wifi_password(&mut self, index: usize, password: &str) -> Result<(), QrFitError> {
        if let Some(name) = self.wifi_password_key(index) {
            let value = (!password.is_empty()).then(|| Value::String(password.to_string()));
            return Ok(self.apply(Command::SetVariable { name, value })?);
        }
        let Some(Element::Qr(qr)) = self.document().elements.get(index) else {
            return Err(QrFitError::NotQr);
        };
        let payload = qr.payload.clone();
        self.update_wifi_qr(index, payload, Some(password), None)
            .map(|_| ())
    }

    /// Change the Wi-Fi QR code at `index` to `payload`, with `password` as its password
    /// (`None` keeps the value in memory), as ONE undoable edit that never holds the password
    /// in the label. The payload reads its password from a Secret variable: the one it names,
    /// else the one the code already reads, else a new one declared in the same step. Any
    /// other text in the payload's password field is typed text: it is taken as the password
    /// and leaves the label. An open network keeps no password in the code. The square is
    /// sized for the filled-in code, as [`Editor::update_qr`] does.
    pub fn update_wifi_qr(
        &mut self,
        index: usize,
        mut payload: Value,
        password: Option<&str>,
        printer_dpi: Option<u16>,
    ) -> Result<QrFit, QrFitError> {
        let Some(Element::Qr(old)) = self.document().elements.get(index) else {
            return Err(QrFitError::NotQr);
        };
        if payload.get("format").and_then(Value::as_str) != Some("wifi") {
            return Err(QrFitError::Invalid("that is not a Wi-Fi QR code".into()));
        }
        let mut document = self.document().clone();
        let mut values = self.variables().clone();
        let field = (payload.get("password").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        let named = secret_reference(&document, &field);
        let typed = (named.is_none() && !field.is_empty()).then_some(field);
        let password = password.map(str::to_string).or(typed);
        let open = payload.get("security").and_then(Value::as_str) == Some("nopass");
        if open {
            payload["password"] = Value::Null;
        } else {
            let key = match named.or_else(|| self.wifi_password_key(index)) {
                Some(key) => key,
                None => declare_password(&mut document),
            };
            payload["password"] = Value::String(format!("{{{{{key}}}}}"));
            match password {
                Some(p) if !p.is_empty() => {
                    values.insert(key, Value::String(p));
                }
                Some(_) => {
                    values.remove(&key);
                }
                None => {}
            }
        }
        let mut el = old.clone();
        el.payload = payload;
        el.min_module_um =
            reyin_model::units::Um((el.min_module_um.0).max(reyin_model::label::QR_MIN_MODULE_UM));
        let dpi = crate::effective_dpi(document.media.dpi, printer_dpi);
        document.elements[index] = Element::Qr(el.clone());
        let before = el.common.frame;
        let (frame, used) = self.plan_qr_in(&document, &values, &el, dpi, false)?;
        let want = el.ecc;
        el.common.frame = frame;
        document.elements[index] = Element::Qr(el);
        self.apply(Command::ReplaceDocument {
            document: Box::new(document),
            variables: Box::new(values),
        })?;
        Ok(QrFit {
            side: frame.w,
            resized: frame != before,
            ecc_used: used,
            ecc_requested: want,
        })
    }
}

/// Declare a new single-line Secret variable for a Wi-Fi password in `document`; its key.
fn declare_password(document: &mut LabelDocument) -> String {
    let taken = |key: &str| document.variables.iter().any(|v| v.key == key);
    let key = std::iter::once(PASSWORD_KEY.to_string())
        .chain((2..).map(|n| format!("{PASSWORD_KEY}_{n}")))
        .find(|key| !taken(key))
        .expect("an unused key exists");
    document.variables.push(VariableDecl {
        key: key.clone(),
        kind: VariableKind::Secret { multiline: false },
        label: "Wi-Fi password".into(),
        required: false,
        default: None,
    });
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wifi_doc(password: Value) -> reyin_model::label::LabelDocument {
        let mut doc = crate::library::blank_document("t", 50, 30).expect("blank");
        doc.elements.push(
            serde_json::from_value(serde_json::json!({
                "type": "qr", "id": "q", "frame": {"x": 2000, "y": 2000, "w": 20000, "h": 20000},
                "payload": {"format": "wifi", "ssid": "Home", "security": "wpa",
                            "password": password, "hidden": false},
                "ecc": "M", "minModuleUm": 400
            }))
            .expect("qr"),
        );
        doc
    }

    fn file_text(ed: &Editor) -> String {
        crate::store::label_to_json(ed.document())
    }

    #[test]
    fn a_typed_password_never_reaches_the_label_file() {
        let mut ed = Editor::new(wifi_doc(Value::String("typed-in-the-file".into())));
        ed.set_wifi_password(0, "correct horse battery")
            .expect("set");
        let saved = file_text(&ed);
        assert!(!saved.contains("correct horse battery"), "{saved}");
        assert!(
            !saved.contains("typed-in-the-file"),
            "the old text left the label"
        );
        assert!(
            ed.document().validate().is_empty(),
            "{:?}",
            ed.document().validate()
        );
        assert_eq!(ed.wifi_password_key(0).as_deref(), Some("wifi_password"));
        let label = ed.resolve(&crate::DataRecord::new()).expect("resolves");
        assert!(
            label.contains_secrets,
            "the print path knows a secret is inside"
        );
        // A second change only sets the value: no second variable, still out of the file.
        ed.set_wifi_password(0, "another secret value")
            .expect("set");
        assert_eq!(ed.document().variables.len(), 1);
        assert!(!file_text(&ed).contains("another secret value"));
        // Undo goes back through both edits, one step each.
        ed.undo();
        assert_eq!(
            ed.variables().get("wifi_password"),
            Some(&Value::String("correct horse battery".into()))
        );
        ed.undo();
        assert!(ed.document().variables.is_empty());
        assert!(ed.variables().get("wifi_password").is_none());
    }

    #[test]
    fn a_password_read_from_a_plain_variable_moves_to_a_secret_one() {
        let mut doc = wifi_doc(Value::String("{{wifi_password}}".into()));
        doc.variables.push(VariableDecl {
            key: "wifi_password".into(),
            kind: VariableKind::Text { max_len: None },
            label: "Password".into(),
            required: false,
            default: Some(Value::String("kept-in-file".into())),
        });
        let mut ed = Editor::new(doc);
        assert_eq!(
            ed.wifi_password_key(0),
            None,
            "a text variable is not secret"
        );
        ed.set_wifi_password(0, "secret value 1").expect("set");
        assert_eq!(ed.wifi_password_key(0).as_deref(), Some("wifi_password_2"));
        assert!(!file_text(&ed).contains("secret value 1"));
    }

    #[test]
    fn only_a_wifi_qr_code_takes_a_password() {
        let mut ed = Editor::new(wifi_doc(Value::Null));
        let mut doc = ed.document().clone();
        if let Some(Element::Qr(qr)) = doc.elements.get_mut(0) {
            qr.payload = serde_json::json!({"format": "text", "text": "hi"});
        }
        ed = Editor::new(doc);
        assert!(matches!(
            ed.set_wifi_password(0, "x"),
            Err(QrFitError::Invalid(_))
        ));
        assert!(matches!(
            ed.set_wifi_password(4, "x"),
            Err(QrFitError::NotQr)
        ));
    }

    /// A Wi-Fi payload the form would make, with the password typed into it.
    fn typed(password: &str) -> Value {
        serde_json::json!({"format": "wifi", "ssid": "Home", "security": "wpa",
                           "password": password, "hidden": false})
    }

    #[test]
    fn undo_and_redo_never_bring_a_typed_password_into_the_label() {
        let mut doc = wifi_doc(Value::Null);
        if let Some(Element::Qr(qr)) = doc.elements.get_mut(0) {
            qr.payload = serde_json::json!({"format": "text", "text": "hi"});
        }
        let original = doc.elements[0].clone();
        let mut ed = Editor::new(doc);
        let clean = |ed: &Editor, step: &str| {
            let saved = file_text(ed);
            assert!(!saved.contains("plain-secret-1"), "{step}: {saved}");
        };
        ed.update_wifi_qr(0, typed("plain-secret-1"), None, None)
            .expect("applied");
        clean(&ed, "after the change");
        assert_eq!(
            ed.variables().get("wifi_password"),
            Some(&Value::String("plain-secret-1".into()))
        );
        ed.undo();
        clean(&ed, "after one undo");
        assert!(ed.variables().get("wifi_password").is_none());
        assert_eq!(ed.document().elements[0], original, "one undo step");
        ed.redo();
        clean(&ed, "after redo");
        assert_eq!(
            ed.variables().get("wifi_password"),
            Some(&Value::String("plain-secret-1".into()))
        );
        // Copy and paste carry the reference only.
        let copied = ed.copy_element(0).expect("copy");
        let text = serde_json::to_string(&copied).expect("json");
        assert!(!text.contains("plain-secret-1"), "{text}");
        ed.paste_element(&copied, 1).expect("paste");
        clean(&ed, "after paste");
    }

    #[test]
    fn only_an_exact_reference_to_a_secret_counts_as_one() {
        let mut ed = Editor::new(wifi_doc(Value::Null));
        // An unfinished reference, a spaced one and an unknown name are typed text.
        for (n, field) in ["{{abc", "{{ wifi_key }}", "{{nobody}}"].iter().enumerate() {
            ed.update_wifi_qr(0, typed(field), None, None)
                .expect("applied");
            assert!(!file_text(&ed).contains(field), "{field}");
            let key = ed.wifi_password_key(0).expect("bound");
            assert_eq!(
                ed.variables().get(&key),
                Some(&Value::String(field.to_string())),
                "case {n}"
            );
        }
        assert_eq!(ed.document().variables.len(), 1, "one password variable");
        // An open network keeps no password in the code.
        let mut open = typed("ignored-secret");
        open["security"] = Value::String("nopass".into());
        ed.update_wifi_qr(0, open, None, None).expect("open");
        assert!(!file_text(&ed).contains("ignored-secret"));
    }

    #[test]
    fn the_wifi_template_keeps_its_frame_until_its_values_are_filled() {
        // The template's QR reads the security from a choice variable, so its raw payload
        // does not parse; an edit plans with the values filled in instead of refusing.
        let preset = crate::library::builtin_presets()
            .into_iter()
            .find(|p| p.id == "builtin:wifi")
            .expect("the Wi-Fi template");
        let mut ed = Editor::new(preset.document.clone());
        let index = (ed.document().elements.iter())
            .position(|e| matches!(e, Element::Qr(_)))
            .expect("a QR code");
        // No values yet: the frame stays and the edit is applied.
        let frame = ed.document().elements[index].common().frame;
        ed.update_qr(index, None, None, None)
            .expect("an incomplete code keeps its frame");
        assert_eq!(ed.document().elements[index].common().frame, frame);
        for (k, v) in &preset.sample {
            ed.apply(Command::SetVariable {
                name: k.clone(),
                value: Some(v.clone()),
            })
            .expect("value");
        }
        ed.update_qr(index, None, None, None).expect("planned");
        assert_eq!(ed.wifi_password_key(index).as_deref(), Some("wifi_key"));
    }
}
