//! The table model (spec C1 section 2.3).

use serde::{Deserialize, Serialize};

use crate::error::DataError;
use crate::limits::Limits;

/// Maximum characters of cell text kept in a [`Diagnostic`] or message (F1-088).
pub const MAX_DIAGNOSTIC_TEXT: usize = 40;

/// Cut `s` to at most 40 characters (never splits a character).
///
/// ```
/// assert_eq!(reyin_data::clip_text("abc"), "abc");
/// assert_eq!(reyin_data::clip_text(&"é".repeat(100)).chars().count(), 40);
/// ```
pub fn clip_text(s: &str) -> String {
    s.chars().take(MAX_DIAGNOSTIC_TEXT).collect()
}

/// A tabular source format.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum Format {
    /// Comma separated values.
    Csv,
    /// Tab separated values.
    Tsv,
    /// Office Open XML workbook.
    Xlsx,
    /// OpenDocument spreadsheet.
    Ods,
    /// A JSON array of flat objects.
    Json,
    /// Newline-delimited JSON.
    Ndjson,
}

impl Format {
    /// Lower-case name used in messages.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Xlsx => "xlsx",
            Self::Ods => "ods",
            Self::Json => "json",
            Self::Ndjson => "ndjson",
        }
    }
}

/// Name of a text encoding as declared or detected (for example `utf-8`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EncodingLabel(pub String);

/// A limit of [`Limits`], named in `E-LIMIT-*` errors.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum LimitKind {
    /// Input bytes.
    Input,
    /// Data rows.
    Rows,
    /// Columns.
    Columns,
    /// Bytes of one cell.
    Cell,
    /// XLSX used range, in cells.
    Cells,
    /// Total decoded text bytes.
    Decoded,
    /// NDJSON line bytes.
    Line,
    /// JSON nesting depth.
    JsonDepth,
    /// Zip entries.
    ZipEntries,
    /// Zip expanded bytes.
    ZipExpanded,
    /// Zip expansion ratio.
    ZipRatio,
    /// XML element depth.
    XmlDepth,
    /// XML attributes per element, or the size of a name, an attribute value or a namespace URI (XLSX).
    XmlAttrs,
    /// Bytes of one XML text node or event (XLSX).
    XmlText,
    /// Merge ranges of a sheet (XLSX).
    Merges,
    /// Hidden-row intervals of a sheet (XLSX).
    Intervals,
    /// `col` elements of a sheet (XLSX).
    Cols,
    /// Shared-string items (XLSX).
    Sst,
    /// Style records, number formats and format-code size (XLSX).
    Styles,
    /// Sheets of a workbook (XLSX).
    Sheets,
}

impl LimitKind {
    /// The stable `E-LIMIT-*` code (F1 section 6).
    pub const fn code(self) -> &'static str {
        match self {
            Self::Input => "E-LIMIT-INPUT",
            Self::Rows => "E-LIMIT-ROWS",
            Self::Columns => "E-LIMIT-COLUMNS",
            Self::Cell => "E-LIMIT-CELL",
            Self::Cells => "E-LIMIT-CELLS",
            Self::Decoded => "E-LIMIT-DECODED",
            Self::Line => "E-LIMIT-LINE",
            Self::JsonDepth => "E-JSON-NESTED",
            Self::ZipEntries => "E-LIMIT-ZIP-ENTRIES",
            Self::ZipExpanded => "E-LIMIT-ZIP-EXPANDED",
            Self::ZipRatio => "E-LIMIT-ZIP-RATIO",
            Self::XmlDepth => "E-LIMIT-XML-DEPTH",
            Self::XmlAttrs => "E-LIMIT-XML-ATTRS",
            Self::XmlText => "E-LIMIT-XML-TEXT",
            Self::Merges => "E-LIMIT-MERGES",
            Self::Intervals => "E-LIMIT-INTERVALS",
            Self::Cols => "E-LIMIT-COLS",
            Self::Sst => "E-LIMIT-SST",
            Self::Styles => "E-LIMIT-STYLES",
            Self::Sheets => "E-LIMIT-SHEETS",
        }
    }
}

