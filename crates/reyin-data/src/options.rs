//! Read options (spec C1 section 2.2).

use crate::budget::Budget;
use crate::limits::Limits;
use crate::preset::HiddenRows;
use crate::table::{EncodingLabel, Format, HeaderMode};

/// What to do with a row whose field count differs from the header (F1-026).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum RaggedMode {
    /// A per-row error `E-ROW-RAGGED` (default).
    #[default]
    Error,
    /// Pad short rows with empty cells (warning `W-ROW-PADDED`); long rows stay errors.
    Pad,
}

/// Options of [`read`](crate::read).
///
/// Build one from [`ReadOptions::default`] or [`ReadOptions::for_format`] and
/// assign the public fields you need.
///
/// ```
/// use reyin_data::{Format, HeaderMode, ReadOptions};
/// let mut opts = ReadOptions::for_format(Format::Csv);
/// opts.header = HeaderMode::Auto;
/// opts.skip_rows = 2;
/// assert_eq!(ReadOptions::default().header, HeaderMode::Present); // RR-08
/// ```
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ReadOptions {
    /// The format to read; `read` fails `E-FORMAT-REQUIRED` when `None` (C1-003).
    pub format: Option<Format>,
    /// A display name only, never a path (F1-088).
    pub name: Option<String>,
    /// Explicit text encoding override (F1 section 3.3).
    pub encoding: Option<EncodingLabel>,
    /// Explicit delimiter (an ASCII byte other than the quote and line breaks).
    pub delimiter: Option<u8>,
    /// Sheet name for workbooks (unused by the text readers); default: the first visible sheet (F1-030).
    pub sheet: Option<String>,
    /// Header handling; the default is `Present` (RR-08), `Auto` only on request.
    pub header: HeaderMode,
    /// Variable keys, labels and aliases that help `Auto` header detection (F1-024).
    pub header_hints: Vec<String>,
    /// Physical lines to skip before the header (after a `sep=` line). In a
    /// workbook: sheet rows to ignore above the header (a title banner).
    pub skip_rows: u32,
    /// Ragged row handling (CSV and TSV).
    pub ragged: RaggedMode,
    /// Hidden row handling (workbooks, F1-038); the default keeps them, marked.
    pub hidden_rows: HiddenRows,
    /// Limits; clamped to the ceilings on every read.
    pub limits: Limits,
    /// Cancellation token and wall-time allowance.
    pub budget: Budget,
}

impl ReadOptions {
    /// Default options for `format`.
    pub fn for_format(format: Format) -> Self {
        Self {
            format: Some(format),
            ..Self::default()
        }
    }
}
