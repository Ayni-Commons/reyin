//! Step 1 of the batch job: pick a data file and see how it was read (mockup P-19).
//!
//! This module holds what the screen shows and what crosses the [`BatchApi`](crate::screens::BatchApi)
//! for this step: the choices a person can make about how a file is read, the summary the host
//! returns, one page of rows, the notes and the plain-words text of every read error. The
//! [`DataState`] enum is the screen's own state, one variant (or kind) for each mockup state this
//! build can reach.
//!
//! **Mockup states built** (numbers of P-19): 1 empty, 2 dragging, 3 reading, 4 loaded, 5 loaded
//! large, 7 separator or encoding unsure, 8 header found, 9 notes, 10 cannot read, 11 over a
//! limit, 13 file type not supported (old Excel format and, in this build, any workbook), 14 empty
//! file, 16 file changed on disk, 17 odd text (the same states with hostile text: it is shown as
//! text). **Left out** ([`NOT_BUILT`]): 6 several sheets, 12 damaged or locked workbook and 15
//! merged cells, because this build has no spreadsheet reader (facade feature `xlsx` is off), so
//! the states cannot be reached.
//!
//! Row numbers are `row_no` (the position among the data rows, counted before any filtering) with
//! the physical line as secondary text: "row 7 (line 9)" ([`RowView::label`]).
//!
//! Nothing here holds a path. A dropped file's path is only a hint for the open dialog
//! ([`FileHint`]); the file is read through a [`FileHandle`] that only
//! the host's picker can make.

use super::job::BatchJob;
use crate::screens::api::{ApiError, FileHandle, TableHandle};
use crate::screens::text::{DisplayText, display_text};
use std::path::{Path, PathBuf};

/// The longest file name shown, in characters.
pub const MAX_FILE_NAME_CHARS: usize = 80;
/// The longest column name shown, in characters.
pub const MAX_COLUMN_NAME_CHARS: usize = 80;
/// The longest cell shown, in characters. A cell is cut here; the file is not changed.
pub const MAX_CELL_CHARS: usize = 120;
/// The most columns shown (the column limit of the reader).
pub const MAX_SHOWN_COLUMNS: usize = 512;
/// The most rows kept and drawn on screen, whatever the file size. Every row of the file is still
/// used when it prints; the screen only shows the first ones.
pub const MAX_ROWS_SHOWN: usize = 1_000;
/// How many rows the summary of a read carries (the first rows of the file).
pub const FIRST_ROWS: usize = 6;
/// From this many rows a file is "large": the screen says rows load as you scroll.
pub const LARGE_ROWS: u64 = 10_000;
/// The most row numbers a note names; the rest are counted.
pub const NOTE_EXAMPLES: usize = 5;

/// The limits of a read, as the person is told them. They equal the limits in force in the
/// reader (`reyin_data::Limits::default()`); a test of the desktop host asserts it.
#[derive(Clone, Copy, Debug)]
pub struct DataLimits;

impl DataLimits {
    /// Data rows, the header excluded.
    pub const MAX_ROWS: u32 = 100_000;
    /// Columns.
    pub const MAX_COLUMNS: u32 = 512;
    /// Input bytes (64 MiB).
    pub const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
    /// Bytes of one cell.
    pub const MAX_CELL_BYTES: u32 = 65_536;
    /// Cells of a whole table.
    pub const MAX_CELLS: u64 = 5_000_000;
    /// Decoded text bytes in total (64 MiB).
    pub const MAX_DECODED_BYTES: u64 = 64 * 1024 * 1024;
    /// Bytes of one line of a JSON lines file (1 MiB).
    pub const MAX_LINE_BYTES: u32 = 1024 * 1024;
}

/// `1234567` as `1,234,567`.
#[must_use]
pub fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A size in plain words: `38 MB`, `12 KB`, `900 bytes`. Whole megabytes and kilobytes, rounded up.
#[must_use]
pub fn size_text(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    if bytes >= MB {
        format!("{} MB", group_thousands(bytes.div_ceil(MB)))
    } else if bytes >= KB {
        format!("{} KB", bytes.div_ceil(KB))
    } else {
        format!("{bytes} bytes")
    }
}

/// "Up to 100,000 rows, 512 columns and 64 MB. Nothing leaves this computer." (stated on the
/// empty state and every error, UI plan section 2).
#[must_use]
pub fn limits_text() -> String {
    format!(
        "Up to {} rows, {} columns and {}. Nothing leaves this computer.",
        group_thousands(u64::from(DataLimits::MAX_ROWS)),
        group_thousands(u64::from(DataLimits::MAX_COLUMNS)),
        size_text(DataLimits::MAX_INPUT_BYTES),
    )
}

/// The file formats this build reads, as the person picks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatChoice {
    /// Comma, semicolon or other separated text.
    Csv,
    /// Tab separated text.
    Tsv,
    /// A JSON array of flat objects.
    Json,
    /// One JSON object per line.
    Ndjson,
}

impl FormatChoice {
    /// Every format, for the "File type" list.
    pub const ALL: [Self; 4] = [Self::Csv, Self::Tsv, Self::Json, Self::Ndjson];

    /// The name shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::Json => "JSON",
            Self::Ndjson => "JSON lines",
        }
    }

    /// The format of a capability extension (`csv`, `tsv`, `json`, `ndjson`).
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.extension() == ext)
    }

    /// The extension the engine names the format with.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Json => "json",
            Self::Ndjson => "ndjson",
        }
    }

    /// Whether the format has an encoding and a separator to choose (text tables).
    #[must_use]
    pub const fn is_delimited(self) -> bool {
        matches!(self, Self::Csv | Self::Tsv)
    }
}

/// A text encoding the person can choose when the guess looks wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodingChoice {
    /// UTF-8.
    Utf8,
    /// Windows-1252 (Western European, what older spreadsheet exports use).
    Windows1252,
    /// UTF-16, little endian.
    Utf16Le,
    /// UTF-16, big endian.
    Utf16Be,
}

impl EncodingChoice {
    /// Every choice, in the order of the list.
    pub const ALL: [Self; 4] = [Self::Utf8, Self::Windows1252, Self::Utf16Le, Self::Utf16Be];

    /// The name shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Windows1252 => "Windows-1252",
            Self::Utf16Le => "UTF-16 (little endian)",
            Self::Utf16Be => "UTF-16 (big endian)",
        }
    }
}

/// A separator the person can choose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelimiterChoice {
    /// `,`.
    Comma,
    /// `;`.
    Semicolon,
    /// A tab.
    Tab,
    /// `|`.
    Pipe,
}

impl DelimiterChoice {
    /// Every choice, in the order of the list.
    pub const ALL: [Self; 4] = [Self::Comma, Self::Semicolon, Self::Tab, Self::Pipe];

    /// The name shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Comma => "Comma",
            Self::Semicolon => "Semicolon",
            Self::Tab => "Tab",
            Self::Pipe => "Vertical bar",
        }
    }
}