/// Where a value came from, typed by the reader (F1-001).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum SourceKind {
    /// No value.
    #[default]
    Empty,
    /// Text.
    Text,
    /// A number.
    Number,
    /// A boolean.
    Bool,
    /// A date without time.
    Date,
    /// A date and time.
    DateTime,
    /// A time of day.
    Time,
    /// A duration.
    Duration,
}

/// One cell: its text and the kind the source declared.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct Cell {
    /// The cell text (canonical text for typed cells).
    pub text: String,
    /// The declared source kind.
    pub kind: SourceKind,
}

impl Cell {
    /// An empty cell.
    pub fn empty() -> Self {
        Self::default()
    }

    /// A text cell; empty text gives [`SourceKind::Empty`].
    pub fn text(text: impl Into<String>) -> Self {
        let text = text.into();
        let kind = if text.is_empty() {
            SourceKind::Empty
        } else {
            SourceKind::Text
        };
        Self { text, kind }
    }

    /// A cell with an explicit kind.
    pub fn typed(text: impl Into<String>, kind: SourceKind) -> Self {
        Self {
            text: text.into(),
            kind,
        }
    }
}

/// Where a row came from (RR-01, RR-01a).
///
/// ```
/// use reyin_data::RowOrigin;
/// let o = RowOrigin::new(6, 9, None);
/// assert_eq!(o.row_no(), 7); // persisted identity
/// assert_eq!(o.line, 9);     // display only
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct RowOrigin {
    /// 0-based position among the data rows after the header, counted before
    /// any filtering. It can differ from the position in [`Table::rows`]
    /// because dropped blank rows and skipped hidden rows leave gaps.
    pub index: u64,
    /// Display field: 1-based physical line, sheet row or record number.
    pub line: u64,
    /// The sheet name for workbooks.
    pub sheet: Option<String>,
}

impl Default for RowOrigin {
    fn default() -> Self {
        Self {
            index: 0,
            line: 1,
            sheet: None,
        }
    }
}

impl RowOrigin {
    /// Build an origin.
    pub fn new(index: u64, line: u64, sheet: Option<String>) -> Self {
        Self { index, line, sheet }
    }

    /// The persisted row identity: `index + 1` (RR-01). Saturates at
    /// `u64::MAX` for a hostile deserialised index; it is never 0 and never panics.
    pub const fn row_no(&self) -> u64 {
        self.index.saturating_add(1)
    }
}

/// Diagnostic severity.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum Severity {
    /// Informational or warning (`W-*`).
    #[default]
    Warning,
    /// Error (`E-*`).
    Error,
}

/// A table-level note from a reader (F1-004).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct Diagnostic {
    /// Stable code, for example `W-ROW-PADDED`.
    pub code: String,
    /// Severity.
    pub severity: Severity,
    /// Free-form location, for example `sheet Data, row 7`.
    pub location: Option<String>,
    /// How many times it happened.
    pub count: u64,
    /// Up to 40 characters of the offending text.
    pub text: Option<String>,
}

impl Default for Diagnostic {
    fn default() -> Self {
        Self {
            code: String::new(),
            severity: Severity::Warning,
            location: None,
            count: 1,
            text: None,
        }
    }
}

impl Diagnostic {
    /// A diagnostic; `text` is clipped to 40 characters.
    pub fn new(code: impl Into<String>, severity: Severity, text: Option<&str>) -> Self {
        Self {
            code: code.into(),
            severity,
            location: None,
            count: 1,
            text: text.map(clip_text),
        }
    }
}

/// How the first row is treated.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum HeaderMode {
    /// Detect the header.
    Auto,
    /// The first row is a header (default, RR-08).
    #[default]
    Present,
    /// There is no header row.
    Absent,
}

