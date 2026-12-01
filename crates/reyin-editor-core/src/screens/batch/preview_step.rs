//! Step 4 of the batch job: check the labels (mockup P-22).
//!
//! The host plans the batch and keeps what the rows say behind a [`PlanHandle`]; the screens see
//! display data only: counts, a printer, a page of rows, the resolved text of every variable of one
//! row and, for a row that cannot print, a sentence in plain words. No record, cell, path or secret
//! crosses the API: a variable a secret reads, and any variable that reads a column a secret
//! variable reads, comes back as [`RowText::masked`] with no value (test
//! `masked_text_has_no_value`).
//!
//! **The drawing.** The selected row that has a record is drawn by the editor's own
//! renderer from the same values the text table shows, with every masked value, and every symbol
//! that reads one, hidden ([`RowDrawing`], [`DrawingAnswer`], `BatchApi::row_drawing`); the picture
//! is PNG bytes and nothing else crosses, and the screen says "[`DRAWING_NOTE`]". The drawing adds no
//! fit or shrink word of its own: the engine's checks stay the only source of truth. The engine's own
//! rendered preview of each row stays deferred (UI plan section 6).
//!
//! **What this step does not do.** It prints nothing and mints no authority: the plan is made under the unattended origin (by design). A printer
//! that has not passed the hostile-value test set therefore blocks the plan (`driver_not_automation_safe`);
//! the engine does no row work then, so the screen shows the data layer's own findings, says the
//! printer cannot print batches yet ([`Gate::PrinterNotReady`]; Print stays off) and marks every row "not checked yet"
//! ([`RowState::Unchecked`]).
//!
//! **Rows.** [`RowFilterView::All`] lists every row of the file, [`RowFilterView::Attention`] the rows
//! that print but carry a warning, [`RowFilterView::Invalid`] the rows of the batch that cannot print,
//! and [`RowFilterView::Skipped`] the rows left out by the range. Row numbers are `row_no` (the
//! position among the data rows) with the physical line as secondary text.
//!
//! **Mockup states built** (numbers of P-22, see [`preview_state`]): 1 ready, 2 warnings only, 3 some
//! rows invalid, 4 wider than the label, 5 QR does not fit, 6 hidden control character, 7 secret
//! values in this batch, 8 range, copies and counters, 9 big batch, 10 plan running, 11 every row
//! invalid, 12 odd names; and the printer-gate states ([`Gate`]). None is left out.

use crate::screens::api::{ApiError, PLAN_ROW_PAGE_CAP, PlanHandle, PrinterChoice, TableHandle};
use crate::screens::batch::data_step::group_thousands;
use crate::screens::text::{DisplayText, display_text};

/// The most characters of one variable's text on screen. A longer value is cut; the label is not.
pub const MAX_TEXT_CHARS: usize = 200;
/// The most variables listed for one row.
pub const MAX_ROW_TEXTS: usize = 64;
/// The longest name of a printer or variable on screen.
pub const MAX_NAME_CHARS: usize = 80;
/// The most counters shown (an illustration of the next numbers).
pub const MAX_COUNTERS: usize = 16;
/// The most printers listed.
pub const MAX_PRINTERS: usize = 100;
/// From this many labels a batch is "big": the screen says it takes a while and pauses when the
/// paper runs out.
pub const BIG_BATCH_LABELS: u64 = 1_000;
/// The marker that the content of a QR code is chosen by whoever supplied the data (BAT-77).
pub const QR_CONTENT_MARKER: &str = "QR-CONTENT-BUYER-CHOSEN";
/// Its sentence in the string table.
pub const QR_CONTENT_SENTENCE: &str =
    "The content of QR codes and barcodes is chosen by whoever supplied the data.";
/// The sentence under every drawn label (the agreed wording).
pub const DRAWING_NOTE: &str = "Drawn by the editor. The printer may differ.";
/// The note when the label has pictures: they are shown as a box with a word.
pub const DRAWING_IMAGES_NOTE: &str = "Images are not drawn here.";
/// The note when a symbol was left out because it reads a secret value: what is hidden, and what
/// stands in its place.
pub const DRAWING_HIDDEN_NOTE: &str = "A QR code, barcode, 2D code or table that reads a secret value is hidden: a box stands in its place.";
/// The page of a drawing has at most this many dots (width times length).
pub const DRAWING_MAX_DOTS: u64 = 4_000_000;
/// The longest text of one value that reaches the renderer, in characters.
pub const DRAWING_TEXT_CAP: usize = 4_096;
/// The biggest picture the host sends, in bytes.
pub const DRAWING_PNG_CAP: usize = 1024 * 1024;
/// What stands in place of a secret value. A fixed text, never derived from the value.
pub const MASK: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";
/// The note under the counters: they are an illustration (UI plan, step 4).
pub const COUNTER_NOTE: &str =
    "Counters show an example next number. The real number may differ at print time.";
/// The code of a typed text that does not fit its variable.
pub const CODE_DEFAULT_UNFIT: &str = "default_unfit";
/// The code of a plan whose rows are more than the host will hold.
pub const CODE_PLAN_TOO_LARGE: &str = "plan_too_large";
/// The code of a data directory another Reyin program holds.
pub const CODE_DATA_DIR_LOCKED: &str = "data_dir_locked";