/// Where the column names are. The default is "present" (the first row), because guessing is off
/// until the person asks for it (RR-08).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeaderChoice {
    /// The first row holds the column names.
    #[default]
    Present,
    /// Find out from the cells; the result needs the person's confirmation.
    Auto,
    /// There are no column names.
    Absent,
}

impl HeaderChoice {
    /// Every choice, in the order of the list.
    pub const ALL: [Self; 3] = [Self::Present, Self::Auto, Self::Absent];

    /// The name shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Present => "Column names are in row 1",
            Self::Auto => "Find the column names for me",
            Self::Absent => "There are no column names",
        }
    }
}

/// How the person wants a file read. Everything but `header` is `None` until they choose it; the
/// reader then detects it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadChoices {
    /// The file type; `None` detects it from the content and the name.
    pub format: Option<FormatChoice>,
    /// The text encoding; `None` detects it.
    pub encoding: Option<EncodingChoice>,
    /// The separator; `None` detects it.
    pub delimiter: Option<DelimiterChoice>,
    /// Where the column names are.
    pub header: HeaderChoice,
}

/// Where the open dialog should start. **Untrusted:** it comes from a drop, the path of which the
/// page supplies. The host uses it for the dialog's start folder and offered file name and for
/// nothing else; the file is never opened from it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileHint {
    /// The folder to start in.
    pub folder: Option<PathBuf>,
    /// The file name to offer.
    pub file_name: Option<DisplayText>,
}

impl FileHint {
    /// The hint a dropped path gives: its folder and its name, nothing is read.
    #[must_use]
    pub fn from_dropped(path: &Path) -> Self {
        Self {
            folder: path.parent().map(Path::to_path_buf),
            file_name: path
                .file_name()
                .map(|n| display_text(&n.to_string_lossy(), MAX_FILE_NAME_CHARS)),
        }
    }
}

/// The file the person chose in the dialog: the handle for reading it, its name and its size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedFile {
    /// Pass it to `read_data` and `check_unchanged`.
    pub handle: FileHandle,
    /// The file's name, for the screen.
    pub name: DisplayText,
    /// The size, if the host could read it.
    pub size_bytes: Option<u64>,
}

/// One row of the file as the screen shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowView {
    /// The persisted row number: position among the data rows, from 1.
    pub row_no: u64,
    /// The physical line (or record number) in the file, for display only.
    pub line: u64,
    /// The cells, each cut to [`MAX_CELL_CHARS`].
    pub cells: Vec<DisplayText>,
}

impl RowView {
    /// A row from raw cell texts: every cell is cleaned and cut.
    #[must_use]
    pub fn new<S: AsRef<str>>(row_no: u64, line: u64, cells: &[S]) -> Self {
        Self {
            row_no,
            line,
            cells: cells
                .iter()
                .take(MAX_SHOWN_COLUMNS)
                .map(|c| display_text(c.as_ref(), MAX_CELL_CHARS))
                .collect(),
        }
    }

    /// "row 7 (line 9)": the row number and, as secondary text, the line.
    #[must_use]
    pub fn label(&self) -> String {
        format!(
            "row {} (line {})",
            group_thousands(self.row_no),
            group_thousands(self.line)
        )
    }
}

/// What a note is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind {
    /// Rows whose cell count differs from the column names (marked as problems).
    RowsOffShape,
    /// Short rows padded with empty cells.
    RowsPadded,
    /// Blank rows dropped (their numbers still count).
    BlankRowsDropped,
    /// Column names that appeared twice and were renamed.
    DuplicateHeaders,
    /// Control or invisible characters in cells.
    UnusualCharacters,
    /// The separator was guessed from the content, not taken from the file type.
    SeparatorGuessed,
    /// Anything else the reader noted.
    Other,
}

/// A note about the file ("Things to know about this file").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataNote {
    /// What it is about.
    pub kind: NoteKind,
    /// How many rows or places it concerns.
    pub count: u64,
    /// Up to [`NOTE_EXAMPLES`] row numbers.
    pub rows: Vec<u64>,
}

impl DataNote {
    /// The note in plain words (fixed sentences and numbers only).
    #[must_use]
    pub fn sentence(&self) -> String {
        let n = group_thousands(self.count);
        let plural = if self.count == 1 { "" } else { "s" };
        let which = if self.rows.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = self.rows.iter().map(|r| group_thousands(*r)).collect();
            let more = self.count.saturating_sub(self.rows.len() as u64);
            if more > 0 {
                format!(
                    " (rows {} and {} more)",
                    list.join(", "),
                    group_thousands(more)
                )
            } else {
                format!(
                    " (row{} {})",
                    if list.len() == 1 { "" } else { "s" },
                    list.join(", ")
                )
            }
        };
        match self.kind {
            NoteKind::RowsOffShape => format!(
                "{n} row{plural} do{} not have as many cells as the column names{which}. They are marked as problems.",
                if self.count == 1 { "es" } else { "" }
            ),
            NoteKind::RowsPadded => format!(
                "{n} row{plural} {} shorter than the column names{which}. Missing cells are empty.",
                if self.count == 1 { "is" } else { "are" }
            ),
            NoteKind::BlankRowsDropped => format!(
                "{n} blank row{plural} {} dropped{which}. Row numbers still count them.",
                if self.count == 1 { "was" } else { "were" }
            ),
            NoteKind::DuplicateHeaders => format!(
                "{n} column name{plural} appeared more than once and {} renamed.",
                if self.count == 1 { "was" } else { "were" }
            ),
            NoteKind::UnusualCharacters => {
                "Some cells hold control or invisible characters. They are left out of this view and checked again before anything prints.".to_owned()
            }
            NoteKind::SeparatorGuessed => {
                "The separator was guessed from the content of the file.".to_owned()
            }
            NoteKind::Other => "The file has other notes that do not stop you.".to_owned(),
        }
    }
}

/// What the reader is unsure about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsure {
    /// The text encoding was guessed and may be wrong ("some letters look wrong").
    Encoding,
    /// The separator may be wrong (everything landed in one column).
    Separator,
}

/// Why the header decision was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderWhy {
    /// The default: the first row.
    Default,
    /// The person said so.
    Requested,
    /// Found from the cell types.
    Detected,
    /// The file has no rows.
    NoRows,
}

/// The raw parts of a [`DataSummary`], as the host reads them. [`DataSummary::from_parts`] cleans
/// every text and bounds every list.
#[derive(Clone, Debug)]
pub struct DataParts<'a> {
    /// The table the host holds.
    pub table: TableHandle,
    /// The file name.
    pub file_name: &'a str,
    /// The format read.
    pub format: FormatChoice,
    /// The encoding label, if the format has one.
    pub encoding: Option<&'a str>,
    /// The separator, only when it was chosen explicitly.
    pub delimiter: Option<DelimiterChoice>,
    /// What the reader is unsure about.
    pub unsure: Option<Unsure>,
    /// The decided header mode (never `Auto`).
    pub header: HeaderChoice,
    /// Why.
    pub header_why: HeaderWhy,
    /// Whether the person must confirm the decision.
    pub header_needs_confirmation: bool,
    /// Kept data rows.
    pub rows: u64,
    /// The column names.
    pub columns: Vec<&'a str>,
    /// The file size.
    pub size_bytes: u64,
    /// The notes.
    pub notes: Vec<DataNote>,
    /// The first rows.
    pub first_rows: Vec<RowView>,
}

