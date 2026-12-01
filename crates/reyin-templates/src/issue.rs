//! User-facing diagnostics for template checks, following the
//! `reyin_qr::FieldIssue` pattern.

/// Severity of a [`TemplateIssue`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The template cannot be resolved until this is fixed.
    Error,
    /// The template resolves, but something is likely wrong.
    Warning,
}

/// A single template-check finding with a dotted path.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TemplateIssue {
    /// Dotted path: an element id plus field (for example `title.text`), a variable key,
    /// or `document` for document-wide problems.
    pub path: String,
    /// Severity.
    pub severity: Severity,
    /// Human-readable explanation (never contains record values or secrets).
    pub message: String,
}

impl TemplateIssue {
    pub(crate) fn error(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            severity: Severity::Error,
            message: message.into(),
        }
    }

    pub(crate) fn warning(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            severity: Severity::Warning,
            message: message.into(),
        }
    }
}