/// A printer the batch can use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterView {
    /// The choice, for [`PlanRequest::printer`].
    pub choice: PrinterChoice,
    /// The printer's name.
    pub name: DisplayText,
}

impl PrinterView {
    /// A printer from its raw name.
    #[must_use]
    pub fn new(choice: PrinterChoice, name: &str) -> Self {
        Self {
            choice,
            name: display_text(name, MAX_NAME_CHARS),
        }
    }
}

/// What the person chose in the header of the step. The template, the mapping and the copies
/// column are the host's: they were decided in the steps before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRequest {
    /// The held table.
    pub table: TableHandle,
    /// The printer.
    pub printer: PrinterChoice,
    /// Copies of every row (`1..=1000`); a copies column from step 3 replaces it per row.
    pub copies: u32,
    /// The first row to print, by row number; `None` is the first.
    pub first_row: Option<u32>,
    /// The last row to print, by row number; `None` is the last.
    pub last_row: Option<u32>,
    /// The file name, as the batch's title.
    pub title: DisplayText,
    /// The person confirmed the header decision in step 1.
    pub header_confirmed: bool,
}

/// Which rows the list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum RowFilterView {
    /// Every row of the file.
    #[default]
    All,
    /// Rows that print but carry a warning.
    Attention,
    /// Rows of the batch that cannot print.
    Invalid,
    /// Rows left out by the range.
    Skipped,
}

impl RowFilterView {
    /// The filters in order.
    pub const ALL: [Self; 4] = [Self::All, Self::Attention, Self::Invalid, Self::Skipped];

    /// The chip's label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Attention => "Needs a look",
            Self::Invalid => "Invalid",
            Self::Skipped => "Skipped",
        }
    }
}

/// How one row stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    /// Checked and it prints.
    Ok,
    /// It prints, with a warning.
    Attention,
    /// In the batch and it cannot print.
    Invalid,
    /// Left out by the range.
    Skipped,
    /// The data layer found nothing wrong; the printer checks have not run (see the module notes).
    Unchecked,
}

impl RowState {
    /// The word on the row.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Attention => "Check",
            Self::Invalid => "Cannot print",
            Self::Skipped => "Not in range",
            Self::Unchecked => "Not checked yet",
        }
    }

    /// Whether the row will print as far as is known.
    #[must_use]
    pub const fn prints(self) -> bool {
        matches!(self, Self::Ok | Self::Attention | Self::Unchecked)
    }
}

/// A drawn label: the picture and its size. It has no text field, and `Debug` prints sizes only, so
/// no value can reach a log through it.
#[derive(Clone, PartialEq, Eq)]
pub struct RowDrawing {
    /// The 1-bit picture, as PNG bytes.
    pub png: Vec<u8>,
    /// Its width in dots.
    pub width_px: u32,
    /// Its height in dots.
    pub height_px: u32,
    /// The resolution it was drawn at, dots per inch.
    pub dpi: u16,
    /// The label has pictures, shown as a box with a word ([`DRAWING_IMAGES_NOTE`]).
    pub images_not_drawn: bool,
    /// A symbol reads a secret value and is shown as a box with a word ([`DRAWING_HIDDEN_NOTE`]).
    pub hidden_symbols: bool,
}

impl std::fmt::Debug for RowDrawing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RowDrawing({}x{} at {} dpi, {} bytes)",
            self.width_px,
            self.height_px,
            self.dpi,
            self.png.len()
        )
    }
}

/// Why no label is drawn for a row. Each is a fixed sentence: never an engine message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawingReason {
    /// The row is not printed (invalid or left out by the range).
    NotPrinted,
    /// The page would be bigger than the drawing allows.
    TooLarge,
    /// The renderer could not draw it (or took too long).
    CouldNotDraw,
    /// An earlier drawing took too long and its thread has not ended: nothing more is drawn until
    /// it does, or until the editor is restarted.
    Busy,
    /// A pack entry outside the engine's sample: its text is not known, so none is drawn.
    NoSample,
    /// A pack entry that does not print (invalid or left out).
    EntryNotPrinted,
}

impl DrawingReason {
    /// Every reason, for tests.
    pub const ALL: [Self; 6] = [
        Self::NotPrinted,
        Self::TooLarge,
        Self::CouldNotDraw,
        Self::Busy,
        Self::NoSample,
        Self::EntryNotPrinted,
    ];

    /// The sentence.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::NotPrinted => "This row is not printed, so there is nothing to draw.",
            Self::TooLarge => "This label is too large to draw here.",
            Self::CouldNotDraw => {
                "This label could not be drawn here. The checks above are what count."
            }
            Self::Busy => {
                "An earlier label is still being drawn after ten seconds. Drawing stays unavailable until it ends, \
                 or until the editor is restarted. The checks above still work."
            }
            Self::NoSample => "No sample of this label was made.",
            Self::EntryNotPrinted => "This label is not printed, so there is nothing to draw.",
        }
    }
}

/// What the host answers to a request for the drawing of one row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DrawingAnswer {
    /// The label, drawn.
    Drawn(RowDrawing),
    /// No label is drawn, and why.
    Reason(DrawingReason),
    /// A newer request came first: the page ignores this answer.
    Stale,
}

/// What the detail of a row shows in place of the drawing.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum DrawingLoad {
    /// Nothing asked for yet.
    #[default]
    None,
    /// Asked for; the answer is on its way.
    Asking,
    /// Drawn.
    Drawn(RowDrawing),
    /// Not drawn, and why.
    Reason(DrawingReason),
}