/// What the host says about a file it read. Every text is a [`DisplayText`]; the table itself
/// stays in the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataSummary {
    /// The held table.
    pub table: TableHandle,
    /// The file name.
    pub file_name: DisplayText,
    /// The format read.
    pub format: FormatChoice,
    /// The encoding label as the reader reports it.
    pub encoding: Option<DisplayText>,
    /// The separator, only when it was chosen explicitly.
    pub delimiter: Option<DelimiterChoice>,
    /// What the reader is unsure about.
    pub unsure: Option<Unsure>,
    /// The decided header mode (never `Auto`).
    pub header: HeaderChoice,
    /// Why.
    pub header_why: HeaderWhy,
    /// Whether the person must confirm the decision before going on.
    pub header_needs_confirmation: bool,
    /// Kept data rows (blank rows dropped are not counted; their numbers are).
    pub rows: u64,
    /// The column names.
    pub columns: Vec<DisplayText>,
    /// The file size in bytes.
    pub size_bytes: u64,
    /// The notes.
    pub notes: Vec<DataNote>,
    /// The first rows (at most [`FIRST_ROWS`]).
    pub first_rows: Vec<RowView>,
}

impl DataSummary {
    /// Name the columns in `hidden` by their position ("Column 4"), whatever the file called them.
    /// A secret variable reads these columns: in a file with no header row the name is the first
    /// value of the column. The old names are not kept, so no screen can print them again.
    pub fn name_by_position(&mut self, hidden: &std::collections::BTreeSet<usize>) {
        for &c in hidden {
            if let Some(name) = self.columns.get_mut(c) {
                *name = display_text(&format!("Column {}", c + 1), MAX_COLUMN_NAME_CHARS);
            }
        }
    }

    /// Build from raw parts: texts are cleaned and cut, lists are bounded.
    #[must_use]
    pub fn from_parts(parts: DataParts<'_>) -> Self {
        let mut notes = parts.notes;
        for note in &mut notes {
            note.rows.truncate(NOTE_EXAMPLES);
        }
        let mut first_rows = parts.first_rows;
        first_rows.truncate(FIRST_ROWS);
        Self {
            table: parts.table,
            file_name: display_text(parts.file_name, MAX_FILE_NAME_CHARS),
            format: parts.format,
            encoding: parts.encoding.map(|e| display_text(e, 32)),
            delimiter: parts.delimiter,
            unsure: parts.unsure,
            header: parts.header,
            header_why: parts.header_why,
            header_needs_confirmation: parts.header_needs_confirmation,
            rows: parts.rows,
            columns: parts
                .columns
                .iter()
                .take(MAX_SHOWN_COLUMNS)
                .map(|c| display_text(c, MAX_COLUMN_NAME_CHARS))
                .collect(),
            size_bytes: parts.size_bytes,
            notes,
            first_rows,
        }
    }

    /// Whether the file is large enough that rows load as you scroll.
    #[must_use]
    pub fn is_large(&self) -> bool {
        self.rows >= LARGE_ROWS
    }

    /// "142 rows · 8 columns · UTF-8 · 38 MB": the line under the file name.
    #[must_use]
    pub fn facts_line(&self) -> String {
        let mut parts = vec![
            format!(
                "{} row{}",
                group_thousands(self.rows),
                if self.rows == 1 { "" } else { "s" }
            ),
            format!(
                "{} column{}",
                group_thousands(self.columns.len() as u64),
                if self.columns.len() == 1 { "" } else { "s" }
            ),
        ];
        if let Some(e) = &self.encoding {
            parts.push(e.to_string());
        }
        if let Some(d) = self.delimiter {
            parts.push(format!("{} separated", d.label().to_lowercase()));
        }
        parts.push(size_text(self.size_bytes));
        parts.join(" \u{b7} ")
    }

    /// One sentence about the header decision, when the reader made it from the content.
    #[must_use]
    pub fn header_sentence(&self) -> Option<&'static str> {
        match (self.header_why, self.header) {
            (HeaderWhy::Detected, HeaderChoice::Present) => {
                Some("Reyin found column names in the first row. Check that this is right.")
            }
            (HeaderWhy::Detected, _) => Some(
                "Reyin found no column names in the first row, so every row is data. Check that this is right.",
            ),
            _ => None,
        }
    }
}

// ---- errors in plain words ---------------------------------------------------------------------

/// Which failure state a read error belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// P-19 state 10: the file could not be read.
    CannotRead,
    /// P-19 state 11: over a named limit.
    OverLimit,
    /// P-19 state 13: a file type this build does not read.
    UnsupportedFormat,
    /// P-19 state 14: no rows.
    EmptyFile,
}

/// The plain-words text of one read error code: what happened, why, and what to do.
#[derive(Clone, Copy, Debug)]
pub struct CodeText {
    /// The stable code (shown only in the Details disclosure).
    pub code: &'static str,
    /// Which failure state it belongs to.
    pub kind: FailureKind,
    /// What happened.
    pub sentence: &'static str,
    /// Why.
    pub cause: &'static str,
    /// What to do.
    pub fix: &'static str,
}

const fn text(
    code: &'static str,
    kind: FailureKind,
    sentence: &'static str,
    cause: &'static str,
    fix: &'static str,
) -> CodeText {
    CodeText {
        code,
        kind,
        sentence,
        cause,
        fix,
    }
}

use FailureKind::{CannotRead, OverLimit, UnsupportedFormat};

const RESAVE_CSV: &str =
    "Open it in your spreadsheet app, save it again as CSV, and choose it here again.";
const SPLIT: &str = "Split the file into smaller files and run them one after another.";

