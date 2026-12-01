//! The per-record validation report (spec C1 section 2.6, C1-070 to C1-079).
//!
//! Plain data with a stable JSON shape (`reportVersion` 1, `camelCase`). A
//! report never holds cell text: the `detail` of an issue is a count, a code
//! point list or a fixed word, never a value, and never anything at all for a
//! `Secret` key (C1-077). Reports accept unknown additive fields on read
//! (C1-103).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::profile::InferredType;
use crate::table::{Diagnostic, RowOrigin, Severity};

/// The current `reportVersion`.
pub const REPORT_VERSION: u32 = 1;

/// How a row came out (C1-070).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum RecordStatus {
    /// No issue; such a record is not listed.
    #[default]
    Ok,
    /// Only warnings.
    Warning,
    /// At least one error: the row is not converted.
    Error,
}

/// One finding about a record.
///
/// `detail` is never cell text: a count such as `300/256`, a list of
/// `U+XXXX` code points (printer characters only), a fixed word naming the
/// failed policy step (`control`, `bidi`, `charset`) or `first at row N`. It
/// is `None` for every issue of a `Secret` key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct Issue {
    /// The stable code (`E-REC-*`, `W-REC-*`, `W-CHAR-*` or a reader or typing code).
    pub code: String,
    /// Error or warning.
    pub severity: Severity,
    /// The variable key, when the issue is about one value.
    pub key: Option<String>,
    /// The column index, when the issue is about one value.
    pub column: Option<usize>,
    /// A bounded, value-free description (see the type documentation).
    pub detail: Option<String>,
    /// How many characters or cells the issue stands for (at least 1).
    pub count: u32,
}

impl Issue {
    pub(crate) fn new(code: &str, severity: Severity) -> Self {
        Self {
            code: code.to_owned(),
            severity,
            key: None,
            column: None,
            detail: None,
            count: 1,
        }
    }
}

/// The issues of one row (C1-070).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct RecordReport {
    /// `origin.index`: the 0-based position among the data rows of the source.
    pub index: u64,
    /// The persisted row identity `row_no` = `index + 1` (RR-01).
    pub row_no: u64,
    /// Where the row came from (`origin.line` is for display only).
    pub origin: RowOrigin,
    /// `Warning` or `Error` (an `Ok` row is never listed).
    pub status: RecordStatus,
    /// The listed issues, in a fixed order, at most `max_issues_per_record`;
    /// an `Error` record always lists at least one error.
    pub issues: Vec<Issue>,
}

/// A problem of a whole column (reported once, not once per row; C1-071).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct ColumnFinding {
    /// The variable key the column is bound to.
    pub key: String,
    /// The column index.
    pub column: usize,
    /// `E-LOCALE-REQUIRED`.
    pub code: String,
    /// Error.
    pub severity: Severity,
    /// How many cells depend on the missing locale.
    pub cells: u64,
    /// `row_no` of the first such cell.
    pub first_row_no: u64,
}

/// A table column that no binding reads and the caller did not ignore (C1-046).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct UnboundColumn {
    /// The column index.
    pub column: usize,
    /// The final header (`column_N` when the header is empty).
    pub header: String,
    /// The inferred type of the column.
    pub inferred: InferredType,
}

/// The result of [`validate`](crate::validate) and the report inside
/// [`MappedRecords`](crate::MappedRecords) (C1-070 to C1-079).
///
/// ```
/// use reyin_data::DataReport;
/// let r = DataReport::default();
/// assert_eq!(r.report_version, 1);
/// let json = serde_json::to_string(&r)?;
/// assert!(json.starts_with(r#"{"reportVersion":1,"#));
/// assert_eq!(serde_json::from_str::<DataReport>(&json)?, r);
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct DataReport {
    /// Always 1; adding a field stays version 1, renaming or removing needs 2 (C1-079).
    pub report_version: u32,
    /// Rows of the table.
    pub rows: u64,
    /// Rows without any issue.
    pub valid: u64,
    /// Rows with warnings only.
    pub with_warnings: u64,
    /// Rows with at least one error.
    pub with_errors: u64,
    /// Rows with listed issues, in row order, bounded by C1-078.
    pub records: Vec<RecordReport>,
    /// Every issue raised, by code, complete even when the listing is truncated.
    pub by_code: BTreeMap<String, u64>,
    /// Whole-column findings.
    pub columns: Vec<ColumnFinding>,
    /// Table columns nothing reads.
    pub unmapped_columns: Vec<UnboundColumn>,
    /// Required variables with no binding and no default (variable keys).
    pub missing_required: Vec<String>,
    /// The reader's table-level diagnostics, copied.
    pub table_diagnostics: Vec<Diagnostic>,
    /// True when the listing was cut by `max_issues_total` (C1-078): issues
    /// were counted in `by_code` but not all listed. A cut by
    /// `max_issues_per_record` alone does not set it; `by_code` is always complete.
    pub truncated: bool,
}

impl Default for DataReport {
    fn default() -> Self {
        Self {
            report_version: REPORT_VERSION,
            rows: 0,
            valid: 0,
            with_warnings: 0,
            with_errors: 0,
            records: Vec::new(),
            by_code: BTreeMap::new(),
            columns: Vec::new(),
            unmapped_columns: Vec::new(),
            missing_required: Vec::new(),
            table_diagnostics: Vec::new(),
            truncated: false,
        }
    }
}