/// Why a header decision was taken.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum HeaderReason {
    /// The default (header present).
    #[default]
    Default,
    /// The caller said so.
    Requested,
    /// Detected from the cell types.
    Heuristic,
    /// Matched the caller's header hints.
    Hints,
    /// The source had no rows.
    NoRows,
}

/// The header decision of a read (F1-024).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct HeaderDecision {
    /// The decided mode (never `Auto`).
    pub value: HeaderMode,
    /// Why.
    pub reason: HeaderReason,
    /// Whether the user should confirm it.
    pub needs_confirmation: bool,
}

/// Facts about the input (C1 section 2.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct SourceInfo {
    /// Format read.
    pub format: Format,
    /// Encoding of text formats.
    pub encoding: Option<EncodingLabel>,
    /// Sheet name for workbooks.
    pub sheet: Option<String>,
    /// Input length in bytes.
    pub byte_len: u64,
    /// SHA-256 of the input bytes, lower hex (empty until a reader sets it).
    pub sha256: String,
    /// Display name only; never a path.
    pub name: Option<String>,
}

impl Default for SourceInfo {
    fn default() -> Self {
        Self::new(Format::Csv)
    }
}

impl SourceInfo {
    /// Source info for `format` with everything else unset.
    pub fn new(format: Format) -> Self {
        Self {
            format,
            encoding: None,
            sheet: None,
            byte_len: 0,
            sha256: String::new(),
            name: None,
        }
    }
}

/// One row of cells with its origin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct Row {
    /// Cells, in column order.
    pub cells: Vec<Cell>,
    /// Where the row came from.
    pub origin: RowOrigin,
    /// Whether the source marked the row hidden.
    pub hidden: bool,
    /// Reader-level problems of this row (codes such as `E-ROW-RAGGED`).
    pub issues: Vec<Diagnostic>,
}

/// A column: its position and header name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Column<'a> {
    /// 0-based column position.
    pub index: usize,
    /// Header text (empty when the table has no header).
    pub name: &'a str,
}

/// A parsed table.
///
/// ```
/// use reyin_data::{Format, Limits, SourceInfo, TableBuilder};
/// let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
/// b.headers(["a", "b"])?;
/// let t = b.finish();
/// assert_eq!(t.width(), 2);
/// # Ok::<(), reyin_data::DataError>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct Table {
    /// Facts about the input.
    pub source: SourceInfo,
    /// Header names; empty when there are none.
    pub headers: Vec<String>,
    /// How the header was decided.
    pub header_decision: HeaderDecision,
    /// Data rows, in source order (gaps possible, see [`RowOrigin::index`]).
    pub rows: Vec<Row>,
    /// Table-level diagnostics.
    pub diagnostics: Vec<Diagnostic>,
}

impl Table {
    /// Default data-row limit ([`Limits::default`]).
    pub const MAX_ROWS: usize = 100_000;
    /// Default column limit.
    pub const MAX_COLUMNS: usize = 512;
    /// Default bytes per cell.
    pub const MAX_CELL_BYTES: usize = 65_536;
    /// Default input size in bytes.
    pub const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
    /// Default total cells, padding included (provisional).
    pub const MAX_CELLS: u64 = 5_000_000;

    /// Index of the first header equal to `name`.
    pub fn column(&self, name: &str) -> Option<usize> {
        self.headers.iter().position(|h| h == name)
    }

    /// Number of columns: the header count, or the widest row.
    pub fn width(&self) -> usize {
        self.headers
            .len()
            .max(self.rows.iter().map(|r| r.cells.len()).max().unwrap_or(0))
    }

    /// The columns with their header names.
    pub fn columns(&self) -> impl Iterator<Item = Column<'_>> {
        (0..self.width()).map(|index| Column {
            index,
            name: self.headers.get(index).map_or("", String::as_str),
        })
    }
}

/// Builds a [`Table`] while enforcing [`Limits`] (C1-002); readers and tests use it.
///
/// After any `Err` the builder must be dropped: F1 section 6 says a file-level
/// limit returns no partial table. Readers should stop producing cells as soon
/// as `max_columns + 1` cells of a record or `max_rows + 1` rows are seen.
#[derive(Debug)]
pub struct TableBuilder {
    table: Table,
    limits: Limits,
    next_index: u64,
    decoded_bytes: u64,
    header_bytes: u64,
    cells: u64,
}