/// Every code a text reader can fail with, and the sentence, the cause and the fix for each.
/// Codes never appear in the sentence; they are shown only in Details.
pub const CODE_TABLE: &[CodeText] = &[
    text(
        "E-FORMAT-REQUIRED",
        CannotRead,
        "Reyin could not tell what kind of file this is.",
        "The file type was not chosen and could not be found out.",
        "Pick the file type in the list and try again.",
    ),
    text(
        "E-FORMAT-MISMATCH",
        UnsupportedFormat,
        "This is not a text file. It looks like a spreadsheet workbook or an archive.",
        "Reyin reads CSV, TSV, JSON and JSON lines files here.",
        "In your spreadsheet app, choose Save As and pick CSV, then choose the new file here.",
    ),
    text(
        "E-ENC-INVALID",
        CannotRead,
        "Some of the text could not be read with the chosen text encoding.",
        "The file was saved with a different encoding than the one used to read it.",
        "Pick another text encoding in the list, or save the file again as UTF-8 CSV.",
    ),
    text(
        "E-ENC-UNSUPPORTED",
        CannotRead,
        "The text encoding of this file is not supported.",
        "Reyin reads UTF-8, Windows-1252 and UTF-16 files.",
        "Save the file again as UTF-8 CSV and choose it here again.",
    ),
    text(
        "E-ENC-BOM-MISMATCH",
        CannotRead,
        "The start of the file says one text encoding and the choice says another.",
        "The file begins with a mark for a different encoding than the one picked.",
        "Let Reyin detect the encoding, or save the file again as UTF-8 CSV.",
    ),
    text(
        "E-NUL",
        CannotRead,
        "The file holds empty bytes, so it is probably not a text file.",
        "Text tables do not contain zero bytes. Binary files and some exports do.",
        "Check that you picked the right file, or save it again as CSV.",
    ),
    text(
        "E-TIMEOUT",
        CannotRead,
        "Reading the file took too long, so Reyin stopped.",
        "The file is very large or very complicated.",
        "Split the file into smaller files and try again.",
    ),
    text(
        "E-CANCELLED",
        CannotRead,
        "You stopped reading the file.",
        "The Cancel button was pressed.",
        "Choose the file again when you are ready.",
    ),
    text(
        "E-UNSUPPORTED",
        UnsupportedFormat,
        "This version of Reyin does not read this kind of file.",
        "Spreadsheet workbooks are not read yet. CSV, TSV, JSON and JSON lines are.",
        "In your spreadsheet app, choose Save As and pick CSV, then choose the new file here.",
    ),
    text(
        "E-IO",
        CannotRead,
        "The file could not be opened or read.",
        "It may have been moved, deleted, locked by another program, or you may not be allowed to read it.",
        "Check that the file is still there and not open in another program, then choose it again.",
    ),
    text(
        "E-CSV-STRAY-QUOTE",
        CannotRead,
        "A quote mark is in the wrong place in the file.",
        "A quote inside a value that is not quoted, or text after a closing quote.",
        RESAVE_CSV,
    ),
    text(
        "E-CSV-UNTERMINATED",
        CannotRead,
        "The file ends in the middle of a quoted value, so the last rows are cut off.",
        "A quote was opened and never closed.",
        RESAVE_CSV,
    ),
    text(
        "E-OPT-DELIMITER",
        CannotRead,
        "That separator cannot be used for this file.",
        "The separator chosen clashes with the quote mark or the line breaks.",
        "Pick another separator in the list.",
    ),
    text(
        "E-JSON-SHAPE",
        CannotRead,
        "This JSON file is not a list of records.",
        "Reyin reads a list of flat records, one record for each label row.",
        "Export the data as a flat list of records, or as CSV.",
    ),
    text(
        "E-JSON-NESTED",
        CannotRead,
        "A record in this JSON file holds another record or list.",
        "Only flat records, with one value per name, can become label rows.",
        "Export the data as a flat list of records, or as CSV.",
    ),
    text(
        "E-JSON-DUPLICATE-KEY",
        CannotRead,
        "A record in this JSON file has the same name twice.",
        "It is not clear which of the two values to use.",
        "Remove the repeated name from the file and choose it again.",
    ),
    text(
        "E-JSON-SYNTAX",
        CannotRead,
        "This JSON file is damaged: it is not valid JSON.",
        "A bracket, quote or comma is missing or in the wrong place.",
        "Open the file in the program that made it, export it again, and choose the new file.",
    ),
    text(
        "E-FORMAT-UNSUPPORTED",
        UnsupportedFormat,
        "This workbook is protected, damaged or in a form Reyin does not read.",
        "Reyin cannot open it and cannot ask for a password.",
        "Remove the password in your spreadsheet app, or export the sheet as CSV.",
    ),
    text(
        "E-LIMIT-INPUT",
        OverLimit,
        "This file is larger than Reyin reads in one batch.",
        "Larger files could fill the memory of this computer.",
        SPLIT,
    ),
    text(
        "E-LIMIT-ROWS",
        OverLimit,
        "This file has more rows than Reyin reads in one batch.",
        "Larger files could fill the memory of this computer.",
        SPLIT,
    ),
    text(
        "E-LIMIT-COLUMNS",
        OverLimit,
        "This file has more columns than Reyin reads.",
        "A label rarely needs this many columns, and each one costs memory.",
        "Remove the columns you do not need and choose the file again.",
    ),
    text(
        "E-LIMIT-CELL",
        OverLimit,
        "A cell in this file is longer than Reyin accepts.",
        "A very long value is usually a mistake, such as a whole document in one cell.",
        "Shorten that value in the file and choose it again.",
    ),
    text(
        "E-LIMIT-CELLS",
        OverLimit,
        "This file holds more cells in total than Reyin reads.",
        "Many rows and many columns together are too much to hold.",
        SPLIT,
    ),
    text(
        "E-LIMIT-DECODED",
        OverLimit,
        "The text of this file is larger than Reyin reads once it is decoded.",
        "Some encodings take more space once they are turned into text.",
        SPLIT,
    ),
    text(
        "E-LIMIT-LINE",
        OverLimit,
        "A line in this file is longer than Reyin accepts.",
        "Each record of a JSON lines file must fit on one line of limited length.",
        "Shorten the long record or split the file.",
    ),
];

/// The codes a text reader can report, for the test that every one has its text.
pub const READER_CODES: &[&str] = &[
    "E-FORMAT-REQUIRED",
    "E-FORMAT-MISMATCH",
    "E-ENC-INVALID",
    "E-ENC-UNSUPPORTED",
    "E-ENC-BOM-MISMATCH",
    "E-NUL",
    "E-TIMEOUT",
    "E-CANCELLED",
    "E-UNSUPPORTED",
    "E-IO",
    "E-CSV-STRAY-QUOTE",
    "E-CSV-UNTERMINATED",
    "E-OPT-DELIMITER",
    "E-JSON-SHAPE",
    "E-JSON-NESTED",
    "E-JSON-DUPLICATE-KEY",
    "E-JSON-SYNTAX",
    "E-FORMAT-UNSUPPORTED",
    "E-LIMIT-INPUT",
    "E-LIMIT-ROWS",
    "E-LIMIT-COLUMNS",
    "E-LIMIT-CELL",
    "E-LIMIT-CELLS",
    "E-LIMIT-DECODED",
    "E-LIMIT-LINE",
];

/// The text of a code, if it is one of the reader's.
#[must_use]
pub fn describe_code(code: &str) -> Option<&'static CodeText> {
    CODE_TABLE.iter().find(|t| t.code == code)
}

/// The `'static` spelling of a code the table knows (so an [`ApiError`] can carry it), or `None`.
#[must_use]
pub fn known_code(code: &str) -> Option<&'static str> {
    describe_code(code).map(|t| t.code)
}