/// The text of one variable of one row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowText {
    /// The variable's label in the template.
    pub name: DisplayText,
    /// The resolved text; [`MASK`] when `masked`.
    pub value: DisplayText,
    /// A secret, or a variable that reads a column a secret variable reads: the value is withheld.
    pub masked: bool,
}

impl RowText {
    /// A text from raw strings.
    #[must_use]
    pub fn new(name: &str, value: &str) -> Self {
        Self {
            name: display_text(name, MAX_NAME_CHARS),
            value: display_text(value, MAX_TEXT_CHARS),
            masked: false,
        }
    }

    /// A withheld value: it takes no text.
    #[must_use]
    pub fn masked(name: &str) -> Self {
        Self {
            name: display_text(name, MAX_NAME_CHARS),
            value: DisplayText::fixed_sentence(MASK),
            masked: true,
        }
    }
}

/// The kinds of problem a row can have, in the words of the batch engine's checks and the data
/// layer's. A kind this build does not know is [`IssueClass::Unknown`] with a generic sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueClass {
    /// A value or the row has a data error.
    Data,
    /// A required value is missing.
    Missing,
    /// A value is longer than its variable allows.
    TooLong,
    /// A value is not the kind the variable wants (a number, a date, a yes or no, a choice).
    WrongKind,
    /// The row does not fit the template.
    Template,
    /// A QR code of the row does not fit.
    QrFit,
    /// The text is wider than the label or the printer.
    PrinterLimit,
    /// A value holds a hidden control character.
    Control,
    /// The number of copies is above the limit or not a number.
    Copies,
    /// A value looks like a private key and the field is not secret.
    KeyMaterial,
    /// A secret value cannot be used.
    Secret,
    /// The row is too large.
    TooLarge,
    /// A warning: the text may print smaller or look tight.
    Fit,
    /// A warning: the same value appears twice.
    Duplicate,
    /// A warning: the value was tidied (spaces, a line break, letter case).
    Tidied,
    /// Anything else.
    Unknown,
}

impl IssueClass {
    /// Every class, for tests.
    pub const ALL: [Self; 16] = [
        Self::Data,
        Self::Missing,
        Self::TooLong,
        Self::WrongKind,
        Self::Template,
        Self::QrFit,
        Self::PrinterLimit,
        Self::Control,
        Self::Copies,
        Self::KeyMaterial,
        Self::Secret,
        Self::TooLarge,
        Self::Fit,
        Self::Duplicate,
        Self::Tidied,
        Self::Unknown,
    ];

    /// The stable name, for the Details disclosure.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Missing => "missing",
            Self::TooLong => "too_long",
            Self::WrongKind => "wrong_kind",
            Self::Template => "template",
            Self::QrFit => "qr_fit",
            Self::PrinterLimit => "printer_limit",
            Self::Control => "control",
            Self::Copies => "copies",
            Self::KeyMaterial => "key_material",
            Self::Secret => "secret",
            Self::TooLarge => "too_large",
            Self::Fit => "fit",
            Self::Duplicate => "duplicate",
            Self::Tidied => "tidied",
            Self::Unknown => "unknown",
        }
    }

    /// What is wrong, in plain words. A variable's name is added by the row ([`RowIssueView`]).
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Data => "This row has a problem in the file.",
            Self::Missing => "A required value is missing.",
            Self::TooLong => "A value is longer than the label allows.",
            Self::WrongKind => "A value is not the kind of data the label expects.",
            Self::Template => "This row does not fit the label.",
            Self::QrFit => "The QR code does not fit.",
            Self::PrinterLimit => {
                "The text is wider than the label, or longer than the printer allows."
            }
            Self::Control => "A value has a hidden control character.",
            Self::Copies => "The number of copies is not a whole number in range.",
            Self::KeyMaterial => "A value looks like a private key, and the field is not secret.",
            Self::Secret => "A secret value cannot be used for this label.",
            Self::TooLarge => "This row is too large to print.",
            Self::Fit => "The text may print smaller or look tight.",
            Self::Duplicate => "The same value appears in another row.",
            Self::Tidied => "A value was tidied before printing.",
            Self::Unknown => "This row has a problem.",
        }
    }

    /// What to do about it, in plain words.
    #[must_use]
    pub const fn fix(self) -> &'static str {
        match self {
            Self::Data | Self::Missing | Self::WrongKind | Self::Unknown => {
                "Fix it in your spreadsheet and load the file again, or check the column chosen for it."
            }
            Self::TooLong | Self::PrinterLimit => "Shorten it in the file, or use a wider label.",
            Self::Template => "Check the label and the columns chosen for it.",
            Self::QrFit => {
                "Shorten the link, make the QR area bigger in the label, or lower its error correction."
            }
            Self::Control => "Delete the character in your spreadsheet and load the file again.",
            Self::Copies => {
                "Fix the number in your spreadsheet, or choose another column for copies."
            }
            Self::KeyMaterial => {
                "Remove the key from the file, or bind the column to a secret variable."
            }
            Self::Secret => "Check the secret value in your spreadsheet.",
            Self::TooLarge => "Shorten the values in this row.",
            Self::Fit | Self::Tidied => "Nothing is needed. It still prints.",
            Self::Duplicate => "Check whether the row is there twice.",
        }
    }

    /// Whether the row still prints with this problem.
    #[must_use]
    pub const fn is_warning(self) -> bool {
        matches!(self, Self::Fit | Self::Duplicate | Self::Tidied)
    }
}

