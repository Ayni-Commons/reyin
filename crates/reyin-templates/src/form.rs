//! Form schema built from a template's variable declarations (for UIs).

use reyin_model::label::VariableKind;
use serde::{Deserialize, Serialize};

/// A UI form describing a template's variables.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormSchema {
    /// One field per declared variable, in declaration order.
    pub fields: Vec<FormField>,
}

/// One form field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormField {
    /// Variable key.
    pub key: String,
    /// Display label.
    pub label: String,
    /// Whether a value is required before printing.
    pub required: bool,
    /// Default value from the declaration, if any.
    pub default: Option<serde_json::Value>,
    /// Kind-specific settings.
    pub kind: FormKind,
}

/// Kind-specific form field settings, mirroring `reyin_model::VariableKind`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum FormKind {
    /// One line of text.
    Text {
        /// Maximum length in characters.
        max_len: Option<u32>,
    },
    /// Several lines of text.
    Multiline {
        /// Maximum length in characters.
        max_len: Option<u32>,
    },
    /// A decimal number.
    Number {
        /// Display pattern.
        pattern: Option<String>,
    },
    /// A date or time.
    Date {
        /// Rule such as `today+3d`, or `None` for user input.
        rule: Option<String>,
    },
    /// A counter assigned at resolve time.
    Counter {
        /// First value.
        start: i64,
        /// Increment.
        step: i64,
        /// Zero-padding width.
        pad: u8,
    },
    /// One of a list.
    Choice {
        /// Allowed values.
        options: Vec<String>,
    },
    /// True or false.
    Boolean,
    /// An image asset hash.
    Image,
    /// A secret (password, key): the UI must use a protected input.
    #[serde(rename_all = "camelCase")]
    Secret {
        /// The value may hold line feeds (a multi-line key).
        #[serde(default)]
        multiline: bool,
    },
    /// A structured QR payload.
    Qr,
}

/// Build a form schema from a document's variable declarations.
pub(crate) fn form_for(decls: &[reyin_model::label::VariableDecl]) -> FormSchema {
    let fields = decls
        .iter()
        .map(|d| {
            let kind = match &d.kind {
                VariableKind::Text { max_len } => FormKind::Text { max_len: *max_len },
                VariableKind::Multiline { max_len } => FormKind::Multiline { max_len: *max_len },
                VariableKind::Number { pattern } => FormKind::Number {
                    pattern: pattern.clone(),
                },
                VariableKind::Date { rule } => FormKind::Date { rule: rule.clone() },
                VariableKind::Counter { start, step, pad } => FormKind::Counter {
                    start: *start,
                    step: *step,
                    pad: *pad,
                },
                VariableKind::Choice { options } => FormKind::Choice {
                    options: options.clone(),
                },
                VariableKind::Boolean => FormKind::Boolean,
                VariableKind::Image => FormKind::Image,
                VariableKind::Secret { multiline } => FormKind::Secret {
                    multiline: *multiline,
                },
                VariableKind::Qr => FormKind::Qr,
                // VariableKind is non_exhaustive. A future kind is unreachable
                // through serde today, but if one appears, a protected input is
                // the fail-closed default: never render a possibly sensitive
                // value as plain text.
                _ => FormKind::Secret { multiline: false },
            };
            FormField {
                key: d.key.clone(),
                label: d.label.clone(),
                required: d.required,
                default: d.default.clone(),
                kind,
            }
        })
        .collect();
    FormSchema { fields }
}