/// "The limit is 100,000 rows." for a limit code; the numbers are [`DataLimits`].
#[must_use]
pub fn limit_phrase(code: &str) -> Option<String> {
    let text = match code {
        "E-LIMIT-INPUT" => format!("The limit is {}.", size_text(DataLimits::MAX_INPUT_BYTES)),
        "E-LIMIT-ROWS" => format!(
            "The limit is {} rows.",
            group_thousands(u64::from(DataLimits::MAX_ROWS))
        ),
        "E-LIMIT-COLUMNS" => format!(
            "The limit is {} columns.",
            group_thousands(u64::from(DataLimits::MAX_COLUMNS))
        ),
        "E-LIMIT-CELL" => format!(
            "The limit is {} for one cell.",
            size_text(u64::from(DataLimits::MAX_CELL_BYTES))
        ),
        "E-LIMIT-CELLS" => format!(
            "The limit is {} cells in all.",
            group_thousands(DataLimits::MAX_CELLS)
        ),
        "E-LIMIT-DECODED" => format!(
            "The limit is {} of text.",
            size_text(DataLimits::MAX_DECODED_BYTES)
        ),
        "E-LIMIT-LINE" => format!(
            "The limit is {} for one line.",
            size_text(u64::from(DataLimits::MAX_LINE_BYTES))
        ),
        _ => return None,
    };
    Some(text)
}

/// What kind of file a name looks like, for the "not supported" wording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsupportedKind {
    /// `.xls`.
    LegacyExcel,
    /// `.xlsx`, `.xlsm`, `.xlsb`, `.ods`.
    Workbook,
    /// Anything else.
    Other,
}

impl UnsupportedKind {
    /// Look at the end of a file name.
    #[must_use]
    pub fn of_name(name: &str) -> Self {
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "xls" => Self::LegacyExcel,
            "xlsx" | "xlsm" | "xlsb" | "ods" => Self::Workbook,
            _ => Self::Other,
        }
    }
}

/// A read that failed, as the screen explains it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// Which state.
    pub kind: FailureKind,
    /// The file's name.
    pub file_name: DisplayText,
    /// The code for the Details disclosure.
    pub code: &'static str,
    /// The row the engine named, if any.
    pub row_no: Option<u64>,
    /// What the file looks like, for the unsupported-type wording.
    pub unsupported: UnsupportedKind,
}

/// The code used when the error carries none we know.
pub const UNKNOWN_CODE: &str = "unknown";
/// The code of a build that has no file dialog (an [`ApiError`] with [`ApiError::CODE_NO_DIALOG`]).
const NO_DIALOG: &str = "no_dialog";

const NO_DIALOG_TEXT: CodeText = CodeText {
    code: NO_DIALOG,
    kind: CannotRead,
    sentence: "This build of Reyin has no file dialog, so it cannot open a data file.",
    cause: "Choosing a file needs the Reyin desktop app.",
    fix: "Open the data file in the Reyin desktop app.",
};

const GENERIC: CodeText = CodeText {
    code: UNKNOWN_CODE,
    kind: CannotRead,
    sentence: "Reyin could not read this file.",
    cause: "Something went wrong while reading it.",
    fix: "Try again, or save the file again as CSV and choose the new file.",
};

impl Failure {
    /// The failure an [`ApiError`] from `read_data` means for the file `name`.
    #[must_use]
    pub fn from_error(name: &DisplayText, error: &ApiError) -> Self {
        let known = error.code.and_then(describe_code);
        let no_dialog = error.code == Some(ApiError::CODE_NO_DIALOG);
        Self {
            kind: known.map_or(CannotRead, |t| t.kind),
            file_name: name.clone(),
            code: if no_dialog {
                NO_DIALOG
            } else {
                known.map_or(UNKNOWN_CODE, |t| t.code)
            },
            row_no: error.row_no,
            unsupported: UnsupportedKind::of_name(name.as_str()),
        }
    }

    /// The failure of a file that has no data rows.
    #[must_use]
    pub fn empty(name: &DisplayText) -> Self {
        Self {
            kind: FailureKind::EmptyFile,
            file_name: name.clone(),
            code: "no_rows",
            row_no: None,
            unsupported: UnsupportedKind::Other,
        }
    }

    /// Whether this is only the person's own Cancel (shown as nothing, not as an error).
    #[must_use]
    pub fn is_cancel(&self) -> bool {
        self.code == "E-CANCELLED"
    }

    fn table(&self) -> &'static CodeText {
        if self.code == NO_DIALOG {
            return &NO_DIALOG_TEXT;
        }
        describe_code(self.code).unwrap_or(&GENERIC)
    }

    /// The heading of the state.
    #[must_use]
    pub fn heading(&self) -> &'static str {
        match self.kind {
            FailureKind::CannotRead if self.code == NO_DIALOG => {
                "We could not open the file picker"
            }
            FailureKind::CannotRead => "We could not read this file",
            FailureKind::OverLimit => "This file is too big",
            FailureKind::UnsupportedFormat => match self.unsupported {
                UnsupportedKind::LegacyExcel => "This file type is too old",
                _ => "This file type is not supported here",
            },
            FailureKind::EmptyFile => "This file is empty",
        }
    }

    /// What happened, in one or two sentences, with the file name.
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        let name = self.file_name.as_str();
        let text = match self.kind {
            FailureKind::EmptyFile => format!(
                "{name} has no rows. There is nothing to print. The file has column names only, or nothing at all."
            ),
            FailureKind::UnsupportedFormat => match self.unsupported {
                UnsupportedKind::LegacyExcel => {
                    format!("{name} is an old Excel format. Reyin does not read .xls files.")
                }
                UnsupportedKind::Workbook => format!(
                    "{name} is a spreadsheet workbook. This version of Reyin reads CSV, TSV, JSON and JSON lines files, not workbooks."
                ),
                UnsupportedKind::Other => format!("{name}: {}", self.table().sentence),
            },
            FailureKind::OverLimit => {
                let limit = limit_phrase(self.code).unwrap_or_default();
                format!("{} {limit}", self.table().sentence)
            }
            FailureKind::CannotRead if self.code == NO_DIALOG => self.table().sentence.to_owned(),
            FailureKind::CannotRead => format!("{name}: {}", self.table().sentence),
        };
        display_text(text.trim(), 300)
    }

    /// Why it happened.
    #[must_use]
    pub fn cause(&self) -> &'static str {
        match self.kind {
            FailureKind::EmptyFile => "A file with no rows would print no labels.",
            _ => self.table().cause,
        }
    }

    /// What to do.
    #[must_use]
    pub fn fix(&self) -> &'static str {
        match self.kind {
            FailureKind::EmptyFile => {
                "Add rows in your spreadsheet app, save, and choose the file again."
            }
            FailureKind::UnsupportedFormat
                if self.unsupported != UnsupportedKind::Other
                    && self.code != "E-FORMAT-UNSUPPORTED" =>
            {
                "In your spreadsheet app, choose Save As and pick CSV, then choose the new file here."
            }
            _ => self.table().fix,
        }
    }

    /// The Details disclosure: the code and the row, nothing from the file.
    #[must_use]
    pub fn details(&self) -> String {
        match self.row_no {
            Some(row) => format!("read: {} (row {})", self.code, group_thousands(row)),
            None => format!("read: {}", self.code),
        }
    }
}

// ---- the states of the screen ------------------------------------------------------------------