/// The class of a data layer code (`E-REC-*`, `W-REC-*`, the typing codes). A code this build does
/// not know is [`IssueClass::Unknown`]. The code goes to the Details disclosure only.
#[must_use]
pub fn class_of_data_code(code: &str) -> IssueClass {
    match code {
        "E-REC-REQUIRED-EMPTY" => IssueClass::Missing,
        "E-REC-MAXLEN" => IssueClass::TooLong,
        "E-REC-CHARSET" | "E-REC-CHOICE" | "E-REC-IMAGE" | "E-BOOL-FORMAT" | "E-DATE-FORMAT"
        | "E-DATE-SERIAL" | "E-DATE-YEAR2" | "E-NUM-FORMAT" | "E-LOCALE-REQUIRED" => {
            IssueClass::WrongKind
        }
        "E-CELL-ERROR" | "E-CELL-FORMULA-NOVALUE" | "E-ROW-RAGGED" => IssueClass::Data,
        "W-REC-FIT-RISK" | "W-REC-NEAR-LIMIT" | "W-REC-OUTLIER-LENGTH" => IssueClass::Fit,
        "W-REC-DUPLICATE" | "W-REC-DUPLICATE-SKIPPED" => IssueClass::Duplicate,
        "W-REC-WHITESPACE"
        | "W-REC-NEWLINE"
        | "W-REC-CHOICE-CASE"
        | "W-NUM-AMBIGUOUS"
        | "W-CELL-ZERO-FORMAT"
        | "W-CELL-ZERO-FORMAT-SKIPPED"
        | "W-CELL-TIME-DROPPED" => IssueClass::Tidied,
        c if c.starts_with("W-CHAR-") => IssueClass::Control,
        _ => IssueClass::Unknown,
    }
}

/// The data layer codes this build has a sentence of its own for (a test checks each).
pub const KNOWN_DATA_CODES: [&str; 28] = [
    "E-REC-REQUIRED-EMPTY",
    "E-REC-MAXLEN",
    "E-REC-CHARSET",
    "E-REC-CHOICE",
    "E-REC-IMAGE",
    "E-BOOL-FORMAT",
    "E-DATE-FORMAT",
    "E-DATE-SERIAL",
    "E-DATE-YEAR2",
    "E-NUM-FORMAT",
    "E-LOCALE-REQUIRED",
    "E-CELL-ERROR",
    "E-CELL-FORMULA-NOVALUE",
    "E-ROW-RAGGED",
    "W-REC-FIT-RISK",
    "W-REC-NEAR-LIMIT",
    "W-REC-OUTLIER-LENGTH",
    "W-REC-DUPLICATE",
    "W-REC-DUPLICATE-SKIPPED",
    "W-REC-WHITESPACE",
    "W-REC-NEWLINE",
    "W-REC-CHOICE-CASE",
    "W-NUM-AMBIGUOUS",
    "W-CELL-ZERO-FORMAT",
    "W-CELL-ZERO-FORMAT-SKIPPED",
    "W-CELL-TIME-DROPPED",
    "W-CHAR-BIDI",
    "W-CHAR-CONTROL",
];

/// One problem of one row, in plain words: "Row 40: Postcode is missing."
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowIssueView {
    /// What kind of problem.
    pub class: IssueClass,
    /// The variable it is about, when the engine names one that the template has.
    pub variable: Option<DisplayText>,
    /// The code the engine gave, for the Details disclosure.
    pub code: Option<DisplayText>,
}

impl RowIssueView {
    /// A problem of `class`; the variable and the code are cleaned.
    #[must_use]
    pub fn new(class: IssueClass, variable: Option<&str>, code: Option<&str>) -> Self {
        Self {
            class,
            variable: variable.map(|v| display_text(v, MAX_NAME_CHARS)),
            code: code.map(|c| display_text(c, 64)),
        }
    }

    /// The sentence: the variable's name first, when there is one.
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        match (&self.variable, self.class) {
            (Some(v), IssueClass::Missing) => {
                display_text(&format!("{v} is missing."), MAX_TEXT_CHARS)
            }
            (Some(v), IssueClass::TooLong) => display_text(
                &format!("{v} is longer than the label allows."),
                MAX_TEXT_CHARS,
            ),
            (Some(v), class) => display_text(
                &format!("{} ({v})", class.sentence().trim_end_matches('.')),
                MAX_TEXT_CHARS,
            ),
            (None, class) => DisplayText::fixed_sentence(class.sentence()),
        }
    }
}

/// One row of the list, or the detail of one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRow {
    /// The row number: the position among the data rows, from 1.
    pub row_no: u64,
    /// The physical line, for display only.
    pub line: u64,
    /// How the row stands.
    pub state: RowState,
    /// The first variable's text that is not withheld: what names the row in the list.
    pub title: Option<DisplayText>,
    /// The text of every variable (empty in a list page, filled in a detail).
    pub texts: Vec<RowText>,
    /// What is wrong, in order of importance.
    pub issues: Vec<RowIssueView>,
    /// The copies of this row when they come from a column.
    pub copies: Option<u64>,
}