impl TableBuilder {
    /// Start a table for `source` under `limits` (clamped to the ceilings).
    pub fn new(source: SourceInfo, limits: Limits) -> Self {
        let table = Table {
            source,
            ..Table::default()
        };
        Self {
            table,
            limits: limits.clamped(),
            next_index: 0,
            decoded_bytes: 0,
            header_bytes: 0,
            cells: 0,
        }
    }

    fn too_large(&self, what: LimitKind, limit: u64, row_no: Option<u64>) -> DataError {
        DataError::TooLarge {
            what,
            limit,
            format: Some(self.table.source.format),
            row_no,
        }
    }

    /// Set the header names (a second call replaces the first).
    ///
    /// # Errors
    /// `E-LIMIT-COLUMNS`, `E-LIMIT-CELL` or `E-LIMIT-DECODED`.
    pub fn headers<I, S>(&mut self, names: I) -> Result<(), DataError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let max = self.limits.max_columns as usize;
        // Never collect more than one name past the limit.
        let names: Vec<String> = names.into_iter().take(max + 1).map(Into::into).collect();
        if names.len() > max {
            return Err(self.too_large(
                LimitKind::Columns,
                u64::from(self.limits.max_columns),
                None,
            ));
        }
        let mut bytes = 0u64;
        for n in &names {
            if n.len() > self.limits.max_cell_bytes as usize {
                return Err(self.too_large(
                    LimitKind::Cell,
                    u64::from(self.limits.max_cell_bytes),
                    None,
                ));
            }
            bytes = bytes.saturating_add(n.len() as u64);
        }
        let total = self
            .decoded_bytes
            .saturating_sub(self.header_bytes)
            .saturating_add(bytes);
        if total > self.limits.max_decoded_bytes {
            return Err(self.too_large(LimitKind::Decoded, self.limits.max_decoded_bytes, None));
        }
        self.decoded_bytes = total;
        self.header_bytes = bytes;
        self.table.headers = names;
        Ok(())
    }

    /// Record the header decision.
    pub fn header_decision(&mut self, d: HeaderDecision) {
        self.table.header_decision = d;
    }

    /// Add a table-level diagnostic.
    pub fn diagnostic(&mut self, d: Diagnostic) {
        self.table.diagnostics.push(d);
    }

    /// Skip a row that a reader rule dropped (blank, hidden); it still uses a
    /// row number (RR-01a), which is returned so the reader can report it.
    pub fn skip_row(&mut self) -> u64 {
        self.next_index = self.next_index.saturating_add(1);
        self.next_index
    }

    /// Add a data row; its origin index is the next position among the data
    /// rows. `line` is the display line. Returns the row's `row_no`.
    ///
    /// # Errors
    /// `E-LIMIT-ROWS`, `E-LIMIT-COLUMNS`, `E-LIMIT-CELL` or `E-LIMIT-DECODED`.
    pub fn push_row(&mut self, line: u64, cells: Vec<Cell>) -> Result<u64, DataError> {
        self.push_row_with(line, cells, false, Vec::new())
    }

    /// Like [`TableBuilder::push_row`] with the hidden flag and row-level issues.
    ///
    /// # Errors
    /// As [`TableBuilder::push_row`].
    pub fn push_row_with(
        &mut self,
        line: u64,
        cells: Vec<Cell>,
        hidden: bool,
        issues: Vec<Diagnostic>,
    ) -> Result<u64, DataError> {
        let row_no = self.next_index.saturating_add(1);
        // The limit is on kept rows; dropped rows leave gaps in `row_no` (RR-01a).
        if self.table.rows.len() >= self.limits.max_rows as usize {
            return Err(self.too_large(
                LimitKind::Rows,
                u64::from(self.limits.max_rows),
                Some(row_no),
            ));
        }
        if cells.len() > self.limits.max_columns as usize {
            return Err(self.too_large(
                LimitKind::Columns,
                u64::from(self.limits.max_columns),
                Some(row_no),
            ));
        }
        if self.cells.saturating_add(cells.len() as u64) > self.limits.max_cells {
            return Err(self.too_large(LimitKind::Cells, self.limits.max_cells, Some(row_no)));
        }
        let mut bytes = 0u64;
        for c in &cells {
            if c.text.len() > self.limits.max_cell_bytes as usize {
                return Err(self.too_large(
                    LimitKind::Cell,
                    u64::from(self.limits.max_cell_bytes),
                    Some(row_no),
                ));
            }
            bytes = bytes.saturating_add(c.text.len() as u64);
        }
        let total = self.decoded_bytes.saturating_add(bytes);
        if total > self.limits.max_decoded_bytes {
            return Err(self.too_large(
                LimitKind::Decoded,
                self.limits.max_decoded_bytes,
                Some(row_no),
            ));
        }
        self.decoded_bytes = total;
        self.cells += cells.len() as u64;
        let origin = RowOrigin::new(self.next_index, line, self.table.source.sheet.clone());
        self.next_index = row_no;
        self.table.rows.push(Row {
            cells,
            origin,
            hidden,
            issues,
        });
        Ok(row_no)
    }

    /// Pad every row that is shorter than `width` with empty cells. Readers
    /// that learn the width only at the end (JSON: the union of keys) call it
    /// once after the headers are set.
    ///
    /// # Errors
    /// `E-LIMIT-CELLS`, checked before any cell is allocated.
    pub fn pad_rows_to(&mut self, width: usize) -> Result<(), DataError> {
        let missing: u64 = self
            .table
            .rows
            .iter()
            .map(|r| width.saturating_sub(r.cells.len()) as u64)
            .sum();
        if self.cells.saturating_add(missing) > self.limits.max_cells {
            return Err(self.too_large(LimitKind::Cells, self.limits.max_cells, None));
        }
        self.cells += missing;
        for row in &mut self.table.rows {
            if row.cells.len() < width {
                row.cells.resize_with(width, Cell::empty);
            }
        }
        Ok(())
    }

    /// Add a row of plain text cells (convenience for tests and simple readers).
    ///
    /// # Errors
    /// As [`TableBuilder::push_row`].
    pub fn push_text_row<I, S>(&mut self, line: u64, cells: I) -> Result<u64, DataError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.push_row(line, cells.into_iter().map(Cell::text).collect())
    }

    /// Finish and return the table.
    pub fn finish(self) -> Table {
        self.table
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builder(limits: Limits) -> TableBuilder {
        TableBuilder::new(SourceInfo::new(Format::Csv), limits)
    }

    #[test]
    fn origin_row_no_is_index_plus_one() {
        assert_eq!(RowOrigin::new(0, 2, None).row_no(), 1);
        assert_eq!(RowOrigin::new(99, 2, None).row_no(), 100);
    }

    #[test]
    fn origin_index_has_gaps_after_dropped_rows() {
        let mut b = builder(Limits::default());
        b.push_text_row(2, ["a"]).unwrap();
        b.skip_row(); // blank row on line 3
        b.push_text_row(4, ["c"]).unwrap();
        let t = b.finish();
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.rows[1].origin.index, 2);
        assert_eq!(t.rows[1].origin.row_no(), 3);
        assert_eq!(t.rows[1].origin.line, 4);
    }

    #[test]
    fn column_lookup_and_width() {
        let mut b = builder(Limits::default());
        b.headers(["a", "b"]).unwrap();
        b.push_text_row(2, ["1", "2", "3"]).unwrap();
        let t = b.finish();
        assert_eq!(t.column("b"), Some(1));
        assert_eq!(t.column("z"), None);
        assert_eq!(t.width(), 3);
        let cols: Vec<_> = t.columns().map(|c| c.name).collect();
        assert_eq!(cols, ["a", "b", ""]);
    }

    #[test]
    fn cell_kinds() {
        assert_eq!(Cell::text("").kind, SourceKind::Empty);
        assert_eq!(Cell::text("x").kind, SourceKind::Text);
        assert_eq!(
            Cell::typed("3", SourceKind::Number).kind,
            SourceKind::Number
        );
    }

    fn kind(e: DataError) -> (LimitKind, Option<u64>) {
        match e {
            DataError::TooLarge { what, row_no, .. } => (what, row_no),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn limits_enforced_in_table_build() {
        let l = Limits::builder()
            .max_rows(2)
            .max_columns(2)
            .max_cell_bytes(3)
            .build();
        let mut b = builder(l);
        assert_eq!(
            kind(b.headers(["a", "b", "c"]).unwrap_err()).0,
            LimitKind::Columns
        );
        assert_eq!(
            kind(b.push_text_row(1, ["a", "b", "c"]).unwrap_err()),
            (LimitKind::Columns, Some(1))
        );
        assert_eq!(
            kind(b.push_text_row(1, ["abcd"]).unwrap_err()),
            (LimitKind::Cell, Some(1))
        );
        assert_eq!(kind(b.headers(["abcd"]).unwrap_err()).0, LimitKind::Cell);
        b.push_text_row(1, ["a"]).unwrap();
        b.push_text_row(2, ["b"]).unwrap();
        assert_eq!(
            kind(b.push_text_row(3, ["c"]).unwrap_err()),
            (LimitKind::Rows, Some(3))
        );
    }

    #[test]
    fn limits_boundaries_pass() {
        let l = Limits::builder()
            .max_rows(2)
            .max_columns(2)
            .max_cell_bytes(3)
            .build();
        let mut b = builder(l);
        b.headers(["abc", "abc"]).unwrap();
        b.push_text_row(1, ["abc", "abc"]).unwrap();
        assert_eq!(b.push_text_row(2, ["", ""]).unwrap(), 2);
    }

    #[test]
    fn limits_100k_rows_20_cols_ok() {
        let mut b = builder(Limits::default());
        b.headers((0..20).map(|i| format!("c{i}"))).unwrap();
        for r in 0..Table::MAX_ROWS as u64 {
            b.push_text_row(r + 2, std::iter::repeat_n("x", 20))
                .unwrap();
        }
        let t = b.finish();
        assert_eq!(t.rows.len(), 100_000);
        assert_eq!(t.rows[99_999].origin.row_no(), 100_000);
    }

    #[test]
    fn table_consts_equal_default_limits() {
        let d = Limits::default();
        assert_eq!(Table::MAX_ROWS, d.max_rows as usize);
        assert_eq!(Table::MAX_COLUMNS, d.max_columns as usize);
        assert_eq!(Table::MAX_CELL_BYTES, d.max_cell_bytes as usize);
        assert_eq!(Table::MAX_INPUT_BYTES as u64, d.max_input_bytes);
        assert_eq!(Table::MAX_CELLS, d.max_cells);
    }

    #[test]
    fn row_no_saturates_on_hostile_index() {
        let o = RowOrigin::new(u64::MAX, 1, None);
        assert_eq!(o.row_no(), u64::MAX);
        let v: Table =
            serde_json::from_str(r#"{"rows":[{"origin":{"index":18446744073709551615}}]}"#)
                .unwrap();
        assert_ne!(v.rows[0].origin.row_no(), 0);
    }

    #[test]
    fn origin_row_no_counts_dropped_blank_rows() {
        let mut b = builder(Limits::default());
        assert_eq!(b.skip_row(), 1);
        assert_eq!(b.skip_row(), 2);
        assert_eq!(b.push_text_row(5, ["a"]).unwrap(), 3);
        let t = b.finish();
        assert_eq!(t.rows[0].origin.row_no(), 3);
        assert_eq!(t.rows[0].origin.line, 5);
    }

    #[test]
    fn failed_push_leaves_builder_counts_untouched() {
        let mut b = builder(
            Limits::builder()
                .max_decoded_bytes(6)
                .max_cell_bytes(4)
                .build(),
        );
        b.headers(["abc"]).unwrap();
        b.headers(["abc"]).unwrap(); // replaces, does not double count
        assert!(b.push_text_row(2, ["abcd", "toolong"]).is_err());
        b.push_text_row(2, ["abc"]).unwrap();
        assert_eq!(
            b.push_text_row(3, ["a"]).unwrap_err().code(),
            "E-LIMIT-DECODED"
        );
    }

    #[test]
    fn push_row_with_keeps_hidden_and_issues() {
        let mut b = builder(Limits::default());
        let issue = Diagnostic::new("E-ROW-RAGGED", Severity::Error, None);
        b.push_row_with(2, vec![Cell::text("a")], true, vec![issue])
            .unwrap();
        let t = b.finish();
        assert!(t.rows[0].hidden);
        assert_eq!(t.rows[0].issues[0].code, "E-ROW-RAGGED");
    }

    #[test]
    fn no_default_features_builds() {
        // Core types are always compiled; run with `--no-default-features` too.
        let t = builder(Limits::default()).finish();
        assert_eq!(t.width(), 0);
    }

    #[test]
    fn row_limit_counts_kept_rows_not_dropped_ones() {
        let mut b = builder(Limits::builder().max_rows(2).build());
        b.skip_row();
        b.push_text_row(3, ["a"]).unwrap();
        b.skip_row();
        b.push_text_row(5, ["b"]).unwrap();
        let e = b.push_text_row(6, ["c"]).unwrap_err();
        assert_eq!(e.code(), "E-LIMIT-ROWS");
    }

    #[test]
    fn total_cells_are_limited_before_allocation_and_padding() {
        let mut b = builder(Limits::builder().max_cells(5).build());
        b.push_text_row(1, ["a", "b", "c"]).unwrap();
        let e = b.push_text_row(2, ["a", "b", "c"]).unwrap_err();
        assert_eq!(e.code(), "E-LIMIT-CELLS");
        b.push_text_row(2, ["a", "b"]).unwrap();
        // Padding is charged too.
        let e = b.pad_rows_to(4).unwrap_err();
        assert_eq!(e.code(), "E-LIMIT-CELLS");
        assert_eq!(b.finish().rows[0].cells.len(), 3, "nothing was allocated");
    }

    #[test]
    fn decoded_total_is_limited() {
        let mut b = builder(Limits::builder().max_decoded_bytes(5).build());
        b.push_text_row(1, ["abc"]).unwrap();
        let e = b.push_text_row(2, ["abc"]).unwrap_err();
        assert_eq!(e.code(), "E-LIMIT-DECODED");
    }

    #[test]
    fn diagnostic_text_is_clipped() {
        let d = Diagnostic::new("W-X", Severity::Warning, Some(&"x".repeat(100)));
        assert_eq!(d.text.as_deref().map(str::len), Some(40));
    }

    #[test]
    fn table_json_is_camel_case_and_round_trips() {
        let mut b = builder(Limits::default());
        b.headers(["a"]).unwrap();
        b.push_text_row(2, ["x"]).unwrap();
        let t = b.finish();
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["source"]["format"], "csv");
        assert_eq!(v["headerDecision"]["needsConfirmation"], false);
        assert_eq!(v["rows"][0]["origin"]["index"], 0);
        assert_eq!(v["rows"][0]["cells"][0]["kind"], "text");
        let back: Table = serde_json::from_value(v).unwrap();
        assert_eq!(back, t);
    }

    #[test]
    fn limit_kind_codes_are_stable() {
        assert_eq!(LimitKind::Rows.code(), "E-LIMIT-ROWS");
        assert_eq!(LimitKind::ZipRatio.code(), "E-LIMIT-ZIP-RATIO");
        assert_eq!(LimitKind::XmlDepth.code(), "E-LIMIT-XML-DEPTH");
    }
}