/// The states of mockup P-19 that cannot be reached in this build, with the reason.
pub const NOT_BUILT: [(u8, &str); 3] = [
    (6, "several sheets: this build reads no workbook"),
    (
        12,
        "damaged or locked workbook: this build reads no workbook",
    ),
    (15, "merged cells: this build reads no workbook"),
];

/// The numbers of the P-19 states this module builds.
pub const BUILT: [u8; 14] = [1, 2, 3, 4, 5, 7, 8, 9, 10, 11, 13, 14, 16, 17];

/// What a loaded file's screen looks like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadedKind {
    /// P-19 state 4.
    Plain,
    /// P-19 state 5: rows load as you scroll.
    Large,
    /// P-19 state 8: the reader decided where the column names are and the person must confirm.
    HeaderFound,
    /// P-19 state 9: things to know about the file.
    Notes,
    /// P-19 state 7: encoding or separator unsure; the person must check the sample.
    Unsure(Unsure),
    /// P-19 state 16: the file on disk is not the one that was read.
    Changed,
}

/// A loaded file as the screen draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedView {
    /// What the host said.
    pub summary: DataSummary,
    /// Which state of the mockup this is.
    pub kind: LoadedKind,
    /// The rows shown so far (the first rows, then every "show more" page).
    pub rows: Vec<RowView>,
    /// Whether the file has rows that are not shown yet.
    pub more_rows: bool,
    /// Whether Next is enabled: every decision the reader left to the person is taken.
    pub can_continue: bool,
}

impl LoadedView {
    /// Whether there are rows to ask for: fewer shown than the file has and than the screen keeps.
    pub fn refresh_more_rows(&mut self) {
        let keep = (self.summary.rows).min(MAX_ROWS_SHOWN as u64);
        self.more_rows = (self.rows.len() as u64) < keep;
    }

    /// How many rows the next page asks for: a page, but never past [`MAX_ROWS_SHOWN`].
    #[must_use]
    pub fn next_page_limit(&self) -> u32 {
        let room = MAX_ROWS_SHOWN.saturating_sub(self.rows.len());
        u32::try_from(room).unwrap_or(u32::MAX).min(100)
    }

    /// Whether the screen stops short of the file's rows (the cap was reached).
    #[must_use]
    pub fn capped(&self) -> bool {
        self.summary.rows > MAX_ROWS_SHOWN as u64 && self.rows.len() >= MAX_ROWS_SHOWN
    }

    /// "Showing 100 of 12,480 rows." and, at the cap, that the list stops and every row is used.
    #[must_use]
    pub fn rows_line(&self) -> String {
        let mut line = format!(
            "Showing {} of {} rows.",
            group_thousands(self.rows.len() as u64),
            group_thousands(self.summary.rows)
        );
        if self.capped() {
            line.push_str(&format!(
                " The list stops at {} rows; every row of the file is used when you print.",
                group_thousands(MAX_ROWS_SHOWN as u64)
            ));
        }
        line
    }
}

/// The state of step 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataState {
    /// P-19 state 1: nothing chosen; the limits and the readable formats are stated.
    Empty {
        /// The formats this build reads.
        formats: Vec<FormatChoice>,
    },
    /// P-19 state 2: a file is being dragged over the window. The name is not known before the
    /// drop (the window does not give it), so none is shown.
    Dragging,
    /// A file was dropped: its name and a button that asks for it in the native dialog. The
    /// dropped path is only a hint; nothing was read.
    Dropped {
        /// The dropped file's name.
        name: DisplayText,
    },
    /// P-19 state 3: reading. There is no progress figure (the reader gives none), only Cancel.
    Reading {
        /// The file name.
        name: DisplayText,
        /// The size, if known.
        size_bytes: Option<u64>,
    },
    /// P-19 states 4, 5, 7, 8, 9 and 16: a file was read.
    Loaded(Box<LoadedView>),
    /// P-19 states 10, 11, 13 and 14: a file could not be used.
    Failed(Failure),
}

impl DataState {
    /// The empty state of a build that reads `formats` (file extensions such as `csv`).
    #[must_use]
    pub fn empty(formats: &[&str]) -> Self {
        Self::Empty {
            formats: formats
                .iter()
                .filter_map(|e| FormatChoice::from_extension(e))
                .collect(),
        }
    }

    /// The state of a read file. `changed` says the file on disk is not the one that was read.
    /// A file with no rows is the "empty file" failure.
    #[must_use]
    pub fn loaded(summary: DataSummary, job: &BatchJob, changed: bool) -> Self {
        if summary.rows == 0 {
            return Self::Failed(Failure::empty(&summary.file_name));
        }
        let kind = if changed {
            LoadedKind::Changed
        } else if let Some(unsure) = summary.unsure.filter(|_| !job.reading_confirmed()) {
            LoadedKind::Unsure(unsure)
        } else if summary.header_needs_confirmation && !job.header_confirmed() {
            LoadedKind::HeaderFound
        } else if !summary.notes.is_empty() {
            LoadedKind::Notes
        } else if summary.is_large() {
            LoadedKind::Large
        } else {
            LoadedKind::Plain
        };
        let rows = summary.first_rows.clone();
        let can_continue = kind != LoadedKind::Changed && job.can_enter(super::job::Step::Template);
        let mut view = LoadedView {
            summary,
            kind,
            rows,
            more_rows: false,
            can_continue,
        };
        view.refresh_more_rows();
        Self::Loaded(Box::new(view))
    }

    /// The number of the P-19 state this is (see [`BUILT`]).
    #[must_use]
    pub fn p19_state(&self) -> u8 {
        match self {
            Self::Empty { .. } | Self::Dropped { .. } => 1,
            Self::Dragging => 2,
            Self::Reading { .. } => 3,
            Self::Loaded(view) => match view.kind {
                LoadedKind::Plain => 4,
                LoadedKind::Large => 5,
                LoadedKind::Unsure(_) => 7,
                LoadedKind::HeaderFound => 8,
                LoadedKind::Notes => 9,
                LoadedKind::Changed => 16,
            },
            Self::Failed(f) => match f.kind {
                FailureKind::CannotRead => 10,
                FailureKind::OverLimit => 11,
                FailureKind::UnsupportedFormat => 13,
                FailureKind::EmptyFile => 14,
            },
        }
    }

    /// Whether the screen may go on to step 2.
    #[must_use]
    pub fn can_continue(&self) -> bool {
        matches!(self, Self::Loaded(v) if v.can_continue)
    }