impl PlanRow {
    /// "row 7 (line 9)".
    #[must_use]
    pub fn label(&self) -> String {
        format!(
            "row {} (line {})",
            group_thousands(self.row_no),
            group_thousands(self.line)
        )
    }

    /// "Row 40: Postcode is missing." for the first problem, or "Row 40: OK" style summary.
    #[must_use]
    pub fn headline(&self) -> DisplayText {
        match self.issues.first() {
            Some(issue) => display_text(
                &format!("Row {}: {}", group_thousands(self.row_no), issue.sentence()),
                MAX_TEXT_CHARS,
            ),
            None => display_text(
                &format!(
                    "Row {}: nothing to fix for this row.",
                    group_thousands(self.row_no)
                ),
                MAX_TEXT_CHARS,
            ),
        }
    }
}

/// A finding that stops the batch from starting under this origin or at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockingView {
    /// The printer's driver has not passed the hostile-value test set.
    DriverNotAutomationSafe(Option<DisplayText>),
    /// The label holds a raw printer command and the data is untrusted.
    RawElement,
    /// A finding this build has no sentence for; the slug is for the Details disclosure.
    Other(DisplayText),
}

impl BlockingView {
    /// From the engine's slug.
    #[must_use]
    pub fn from_slug(slug: &str, printer: Option<&str>) -> Self {
        match slug {
            "driver_not_automation_safe" => {
                Self::DriverNotAutomationSafe(printer.map(|p| display_text(p, MAX_NAME_CHARS)))
            }
            "raw_element_in_untrusted_batch" => Self::RawElement,
            other => Self::Other(display_text(other, 64)),
        }
    }
}

/// A finding that does not stop the batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoticeView {
    /// The printer's driver is in escape-only mode: no firmware coverage.
    EscapeOnly,
    /// The printer does not report how many labels it printed.
    LabelCountUnproven,
    /// A notice this build has no sentence for.
    Other(DisplayText),
}

impl NoticeView {
    /// From the engine's slug.
    #[must_use]
    pub fn from_slug(slug: &str) -> Self {
        match slug {
            "escape_only_driver" => Self::EscapeOnly,
            "label_count_unproven" => Self::LabelCountUnproven,
            other => Self::Other(display_text(other, 64)),
        }
    }

    /// The sentence. The escape-only text is fixed (BAT-78).
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        match self {
            Self::EscapeOnly => DisplayText::fixed_sentence(
                "Escape-only mode for this printer: no firmware coverage.",
            ),
            Self::LabelCountUnproven => DisplayText::fixed_sentence(
                "This printer does not report how many labels it printed yet, so this batch cannot start on it.",
            ),
            Self::Other(_) => DisplayText::fixed_sentence("Reyin has a note about this printer."),
        }
    }
}

/// A counter's illustrated next numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CounterView {
    /// The counter's name.
    pub name: DisplayText,
    /// The first number of this batch.
    pub first: Option<i64>,
    /// The number after the last label.
    pub next_after: i64,
}

/// Where the copies come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopiesSource {
    /// The same number for every row.
    Each(u32),
    /// A column of the file; its name is shown (never a column a secret variable reads).
    Column(DisplayText),
}

/// What the host gives back when a plan is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSummary {
    /// The plan's handle; the rows are asked for with it.
    pub handle: PlanHandle,
    /// Rows in the file.
    pub rows_in_file: u64,
    /// Rows in the batch (the range applied).
    pub selected: u64,
    /// Rows that print.
    pub ready: u64,
    /// Rows that print with a warning (counted in `ready`).
    pub attention: u64,
    /// Rows of the batch that cannot print.
    pub invalid: u64,
    /// Rows left out by the range.
    pub skipped: u64,
    /// The labels that will print; none while the printer checks have not run.
    pub labels: Option<u64>,
    /// The printer's name.
    pub printer: DisplayText,
    /// The label size as the template gives it (`100 x 60 mm`).
    pub media: Option<DisplayText>,
    /// The first and last row of the range, by row number.
    pub range: (u64, u64),
    /// Whether the range is narrower than the file.
    pub range_chosen: bool,
    /// Where the copies come from.
    pub copies: CopiesSource,
    /// Whether the rows were checked against the printer and the label.
    pub checked: bool,
    /// What stops the batch.
    pub blocking: Vec<BlockingView>,
    /// What does not.
    pub notices: Vec<NoticeView>,
    /// The next counter numbers, as an illustration.
    pub counters: Vec<CounterView>,
    /// A secret value is bound: the batch cannot carry on by itself after a restart.
    pub secret_present: bool,
    /// The labels of the secret variables of the template.
    pub masked_names: Vec<DisplayText>,
    /// Every row of the batch has the same first problem.
    pub same_problem: Option<IssueClass>,
}

impl PlanSummary {
    /// Whether the row list can show anything of the batch.
    #[must_use]
    pub fn has_rows(&self) -> bool {
        self.rows_in_file > 0
    }
}

/// The printer gate, as the screen says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gate {
    /// Nothing to say.
    Clear,
    /// The printer has not passed the hostile-value test set: batch printing is not available for it
    /// yet (the batch layer refuses its chunks, BAT-75), so Print stays off.
    PrinterNotReady(Option<DisplayText>),
    /// The label cannot be used with data from a file at all.
    RawElement,
    /// A finding this build has no sentence for.
    Other(DisplayText),
}

