//! Per-row issues and batch-level findings of a plan.
//!
//! Every message is a fixed text. None carries a cell value; a message may name a
//! variable key (a plain `[a-z][a-z0-9_]*` identifier from the template) unless the
//! template binds a Secret variable, in which case the text is fully generic.

use reyin_model::ErrorCode;
use reyin_model::ids::PrinterId;

/// What kind of problem made a row invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IssueKind {
    /// The data layer found a cell error, or the record is malformed.
    Data,
    /// The row does not fit the template (missing value, bad value, output limit).
    Template,
    /// A QR code of the row cannot be drawn with modules of at least 0.4 mm, or does not
    /// decode from the composed label (a long value runs over it).
    QrFit,
    /// The row does not fit the printer (width, length, resolution, media).
    PrinterLimit,
    /// A value holds a forbidden control character.
    Control,
    /// The row's quantity is above the ceiling (never clamped).
    QuantityOverCeiling,
    /// A group-scope column of a pack disagrees inside a group.
    Group,
    /// A pack entry's copies value is not acceptable.
    Copies,
    /// A pack `include` condition cannot be evaluated.
    Include,
    /// A pack entry is too large for one chunk.
    TooLarge,
    /// A secret value of a pack is not acceptable (invalid, too long, not readable back).
    Secret,
    /// A value that looks like a private key sits in a field that is not secret.
    KeyMaterial,
}

/// Longest message in bytes.
pub const MAX_MESSAGE_BYTES: usize = 256;

/// The reason a row is invalid. Never holds a cell value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowIssue {
    /// The kind.
    pub kind: IssueKind,
    /// The stable error code.
    pub code: ErrorCode,
    /// A fixed, bounded text (at most 256 bytes).
    pub message: String,
    /// The stable code of the data layer for a row it refused (for example
    /// `E-LOCALE-REQUIRED`); `None` for every other kind. Never holds a cell value.
    pub data_code: Option<String>,
    /// The variable the data finding is about; `None` when it is not about one value or when
    /// the template holds secret variables (no key is named then).
    pub variable: Option<String>,
}

impl RowIssue {
    /// Build an issue. `key` is named only when `generic` is false.
    pub(crate) fn new(kind: IssueKind, code: ErrorCode, key: Option<&str>, generic: bool) -> Self {
        let what = match kind {
            IssueKind::Data => "the row has a data error",
            IssueKind::Template => "the row cannot be merged into the template",
            IssueKind::QrFit => {
                "a QR code of the row does not fit at the minimum module size or cannot be read back once drawn"
            }
            IssueKind::PrinterLimit => "the row does not fit the selected printer",
            IssueKind::Control => "a value contains a forbidden control character",
            IssueKind::QuantityOverCeiling => {
                "quantity_over_ceiling: the row's quantity is above the ceiling"
            }
            IssueKind::Group => "a column of the group has different values on its lines",
            IssueKind::Copies => "the copies value is not a whole number in range",
            IssueKind::Include => "the include condition cannot be evaluated for this entry",
            IssueKind::TooLarge => "the entry is too large for one chunk",
            IssueKind::Secret => "the secret value cannot be used for this label",
            IssueKind::KeyMaterial => {
                "a value looks like a private key and the field is not secret"
            }
        };
        let mut message = what.to_owned();
        if let Some(k) = key.filter(|_| !generic) {
            message.push_str(" (variable ");
            message.push_str(k);
            message.push(')');
        }
        // A key is at most 64 ASCII characters, so this never cuts one; kept as a guard.
        message.truncate(MAX_MESSAGE_BYTES);
        Self {
            kind,
            code,
            message,
            data_code: None,
            variable: key.filter(|_| !generic).map(str::to_owned),
        }
    }

    /// Add the data layer's code (a short, fixed word such as `E-LOCALE-REQUIRED`).
    pub(crate) fn with_data_code(mut self, code: &str) -> Self {
        let clean: String = code
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(48)
            .collect();
        self.data_code = (!clean.is_empty()).then_some(clean);
        self
    }
}

/// An invalid row of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct InvalidRow {
    /// The row's number (1-based, counted before any filtering).
    pub row_no: u32,
    /// The physical line, for display only.
    pub source_line: Option<u64>,
    /// Why.
    pub issue: RowIssue,
}

/// A finding about the whole batch that stops it from starting.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BlockingIssue {
    /// Stable slug: `driver_not_automation_safe` or `raw_element_in_untrusted_batch`.
    pub slug: &'static str,
    /// The printer, for the driver finding.
    pub printer: Option<PrinterId>,
    /// The index path of the offending template element (for example `2` or `1.0`).
    pub element: Option<String>,
}

/// A finding that does not stop the batch.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Notice {
    /// Stable slug: `escape_only_driver` or `label_count_unproven`.
    pub slug: &'static str,
    /// The printer.
    pub printer: PrinterId,
    /// A fixed explanation.
    pub text: &'static str,
}

pub(crate) const ESCAPE_ONLY_TEXT: &str = "this printer's driver has not passed the hostile-value test set; values are encoded in the escape-only profile of the driver, which has no firmware coverage";

pub(crate) const LABEL_COUNT_UNPROVEN_TEXT: &str = "the driver of this printer does not report how many labels a job prints yet, so the chunks of this batch are refused until it does";