    /// Why Next is disabled, in a few words (the mockup's disabled button text).
    #[must_use]
    pub fn continue_blocker(&self) -> Option<&'static str> {
        match self {
            Self::Loaded(v) if v.can_continue => None,
            Self::Loaded(v) => Some(match v.kind {
                LoadedKind::Unsure(_) => "Check the sample first",
                LoadedKind::HeaderFound => "Confirm the column names to continue",
                LoadedKind::Changed => "Reload the file to continue",
                _ => "Check your file to continue",
            }),
            Self::Reading { .. } => Some("Reading\u{2026}"),
            _ => Some("Choose a file to continue"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::api::ApiErrorKind;
    use crate::screens::batch::job::BatchJob;
    use crate::screens::corpus::XSS_CORPUS;

    pub(crate) fn summary(rows: u64) -> DataSummary {
        DataSummary::from_parts(DataParts {
            table: TableHandle::issue(1),
            file_name: "orders.csv",
            format: FormatChoice::Csv,
            encoding: Some("utf-8"),
            delimiter: None,
            unsure: None,
            header: HeaderChoice::Present,
            header_why: HeaderWhy::Default,
            header_needs_confirmation: false,
            rows,
            columns: vec!["Order number", "Name", "Qty"],
            size_bytes: 40 * 1024 * 1024,
            notes: Vec::new(),
            first_rows: vec![
                RowView::new(1, 2, &["A-1", "Alex", "3"]),
                RowView::new(2, 3, &["A-2", "Riley", "1"]),
            ],
        })
    }

    fn job_for(summary: &DataSummary) -> BatchJob {
        let mut job = BatchJob::default();
        job.set_loaded(FileHandle::issue(1), summary);
        job
    }

    fn state_of(summary: DataSummary, changed: bool) -> DataState {
        let job = job_for(&summary);
        DataState::loaded(summary, &job, changed)
    }

    #[test]
    fn data_state_for_each_p19_state_built() {
        let mut seen = Vec::new();
        let mut check = |state: DataState, want: u8| {
            assert_eq!(state.p19_state(), want, "{state:?}");
            seen.push(want);
        };
        check(DataState::empty(&["csv", "tsv", "json", "ndjson"]), 1);
        check(DataState::Dragging, 2);
        check(
            DataState::Reading {
                name: display_text("big.csv", 80),
                size_bytes: Some(38 << 20),
            },
            3,
        );
        check(state_of(summary(142), false), 4);
        check(state_of(summary(12_480), false), 5);
        let mut unsure = summary(63);
        unsure.unsure = Some(Unsure::Encoding);
        check(state_of(unsure, false), 7);
        let mut header = summary(142);
        header.header_why = HeaderWhy::Detected;
        header.header_needs_confirmation = true;
        check(state_of(header, false), 8);
        let mut notes = summary(142);
        notes.notes.push(DataNote {
            kind: NoteKind::BlankRowsDropped,
            count: 6,
            rows: vec![],
        });
        check(state_of(notes, false), 9);
        let name = display_text("a.csv", 80);
        let mut failure = |code: &'static str, want: u8| {
            let mut e = ApiError::new(ApiErrorKind::Refused);
            e.code = Some(code);
            check(DataState::Failed(Failure::from_error(&name, &e)), want);
        };
        failure("E-CSV-UNTERMINATED", 10);
        failure("E-LIMIT-ROWS", 11);
        failure("E-UNSUPPORTED", 13);
        check(state_of(summary(0), false), 14);
        check(state_of(summary(142), true), 16);
        // 17 is any state with hostile text: it shows as text (see the screen tests).
        seen.push(17);
        // Built and left out together are every state of the mockup, once.
        let mut all: Vec<u8> = BUILT.to_vec();
        all.extend(NOT_BUILT.iter().map(|(n, _)| *n));
        all.sort_unstable();
        assert_eq!(all, (1..=17).collect::<Vec<u8>>());
        seen.sort_unstable();
        seen.dedup();
        let mut built = BUILT.to_vec();
        built.sort_unstable();
        // 1 is checked twice (empty and dropped share it); every built number was produced.
        assert_eq!(seen, built);
        assert!(NOT_BUILT.iter().all(|(_, why)| !why.is_empty()));
    }

    #[test]
    fn every_data_error_code_has_a_sentence_and_a_fix() {
        for code in READER_CODES {
            let t = describe_code(code).unwrap_or_else(|| panic!("{code} has no text"));
            for part in [t.sentence, t.cause, t.fix] {
                assert!(part.len() > 12, "{code}: {part:?}");
                assert!(!part.contains(['<', '>', '{', '}']), "{code}: {part:?}");
                // Codes appear only in Details, never in the sentence.
                assert!(!part.contains("E-"), "{code}: {part:?}");
            }
            assert!(t.sentence.ends_with('.'), "{code}");
        }
        // The table and the list agree, and no code is listed twice.
        assert_eq!(CODE_TABLE.len(), READER_CODES.len());
        let mut codes: Vec<&str> = CODE_TABLE.iter().map(|t| t.code).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), CODE_TABLE.len());
        // An unknown code still gets a sentence and a fix.
        let name = display_text("x.csv", 80);
        let mut e = ApiError::new(ApiErrorKind::Transport);
        e.code = None;
        let f = Failure::from_error(&name, &e);
        assert!(f.sentence().as_str().contains("could not read"));
        assert!(!f.fix().is_empty() && !f.cause().is_empty());
        assert_eq!(f.details(), "read: unknown");
        // Every limit code says its limit in numbers.
        for code in READER_CODES.iter().filter(|c| c.starts_with("E-LIMIT")) {
            assert!(
                limit_phrase(code)
                    .expect("a value")
                    .contains(char::is_numeric)
            );
        }
        // The Details carry the code and the row, and only those.
        let mut e = ApiError::new(ApiErrorKind::Refused).with_row(1204);
        e.code = Some("E-CSV-UNTERMINATED");
        assert_eq!(
            Failure::from_error(&name, &e).details(),
            "read: E-CSV-UNTERMINATED (row 1,204)"
        );
    }

    #[test]
    fn unconfirmed_auto_header_blocks_next() {
        let mut header = summary(142);
        header.header_why = HeaderWhy::Detected;
        header.header_needs_confirmation = true;
        let mut job = job_for(&header);
        assert!(!job.can_enter(super::super::job::Step::Template));
        let state = DataState::loaded(header.clone(), &job, false);
        assert!(!state.can_continue());
        assert_eq!(
            state.continue_blocker(),
            Some("Confirm the column names to continue")
        );
        job.confirm_header();
        let state = DataState::loaded(header, &job, false);
        assert!(state.can_continue());
        assert_eq!(state.continue_blocker(), None);
        // An unsure encoding blocks too, until the person has checked the sample.
        let mut unsure = summary(10);
        unsure.unsure = Some(Unsure::Separator);
        let mut job = job_for(&unsure);
        assert!(!DataState::loaded(unsure.clone(), &job, false).can_continue());
        job.confirm_reading();
        assert!(DataState::loaded(unsure, &job, false).can_continue());
        // A changed file blocks until it is reloaded.
        assert!(!state_of(summary(5), true).can_continue());
    }

    #[test]
    fn row_label_shows_row_no_and_line() {
        let row = RowView::new(7, 9, &["a"]);
        assert_eq!(row.label(), "row 7 (line 9)");
        assert_eq!(
            RowView::new(1204, 1300, &["a"]).label(),
            "row 1,204 (line 1,300)"
        );
        // A cell is cut and cleaned.
        let hostile = RowView::new(1, 2, &[XSS_CORPUS[0], &"x".repeat(5000)]);
        assert!(hostile.cells.iter().all(|c| c.chars() <= MAX_CELL_CHARS));
    }

    #[test]
    fn limits_text_matches_the_limits_in_force() {
        let text = limits_text();
        assert!(text.contains("100,000 rows"), "{text}");
        assert!(text.contains("512 columns"), "{text}");
        assert!(text.contains("64 MB"), "{text}");
        assert!(text.contains("Nothing leaves this computer"));
        assert_eq!(DataLimits::MAX_ROWS, 100_000);
        assert_eq!(DataLimits::MAX_COLUMNS, 512);
        assert_eq!(DataLimits::MAX_INPUT_BYTES, 67_108_864);
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(1_000), "1,000");
        assert_eq!(group_thousands(1_234_567), "1,234,567");
        assert_eq!(size_text(40 * 1024 * 1024), "40 MB");
        assert_eq!(size_text(1), "1 bytes");
    }

    #[test]
    fn notes_say_what_happened_in_plain_words() {
        let note = DataNote {
            kind: NoteKind::RowsOffShape,
            count: 3,
            rows: vec![31, 77, 90],
        };
        assert_eq!(
            note.sentence(),
            "3 rows do not have as many cells as the column names (rows 31, 77, 90). They are marked as problems."
        );
        let many = DataNote {
            kind: NoteKind::RowsPadded,
            count: 40,
            rows: vec![1, 2, 3, 4, 5],
        };
        assert!(
            many.sentence().contains("and 35 more"),
            "{}",
            many.sentence()
        );
        let one = DataNote {
            kind: NoteKind::BlankRowsDropped,
            count: 1,
            rows: vec![],
        };
        assert_eq!(
            one.sentence(),
            "1 blank row was dropped. Row numbers still count them."
        );
    }

    #[test]
    fn failure_wording_follows_the_file_and_the_code() {
        let name = display_text("orders-2019.xls", 80);
        let mut e = ApiError::new(ApiErrorKind::Unavailable);
        e.code = Some("E-UNSUPPORTED");
        let f = Failure::from_error(&name, &e);
        assert_eq!(f.heading(), "This file type is too old");
        assert!(f.sentence().as_str().contains("old Excel format"));
        assert!(f.fix().contains("Save As"));
        let name = display_text("orders.xlsx", 80);
        let f = Failure::from_error(&name, &e);
        assert!(f.sentence().as_str().contains("not workbooks"));
        // An over-limit state names the limit in force.
        let mut e = ApiError::new(ApiErrorKind::Limit);
        e.code = Some("E-LIMIT-ROWS");
        let f = Failure::from_error(&name, &e);
        assert_eq!(f.heading(), "This file is too big");
        assert!(f.sentence().as_str().contains("100,000 rows"));
        assert!(f.fix().contains("Split"));
        // Hostile names stay text and bounded.
        for hostile in XSS_CORPUS {
            let name = display_text(hostile, MAX_FILE_NAME_CHARS);
            let f = Failure::from_error(&name, &e);
            assert!(f.sentence().chars() <= 300);
        }
    }

    #[test]
    fn a_hint_from_a_dropped_path_holds_only_a_folder_and_a_clean_name() {
        let hint = FileHint::from_dropped(Path::new("/tmp/data/<img src=x>\u{202E}.csv"));
        assert_eq!(hint.folder.as_deref(), Some(Path::new("/tmp/data")));
        assert_eq!(hint.file_name.expect("a value").as_str(), "<img src=x>.csv");
        assert_eq!(FileHint::from_dropped(Path::new("/")).file_name, None);
    }

    #[test]
    fn a_summary_cleans_and_bounds_its_parts() {
        let long: Vec<&str> = vec!["c"; 2000];
        let s = DataSummary::from_parts(DataParts {
            columns: long,
            file_name: XSS_CORPUS[1],
            first_rows: (1..=50).map(|n| RowView::new(n, n + 1, &["x"])).collect(),
            notes: vec![DataNote {
                kind: NoteKind::RowsOffShape,
                count: 99,
                rows: (1..=50).collect(),
            }],
            ..parts()
        });
        assert_eq!(s.columns.len(), MAX_SHOWN_COLUMNS);
        assert_eq!(s.first_rows.len(), FIRST_ROWS);
        assert_eq!(s.notes[0].rows.len(), NOTE_EXAMPLES);
        assert!(s.file_name.chars() <= MAX_FILE_NAME_CHARS);
        assert!(s.facts_line().contains("512 columns"));
    }

    #[test]
    fn rows_kept_and_drawn_are_capped() {
        let summary = summary(5_000);
        let mut view = match state_of(summary, false) {
            DataState::Loaded(v) => v,
            other => panic!("{other:?}"),
        };
        assert!(view.more_rows && !view.capped());
        assert_eq!(view.rows_line(), "Showing 2 of 5,000 rows.");
        // Fill to just under the cap: a page is still asked for, but only up to the cap.
        view.rows = (1..=(MAX_ROWS_SHOWN as u64 - 30))
            .map(|n| RowView::new(n, n + 1, &["x"]))
            .collect();
        view.refresh_more_rows();
        assert!(view.more_rows);
        assert_eq!(view.next_page_limit(), 30);
        view.rows = (1..=MAX_ROWS_SHOWN as u64)
            .map(|n| RowView::new(n, n + 1, &["x"]))
            .collect();
        view.refresh_more_rows();
        assert!(!view.more_rows && view.capped());
        assert_eq!(view.next_page_limit(), 0);
        assert_eq!(
            view.rows_line(),
            "Showing 1,000 of 5,000 rows. The list stops at 1,000 rows; every row of the file is used when you print."
        );
        // A file that fits under the cap is never "capped".
        let mut small = match state_of(summary_small(), false) {
            DataState::Loaded(v) => v,
            other => panic!("{other:?}"),
        };
        small.rows = (1..=300u64)
            .map(|n| RowView::new(n, n + 1, &["x"]))
            .collect();
        small.refresh_more_rows();
        assert!(!small.more_rows && !small.capped());
    }

    fn summary_small() -> DataSummary {
        summary(300)
    }

    #[test]
    fn a_build_without_a_dialog_says_so() {
        let name = display_text("the file", 80);
        let error = ApiError::new(ApiErrorKind::Unavailable).with_code(ApiError::CODE_NO_DIALOG);
        let f = Failure::from_error(&name, &error);
        assert_eq!(f.heading(), "We could not open the file picker");
        assert!(f.sentence().as_str().contains("no file dialog"));
        assert!(f.fix().contains("desktop app"));
        assert_eq!(f.details(), "read: no_dialog");
    }

    fn parts() -> DataParts<'static> {
        DataParts {
            table: TableHandle::issue(2),
            file_name: "f.csv",
            format: FormatChoice::Csv,
            encoding: Some("utf-8"),
            delimiter: Some(DelimiterChoice::Comma),
            unsure: None,
            header: HeaderChoice::Present,
            header_why: HeaderWhy::Default,
            header_needs_confirmation: false,
            rows: 10,
            columns: vec!["a"],
            size_bytes: 10,
            notes: vec![],
            first_rows: vec![],
        }
    }
}