impl Gate {
    /// The gate of a summary: the first blocking finding says it.
    #[must_use]
    pub fn of(summary: &PlanSummary) -> Self {
        match summary.blocking.first() {
            None => Self::Clear,
            Some(BlockingView::DriverNotAutomationSafe(p)) => Self::PrinterNotReady(p.clone()),
            Some(BlockingView::RawElement) => Self::RawElement,
            Some(BlockingView::Other(s)) => Self::Other(s.clone()),
        }
    }

    /// The sentence for the banner, if there is one.
    #[must_use]
    pub fn sentence(&self) -> Option<DisplayText> {
        match self {
            Self::Clear => None,
            Self::PrinterNotReady(_) => Some(DisplayText::fixed_sentence(
                "Batch printing is not available for this printer yet, because it has not passed Reyin's tests for data from a file. Single labels still print from the Print tab. Choose another printer to print this batch.",
            )),
            Self::RawElement => Some(DisplayText::fixed_sentence(
                "This label holds raw printer commands, which cannot be used with data from a file. Choose another template.",
            )),
            Self::Other(_) => Some(DisplayText::fixed_sentence(
                "Reyin cannot start this batch as it is.",
            )),
        }
    }
}

/// What the step is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewLoad {
    /// Looking for the printers.
    Printers,
    /// No printer is known to Reyin: the person adds one in the Print tab or looks again.
    NoPrinters,
    /// A printer must be chosen.
    Choose,
    /// The plan is running (asynchronous; Cancel is offered).
    Running,
    /// The plan failed.
    Failed(ApiError),
    /// The background service holds the data directory (D2): "Check again".
    Locked,
    /// The plan is made.
    Ready(Box<PlanSummary>),
}

/// The number of the P-22 state a screen is in (1 to 12), or 0 while no plan is shown. `row` is the
/// selected row, whose problem decides states 4 to 6. Priority: running (10), every row invalid
/// (11), the selected row's problem (4, 5, 6), some rows invalid (3), secret values (7), warnings
/// (2), a big batch (9), a chosen range, copies column or counters (8), odd names (12), ready (1).
#[must_use]
pub fn preview_state(load: &PreviewLoad, row: Option<&PlanRow>) -> u8 {
    let summary = match load {
        PreviewLoad::Running => return 10,
        PreviewLoad::Ready(summary) => summary,
        _ => return 0,
    };
    if summary.selected > 0 && summary.invalid == summary.selected {
        return 11;
    }
    if let Some(row) = row
        && row.state == RowState::Invalid
    {
        match row.issues.first().map(|i| i.class) {
            Some(IssueClass::PrinterLimit | IssueClass::TooLong) => return 4,
            Some(IssueClass::QrFit) => return 5,
            Some(IssueClass::Control) => return 6,
            _ => {}
        }
    }
    if summary.invalid > 0 {
        3
    } else if summary.secret_present {
        7
    } else if summary.attention > 0 {
        2
    } else if summary.labels.is_some_and(|l| l >= BIG_BATCH_LABELS) {
        9
    } else if summary.range_chosen
        || matches!(summary.copies, CopiesSource::Column(_))
        || !summary.counters.is_empty()
    {
        8
    } else if has_odd_text(summary, row) {
        12
    } else {
        1
    }
}

/// Whether a name or text on screen was cleaned or looks like markup: the odd-names state.
fn has_odd_text(summary: &PlanSummary, row: Option<&PlanRow>) -> bool {
    let odd = |t: &str| t.contains(['<', '>', '&', '"', '\u{2026}']);
    odd(summary.printer.as_str())
        || row.is_some_and(|r| {
            r.title.as_ref().is_some_and(|t| odd(t.as_str()))
                || r.texts
                    .iter()
                    .any(|t| odd(t.name.as_str()) || odd(t.value.as_str()))
        })
}

/// The header counts in words: "142 ready, 0 need a look, 0 cannot print, 142 labels to print". While
/// the printer checks have not run (`checked` is false) the rows are not "ready": they "look fine so
/// far", and the labels are counted when Print is pressed.
#[must_use]
pub fn counts_line(summary: &PlanSummary) -> String {
    if !summary.checked {
        return format!(
            "{} look fine so far, {} need a look, {} cannot print; labels are not counted because this printer cannot print batches yet",
            group_thousands(summary.ready),
            group_thousands(summary.attention),
            group_thousands(summary.invalid),
        );
    }
    let labels = summary.labels.map_or_else(
        || "labels are not counted yet".to_owned(),
        |l| format!("{} labels to print", group_thousands(l)),
    );
    format!(
        "{} ready, {} need a look, {} cannot print, {labels}",
        group_thousands(summary.ready),
        group_thousands(summary.attention),
        group_thousands(summary.invalid),
    )
}

/// The page size the list asks for: one page of the list never exceeds the cap.
pub const LIST_PAGE: u32 = PLAN_ROW_PAGE_CAP;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::corpus::XSS_CORPUS;

    pub(crate) fn summary() -> PlanSummary {
        PlanSummary {
            handle: PlanHandle::issue(1),
            rows_in_file: 142,
            selected: 142,
            ready: 142,
            attention: 0,
            invalid: 0,
            skipped: 0,
            labels: Some(142),
            printer: display_text("Warehouse thermal printer", 80),
            media: Some(display_text("100 x 60 mm", 40)),
            range: (1, 142),
            range_chosen: false,
            copies: CopiesSource::Each(1),
            checked: true,
            blocking: Vec::new(),
            notices: Vec::new(),
            counters: Vec::new(),
            secret_present: false,
            masked_names: Vec::new(),
            same_problem: None,
        }
    }

    fn row(state: RowState, class: Option<IssueClass>) -> PlanRow {
        PlanRow {
            row_no: 40,
            line: 41,
            state,
            title: Some(display_text("Casey", 40)),
            texts: Vec::new(),
            issues: class
                .map(|c| vec![RowIssueView::new(c, Some("Postcode"), Some("E-X"))])
                .unwrap_or_default(),
            copies: None,
        }
    }

    fn ready(s: PlanSummary) -> PreviewLoad {
        PreviewLoad::Ready(Box::new(s))
    }

    #[test]
    fn preview_state_for_each_p22_state() {
        let base = summary();
        assert_eq!(preview_state(&ready(base.clone()), None), 1);
        let mut s = base.clone();
        s.attention = 3;
        assert_eq!(preview_state(&ready(s), None), 2);
        let mut s = base.clone();
        s.invalid = 2;
        s.ready = 140;
        assert_eq!(preview_state(&ready(s.clone()), None), 3);
        let wide = row(RowState::Invalid, Some(IssueClass::PrinterLimit));
        let qr = row(RowState::Invalid, Some(IssueClass::QrFit));
        let control = row(RowState::Invalid, Some(IssueClass::Control));
        assert_eq!(preview_state(&ready(s.clone()), Some(&wide)), 4);
        assert_eq!(preview_state(&ready(s.clone()), Some(&qr)), 5);
        assert_eq!(preview_state(&ready(s), Some(&control)), 6);
        let mut s = base.clone();
        s.secret_present = true;
        assert_eq!(preview_state(&ready(s), None), 7);
        let mut s = base.clone();
        s.range_chosen = true;
        assert_eq!(preview_state(&ready(s), None), 8);
        let mut s = base.clone();
        s.copies = CopiesSource::Column(display_text("Qty", 10));
        assert_eq!(preview_state(&ready(s), None), 8);
        let mut s = base.clone();
        s.labels = Some(12_416);
        assert_eq!(preview_state(&ready(s), None), 9);
        assert_eq!(preview_state(&PreviewLoad::Running, None), 10);
        let mut s = base.clone();
        s.invalid = 142;
        s.ready = 0;
        s.labels = Some(0);
        assert_eq!(preview_state(&ready(s), None), 11);
        let mut s = base.clone();
        s.printer = display_text("<img src=x onerror=alert(1)> Robin \"Drop\" & Co", 80);
        assert_eq!(preview_state(&ready(s), None), 12);
        // No plan, no state.
        assert_eq!(preview_state(&PreviewLoad::Choose, None), 0);
        assert_eq!(preview_state(&PreviewLoad::Locked, None), 0);
    }

    #[test]
    fn every_issue_slug_has_a_sentence() {
        for class in IssueClass::ALL {
            assert!(!class.sentence().is_empty(), "{class:?}");
            assert!(!class.fix().is_empty(), "{class:?}");
            assert!(!class.slug().is_empty());
            assert!(!class.sentence().contains(['<', '{', '&']));
        }
        for code in KNOWN_DATA_CODES {
            assert_ne!(class_of_data_code(code), IssueClass::Unknown, "{code}");
        }
        // A code nobody knows gets the generic sentence and its code goes to the details.
        let issue = RowIssueView::new(
            class_of_data_code("E-NOT-A-CODE"),
            None,
            Some("E-NOT-A-CODE"),
        );
        assert_eq!(issue.class, IssueClass::Unknown);
        assert_eq!(issue.sentence().as_str(), "This row has a problem.");
        assert_eq!(
            issue.code.as_ref().map(DisplayText::as_str),
            Some("E-NOT-A-CODE")
        );
        // Blocking and notice slugs too.
        assert!(matches!(
            BlockingView::from_slug("driver_not_automation_safe", Some("P")),
            BlockingView::DriverNotAutomationSafe(Some(_))
        ));
        assert_eq!(
            BlockingView::from_slug("raw_element_in_untrusted_batch", None),
            BlockingView::RawElement
        );
        assert!(matches!(
            BlockingView::from_slug("brand_new", None),
            BlockingView::Other(_)
        ));
        assert_eq!(
            NoticeView::from_slug("escape_only_driver"),
            NoticeView::EscapeOnly
        );
        assert_eq!(
            NoticeView::EscapeOnly.sentence().as_str(),
            "Escape-only mode for this printer: no firmware coverage."
        );
        assert!(matches!(
            NoticeView::from_slug("brand_new"),
            NoticeView::Other(_)
        ));
        assert!(!NoticeView::from_slug("brand_new").sentence().is_empty());
    }

    #[test]
    fn a_missing_value_names_its_variable() {
        let issue = RowIssueView::new(IssueClass::Missing, Some("Postcode"), None);
        assert_eq!(issue.sentence().as_str(), "Postcode is missing.");
        let r = row(RowState::Invalid, Some(IssueClass::Missing));
        assert_eq!(r.headline().as_str(), "Row 40: Postcode is missing.");
        assert_eq!(r.label(), "row 40 (line 41)");
        let ok = row(RowState::Ok, None);
        assert_eq!(
            ok.headline().as_str(),
            "Row 40: nothing to fix for this row."
        );
    }

    #[test]
    fn row_filters_all_attention_invalid_skipped() {
        let labels: Vec<&str> = RowFilterView::ALL.iter().map(|f| f.label()).collect();
        assert_eq!(labels, ["All", "Needs a look", "Invalid", "Skipped"]);
        assert_eq!(RowFilterView::default(), RowFilterView::All);
        assert!(
            RowState::Ok.prints() && RowState::Attention.prints() && RowState::Unchecked.prints()
        );
        assert!(!RowState::Invalid.prints() && !RowState::Skipped.prints());
    }

    #[test]
    fn row_page_never_exceeds_100() {
        assert_eq!(LIST_PAGE, 100);
        assert_eq!(
            crate::screens::PageRequest::plan_rows(u32::MAX).limit(),
            100
        );
        assert_eq!(crate::screens::PageRequest::plan_rows(0).limit(), 1);
        // Both caps the plan rows pass through are 100.
        assert_eq!(crate::screens::api::SERVICE_ROW_CAP, 100);
        assert_eq!(PLAN_ROW_PAGE_CAP, 100);
    }

    #[test]
    fn counters_are_labelled_illustrative() {
        let mut s = summary();
        s.counters = vec![CounterView {
            name: display_text("No.", 10),
            first: Some(412),
            next_after: 498,
        }];
        assert_eq!(preview_state(&ready(s), None), 8);
        assert!(COUNTER_NOTE.contains("may differ at print time"));
    }

    #[test]
    fn drawing_sentences_are_fixed() {
        assert_eq!(DRAWING_NOTE, "Drawn by the editor. The printer may differ.");
        assert!(QR_CONTENT_SENTENCE.contains("chosen by whoever supplied the data"));
        assert!(QR_CONTENT_MARKER.starts_with("QR-CONTENT"));
        let mut all: Vec<&str> = DrawingReason::ALL.iter().map(|r| r.sentence()).collect();
        all.extend([DRAWING_NOTE, DRAWING_IMAGES_NOTE, DRAWING_HIDDEN_NOTE]);
        for sentence in all {
            let words = sentence.to_lowercase();
            for banned in ["fits", "shrink", " ok"] {
                assert!(!words.contains(banned), "{words}");
            }
        }
    }

    #[test]
    fn a_stuck_drawing_says_it_stays_unavailable_until_the_editor_restarts() {
        let busy = DrawingReason::Busy.sentence();
        assert!(
            busy.contains("unavailable") && busy.contains("restarted"),
            "{busy}"
        );
        assert_eq!(
            DrawingReason::NoSample.sentence(),
            "No sample of this label was made."
        );
    }

    #[test]
    fn a_drawing_debug_prints_sizes_only() {
        let d = RowDrawing {
            png: vec![1, 2, 3],
            width_px: 10,
            height_px: 5,
            dpi: 203,
            images_not_drawn: false,
            hidden_symbols: false,
        };
        assert_eq!(format!("{d:?}"), "RowDrawing(10x5 at 203 dpi, 3 bytes)");
    }

    #[test]
    fn masked_text_has_no_value() {
        let t = RowText::masked("Pickup code");
        assert!(t.masked);
        assert_eq!(t.value.as_str(), MASK);
        // A constructor for a masked text takes no value: the mask is the same for any secret.
        assert_eq!(RowText::masked("A").value, RowText::masked("B").value);
        assert!(!RowText::new("A", "x").masked);
    }

    #[test]
    fn hostile_text_is_cleaned_in_every_field() {
        for hostile in XSS_CORPUS {
            let t = RowText::new(hostile, hostile);
            assert!(!t.name.as_str().contains(['\u{0}', '\n', '\u{202E}']));
            assert!(t.value.chars() <= MAX_TEXT_CHARS);
            let p = PrinterView::new(PrinterChoice::issue(1), hostile);
            assert!(p.name.chars() <= MAX_NAME_CHARS);
            let i = RowIssueView::new(IssueClass::Missing, Some(hostile), Some(hostile));
            assert!(i.sentence().chars() <= MAX_TEXT_CHARS);
        }
    }

    #[test]
    fn counts_say_labels_are_not_counted_while_unchecked() {
        let mut s = summary();
        assert_eq!(
            counts_line(&s),
            "142 ready, 0 need a look, 0 cannot print, 142 labels to print"
        );
        s.labels = None;
        assert!(counts_line(&s).contains("labels are not counted yet"));
        // Unchecked rows are not called ready.
        s.checked = false;
        assert!(
            counts_line(&s).starts_with("142 look fine so far"),
            "{}",
            counts_line(&s)
        );
        assert!(!counts_line(&s).contains("ready"));
    }

    #[test]
    fn the_gate_names_the_printer_step() {
        let mut s = summary();
        assert_eq!(Gate::of(&s), Gate::Clear);
        assert!(Gate::of(&s).sentence().is_none());
        s.blocking = vec![BlockingView::from_slug(
            "driver_not_automation_safe",
            Some("P"),
        )];
        assert!(matches!(Gate::of(&s), Gate::PrinterNotReady(Some(_))));
        assert!(
            Gate::of(&s)
                .sentence()
                .expect("a sentence")
                .as_str()
                .contains("Batch printing is not available for this printer yet")
        );
        s.blocking = vec![BlockingView::RawElement];
        assert_eq!(Gate::of(&s), Gate::RawElement);
    }
}
