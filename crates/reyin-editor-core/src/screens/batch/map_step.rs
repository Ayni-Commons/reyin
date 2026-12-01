//! Step 3 of the batch job: match the columns of the file to the variables of the label
//! (mockup P-21).
//!
//! The host proposes a mapping (the engine's `propose`), applies the person's edits
//! (`apply_overrides`) and keeps the mapping itself; the screens see a [`MappingView`], which is
//! display data only: names, kinds, samples, confidence and problems. Ids and column picks travel
//! as indices (a variable is its position in the template, a column its position in the file),
//! so no file or template text reaches an id, a key or an attribute.
//!
//! **Confidence** has the levels the engine can honestly state: [`Confidence::Exact`],
//! [`Confidence::Normalised`], [`Confidence::Alias`], plus [`Confidence::SavedMapping`] (a saved
//! mapping that binds by position, decision D1 of this package), [`Confidence::Chosen`] (the person
//! picked the column) and [`Confidence::None`]. There is no fuzzy, close or guess level
//! (UI plan section 2 step 3 and section 6; test `confidence_has_no_fuzzy_level`). The mockup's
//! "Close" and "Guess" chips are the deferred fuzzy ones and are not built.
//!
//! **Next** is enabled only when no blocking problem remains ([`MapStep::can_continue`]): a
//! required variable without a column, a column of the wrong type, a locale the person has not
//! given, a QR variable that cannot take text, and a saved mapping whose differences are still
//! being decided.
//!
//! **Secrets.** A secret variable's samples are built masked ([`SampleCell::masked`] takes no
//! text), and a secret variable cannot be given a typed default ([`EditView::set_default`]).
//! Nothing here holds a secret value, and there is no field to type one into (UI plan section 6).
//!
//! **Mockup states built** (numbers of P-21): 1 all mapped, 2 a required variable open, 3 wrong
//! type of data, 4 locale required, 5 same column name twice, 6 a copies-like column, 7 a secret
//! column, 8 save this mapping, 9 a saved mapping changed, 10 leading zeros and long values, and
//! 11 odd names (any state with hostile text: it is shown as text). None is left out.

use crate::screens::text::{DisplayText, display_text};

/// The most variable rows shown (the engine's `MAX_VARIABLES`; a test of the desktop host checks
/// the equality).
pub const MAX_VARIABLE_ROWS: usize = 512;
/// The most lines of a saved mapping's differences shown; the rest is counted.
pub const MAX_DIFF_SHOWN: usize = 50;
/// The most sample values shown for a variable or a column.
pub const MAX_SAMPLES: usize = 3;
/// The longest variable, column or mapping name shown, in characters.
pub const MAX_NAME_CHARS: usize = 80;
/// The longest sample value shown, in characters.
pub const MAX_SAMPLE_CHARS: usize = 40;
/// The longest text typed as "the same on every label", in characters.
pub const MAX_DEFAULT_CHARS: usize = 200;
/// The longest name a saved mapping may be given, in characters (the preset format's limit).
pub const MAX_SAVE_NAME_CHARS: usize = 120;
/// The most edits one `edit_mapping` call carries (the engine's `MAX_EDITS`).
pub const MAX_EDITS: usize = 1024;
/// The most columns one page of the column list holds (the file has at most 512).
pub const COLUMN_PAGE: u32 = 100;
/// The most "renamed" columns named in the duplicate header note.
pub const MAX_RENAMED_SHOWN: usize = 5;
/// What a secret sample looks like. Equal to the engine's `SAMPLE_MASK`.
pub const SECRET_MASK: &str = "\u{2022}\u{2022}\u{2022}";

/// The numbers of the P-21 states this module builds (11 is any state with hostile text).
pub const BUILT: [u8; 11] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
/// The states of P-21 not built, with the reason: none.
pub const NOT_BUILT: [(u8, &str); 0] = [];

// ---- kinds and confidence -----------------------------------------------------------------------

/// What a label variable holds, in plain words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VarKind {
    /// One line of text.
    Text,
    /// Several lines of text.
    Multiline,
    /// A number.
    Number,
    /// A date.
    Date,
    /// A counter the label makes itself.
    Counter,
    /// One of a list.
    Choice,
    /// Yes or no.
    Boolean,
    /// An image.
    Image,
    /// A secret.
    Secret,
    /// A QR code.
    Qr,
}

impl VarKind {
    /// The words on the row ("Required, text").
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Multiline => "several lines of text",
            Self::Number => "number",
            Self::Date => "date",
            Self::Counter => "counter",
            Self::Choice => "choice from a list",
            Self::Boolean => "yes or no",
            Self::Image => "image",
            Self::Secret => "secret",
            Self::Qr => "QR code",
        }
    }

    /// Whether a column can fill the variable (a counter and a QR code cannot).
    #[must_use]
    pub const fn takes_column(self) -> bool {
        !matches!(self, Self::Counter | Self::Qr)
    }

    /// Whether values are read as a number or a date, and so depend on the locale.
    #[must_use]
    pub const fn is_locale_dependent(self) -> bool {
        matches!(self, Self::Number | Self::Date)
    }
}

/// What a column of the file holds, as the engine read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnKind {
    /// Nothing in it.
    Empty,
    /// Yes or no words.
    Boolean,
    /// Whole numbers.
    Whole,
    /// Numbers with decimals.
    Decimal,
    /// Dates.
    Date,
    /// Dates with a time.
    DateTime,
    /// Times of day.
    Time,
    /// Digit strings that stay text (a leading zero or twelve or more digits).
    Identifier,
    /// Text with line breaks.
    Multiline,
    /// Anything else.
    Text,
}

impl ColumnKind {
    /// The words on the list.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Boolean => "yes or no",
            Self::Whole => "whole numbers",
            Self::Decimal => "numbers",
            Self::Date => "dates",
            Self::DateTime => "dates with a time",
            Self::Time => "times",
            Self::Identifier => "codes (kept as text)",
            Self::Multiline => "several lines of text",
            Self::Text => "text",
        }
    }
}

/// How sure the host is that a column belongs to a variable, and why. These are the only levels:
/// there is no fuzzy or guessed one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confidence {
    /// The column's name is the variable's name or label, byte for byte.
    Exact,
    /// The names are the same once capitals, spaces and punctuation are ignored.
    Normalised,
    /// The column's name is a known other name for the variable.
    Alias,
    /// A saved mapping binds the variable to this column by its position.
    SavedMapping,
    /// The person chose the column.
    Chosen,
    /// Nothing says the column belongs here (no column, or no name that matches).
    None,
}

impl Confidence {
    /// Every level, for tests.
    pub const ALL: [Self; 6] = [
        Self::Exact,
        Self::Normalised,
        Self::Alias,
        Self::SavedMapping,
        Self::Chosen,
        Self::None,
    ];

    /// The chip.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Exact => "Exact",
            Self::Normalised => "Normalised",
            Self::Alias => "Alias",
            Self::SavedMapping => "From saved mapping",
            Self::Chosen => "Chosen by you",
            Self::None => "None",
        }
    }

    /// The reason beside the chip, a fixed sentence. `bound` is whether a column is chosen.
    #[must_use]
    pub const fn reason(self, bound: bool) -> &'static str {
        match self {
            Self::Exact => "Same name as the variable.",
            Self::Normalised => "Same name once capitals, spaces and punctuation are ignored.",
            Self::Alias => "A known other name for this variable.",
            Self::SavedMapping => "Taken from your saved mapping, by the column's position.",
            Self::Chosen => "You chose this column.",
            Self::None if bound => "No name says this column belongs here. Check it.",
            Self::None => "No column looks like this variable.",
        }
    }
}

// ---- columns, samples, rows ---------------------------------------------------------------------

/// A column of the file, picked by its position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnPick {
    /// The column's position in the file, from 0.
    pub index: usize,
    /// Its name as the file has it (renamed when it appeared twice).
    pub name: DisplayText,
}

impl ColumnPick {
    /// A pick; the name is cleaned and cut.
    #[must_use]
    pub fn new(index: usize, name: &str) -> Self {
        Self {
            index,
            name: display_text(name, MAX_NAME_CHARS),
        }
    }
}

/// Where the sample values of a column come from.
#[derive(Clone, Copy, Debug)]
pub enum SamplesIn<'a> {
    /// The values, which are shown as they are.
    Values(&'a [&'a str]),
    /// The values are hidden (a secret): only how many there are goes through.
    Hidden(usize),
}

/// One sample value of a column. A masked one holds no value at all: it cannot be made from text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampleCell {
    text: DisplayText,
    masked: bool,
}

impl SampleCell {
    /// A value shown as it is (cleaned and cut).
    #[must_use]
    pub fn plain(text: &str) -> Self {
        Self {
            text: display_text(text, MAX_SAMPLE_CHARS),
            masked: false,
        }
    }

    /// A hidden value: the mask, never the text.
    #[must_use]
    pub fn masked() -> Self {
        Self {
            text: DisplayText::fixed_sentence(SECRET_MASK),
            masked: true,
        }
    }

    /// What is shown.
    #[must_use]
    pub fn text(&self) -> &DisplayText {
        &self.text
    }

    /// Whether the value is hidden.
    #[must_use]
    pub fn is_masked(&self) -> bool {
        self.masked
    }
}

/// Sample cells from `source`; `hide` (a secret) masks every one whatever the source says.
fn sample_cells(source: SamplesIn<'_>, hide: bool) -> Vec<SampleCell> {
    match (source, hide) {
        (SamplesIn::Values(values), false) => values
            .iter()
            .take(MAX_SAMPLES)
            .map(|v| SampleCell::plain(v))
            .collect(),
        (SamplesIn::Values(values), true) => (0..values.len().min(MAX_SAMPLES))
            .map(|_| SampleCell::masked())
            .collect(),
        (SamplesIn::Hidden(n), _) => (0..n.min(MAX_SAMPLES))
            .map(|_| SampleCell::masked())
            .collect(),
    }
}

/// A column as the drop-down lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnView {
    /// The column's position in the file.
    pub index: usize,
    /// The name.
    pub name: DisplayText,
    /// What the engine read it as.
    pub kind: ColumnKind,
    samples: Vec<SampleCell>,
    /// The variable that uses the column now, by position, if one does.
    pub used_by: Option<usize>,
    /// Whether the name was changed because the file has two columns with it.
    pub renamed: bool,
}

impl ColumnView {
    /// A column; names and samples are cleaned and cut. `hide` masks every sample (the column is
    /// picked for, or used by, a secret variable).
    #[must_use]
    pub fn new(
        index: usize,
        name: &str,
        kind: ColumnKind,
        samples: SamplesIn<'_>,
        hide: bool,
    ) -> Self {
        Self {
            index,
            name: display_text(name, MAX_NAME_CHARS),
            kind,
            samples: sample_cells(samples, hide),
            used_by: None,
            renamed: false,
        }
    }

    /// The sample values.
    #[must_use]
    pub fn samples(&self) -> &[SampleCell] {
        &self.samples
    }
}

// ---- problems and fixes -------------------------------------------------------------------------

/// What a person can do about a problem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixKind {
    /// Pick another column.
    AnotherColumn,
    /// Leave the variable empty (an optional variable).
    LeaveEmpty,
    /// Type a text that is the same on every label.
    SameText,
    /// Say how the values of the column are written.
    ColumnLocale,
    /// Read the column as text whatever it holds.
    TreatAsText,
    /// Use the column as the number of copies per row.
    UseAsCopies,
    /// Mark the column as not needed.
    IgnoreColumn,
}

impl FixKind {
    /// The words on the button.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AnotherColumn => "Choose another column",
            Self::LeaveEmpty => "Leave empty",
            Self::SameText => "Same text on every label",
            Self::ColumnLocale => "Say how the values are written",
            Self::TreatAsText => "Read as text",
            Self::UseAsCopies => "Use as copies per row",
            Self::IgnoreColumn => "Ignore this column",
        }
    }
}

/// What is wrong with a row or a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProblemKind {
    /// A required variable has no column.
    RequiredUnmapped,
    /// The column holds the wrong kind of data for the variable.
    IncompatibleType,
    /// Dates or numbers whose meaning depends on how they are written, and none was said.
    LocaleRequired,
    /// More than one column could be the variable.
    TwoColumns,
    /// The file has two columns with the same name.
    DuplicateHeader,
    /// A column looks like a number of copies.
    CopiesLike,
    /// A QR code variable cannot take text from a column.
    QrNeedsText,
    /// Another variable reads the same column.
    SharedColumn,
    /// Some values start with zeros and stay text.
    LeadingZeros,
    /// Some values are longer than the box.
    LongValues,
}

impl ProblemKind {
    /// Every kind, for tests.
    pub const ALL: [Self; 10] = [
        Self::RequiredUnmapped,
        Self::IncompatibleType,
        Self::LocaleRequired,
        Self::TwoColumns,
        Self::DuplicateHeader,
        Self::CopiesLike,
        Self::QrNeedsText,
        Self::SharedColumn,
        Self::LeadingZeros,
        Self::LongValues,
    ];

    /// What is wrong, in one sentence.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::RequiredUnmapped => "This variable is required and has no column yet.",
            Self::IncompatibleType => "That column holds the wrong kind of data for this variable.",
            Self::LocaleRequired => {
                "Reyin needs to know how the values in this column are written."
            }
            Self::TwoColumns => "Two columns could be this variable.",
            Self::DuplicateHeader => "The file has two columns with the same name.",
            Self::CopiesLike => "This column looks like a number of copies.",
            Self::QrNeedsText => {
                "This variable is a QR code and cannot be filled from a column of text."
            }
            Self::SharedColumn => "Another variable reads the same column.",
            Self::LeadingZeros => "Some values start with 0. They are kept as text.",
            Self::LongValues => "Some values are longer than the box on the label.",
        }
    }

    /// Why it happens.
    #[must_use]
    pub const fn cause(self) -> &'static str {
        match self {
            Self::RequiredUnmapped => {
                "No column in your file has a matching name or the right kind of values."
            }
            Self::IncompatibleType => {
                "Most of its values cannot be read as the kind of value the variable needs."
            }
            Self::LocaleRequired => {
                "The same text means different things in different countries, for example 03/04/2026."
            }
            Self::TwoColumns => {
                "More than one column in your file has the same name or a matching name."
            }
            Self::DuplicateHeader => {
                "We renamed the columns so you can tell them apart, and used the first one."
            }
            Self::CopiesLike => {
                "It holds whole numbers, which is how a number of copies per row is usually written."
            }
            Self::QrNeedsText => "A QR code variable is built by the label, not read from a file.",
            Self::SharedColumn => {
                "Two variables read the same column. That works, but it is often a slip."
            }
            Self::LeadingZeros => {
                "Reading them as numbers would drop the zeros, so 01234 would become 1234."
            }
            Self::LongValues => "The text will shrink or be cut to fit the label as designed.",
        }
    }

    /// What to do about it, in one sentence.
    #[must_use]
    pub const fn fix_text(self) -> &'static str {
        match self {
            Self::RequiredUnmapped => {
                "Choose a column, or type a text that is the same on every label."
            }
            Self::IncompatibleType => "Choose another column, or read this one as text.",
            Self::LocaleRequired => "Say how the values are written. We ask once for the column.",
            Self::TwoColumns => "Choose the one you want.",
            Self::DuplicateHeader => "Choose the other one if that is the one you want.",
            Self::CopiesLike => "Use it as copies per row, or ignore it.",
            Self::QrNeedsText => {
                "Choose another template, or change the label so the code holds a text variable."
            }
            Self::SharedColumn => "Choose another column if that was not on purpose.",
            Self::LeadingZeros => "Nothing to do. The zeros stay.",
            Self::LongValues => "Check these rows in the preview, the next step.",
        }
    }

    /// The fixes the screen offers for it.
    #[must_use]
    pub const fn fixes(self) -> &'static [FixKind] {
        match self {
            Self::RequiredUnmapped => &[FixKind::AnotherColumn, FixKind::SameText],
            Self::IncompatibleType => &[
                FixKind::AnotherColumn,
                FixKind::TreatAsText,
                FixKind::LeaveEmpty,
            ],
            Self::LocaleRequired => &[FixKind::ColumnLocale],
            Self::TwoColumns | Self::DuplicateHeader | Self::SharedColumn => {
                &[FixKind::AnotherColumn]
            }
            Self::CopiesLike => &[FixKind::UseAsCopies, FixKind::IgnoreColumn],
            Self::QrNeedsText | Self::LeadingZeros | Self::LongValues => &[],
        }
    }

    /// Whether this kind stops Next, given whether the variable is required. A locale the person
    /// has not given always stops it: the engine will not guess one.
    #[must_use]
    pub const fn blocks(self, required: bool) -> bool {
        match self {
            Self::LocaleRequired => true,
            Self::RequiredUnmapped | Self::QrNeedsText | Self::TwoColumns => required,
            // A wrong type of data blocks even an optional variable: nothing is silently left
            // empty on every label (mockup P-21 state 3, "Ship date, Optional, date").
            Self::IncompatibleType => true,
            Self::DuplicateHeader
            | Self::CopiesLike
            | Self::SharedColumn
            | Self::LeadingZeros
            | Self::LongValues => false,
        }
    }
}

/// A problem on a row: its kind, whether it stops Next and a detail sentence made of names and
/// numbers (never of file text without [`display_text`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// What is wrong.
    pub kind: ProblemKind,
    /// Whether it stops Next.
    pub blocking: bool,
    /// A sentence naming the column or the count, if it helps.
    pub detail: Option<DisplayText>,
    /// The column the problem is about, by position, when there is one (a column of the wrong
    /// type that "Read as text" would take).
    pub column: Option<usize>,
}

impl Problem {
    /// A problem of `kind` on a variable that is (or is not) `required`.
    #[must_use]
    pub fn new(kind: ProblemKind, required: bool) -> Self {
        Self {
            kind,
            blocking: kind.blocks(required),
            detail: None,
            column: None,
        }
    }

    /// The same problem about a column.
    #[must_use]
    pub fn on_column(mut self, column: usize) -> Self {
        self.column = Some(column);
        self
    }

    /// The same problem with a detail sentence (cleaned and cut).
    #[must_use]
    pub fn with_detail(mut self, detail: &str) -> Self {
        self.detail = Some(display_text(detail, 200));
        self
    }
}

/// How the person chose to read the values of a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocaleChoice {
    /// English (month first, a point for decimals).
    En,
    /// Brazilian Portuguese.
    PtBr,
    /// German.
    De,
    /// French.
    Fr,
    /// Spanish.
    Es,
    /// Let Reyin work it out value by value and warn when it is unsure. Only on request: it is
    /// never offered as a reading and never chosen for the person.
    Auto,
}

impl LocaleChoice {
    /// The concrete locales, in the order they are offered. `Auto` is not among them.
    pub const CONCRETE: [Self; 5] = [Self::En, Self::PtBr, Self::De, Self::Fr, Self::Es];

    /// The name of the locale.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::PtBr => "Portuguese (Brazil)",
            Self::De => "German",
            Self::Fr => "French",
            Self::Es => "Spanish",
            Self::Auto => "Work it out for each value",
        }
    }
}

/// One way the values of a column can be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadingKind {
    /// Day, then month.
    DayFirst,
    /// Month, then day.
    MonthFirst,
    /// A point separates the decimals (a comma groups thousands).
    DecimalPoint,
    /// A comma separates the decimals (a point groups thousands).
    DecimalComma,
}

impl ReadingKind {
    /// The words on the button.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::DayFirst => "Day first",
            Self::MonthFirst => "Month first",
            Self::DecimalPoint => "Decimal point",
            Self::DecimalComma => "Decimal comma",
        }
    }
}

/// One reading of an example value, offered when a locale is required.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    /// What kind of reading.
    pub kind: ReadingKind,
    /// The locale chosen if the person picks it. Never [`LocaleChoice::Auto`].
    pub locale: LocaleChoice,
    /// The example value as it is in the file.
    pub example: DisplayText,
    /// What it means in this reading ("3 April 2026").
    pub meaning: DisplayText,
}

impl Reading {
    /// A reading. `locale` must be concrete; `Auto` is only ever asked for explicitly.
    ///
    /// # Panics
    /// When `locale` is [`LocaleChoice::Auto`]: a reading is a way to read a value, and `auto` is
    /// not one (`auto_locale_only_on_request`).
    #[must_use]
    pub fn new(kind: ReadingKind, locale: LocaleChoice, example: &str, meaning: &str) -> Self {
        assert!(locale != LocaleChoice::Auto, "auto is not a reading");
        Self {
            kind,
            locale,
            example: display_text(example, MAX_SAMPLE_CHARS),
            meaning: display_text(meaning, 80),
        }
    }
}

/// The one question about a column whose values depend on the locale: asked once, with the
/// readings side by side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocaleQuestion {
    /// The variable it is for, by position.
    pub variable: usize,
    /// The column.
    pub column: ColumnPick,
    /// Whether the values are dates (otherwise numbers).
    pub dates: bool,
    /// The readings, one per distinct meaning (at least one).
    pub readings: Vec<Reading>,
}

impl LocaleQuestion {
    /// The question's sentence, naming the column.
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        let what = if self.dates {
            "How are the dates written?"
        } else {
            "How are the numbers written?"
        };
        // A column a secret variable also reads has no example: its values are not shown.
        let example = self.readings.first().map_or("", |r| r.example.as_str());
        let like = if example.is_empty() {
            String::new()
        } else {
            format!(" has values like {example}")
        };
        let like = if like.is_empty() {
            " is read by a secret variable, so no example is shown".to_owned()
        } else {
            like
        };
        display_text(
            &format!(
                "{what} The column {}{like}. We ask once for the whole column.",
                self.column.name
            ),
            300,
        )
    }

    /// The edit that answers the question with `reading` (a concrete locale).
    #[must_use]
    pub fn answer(&self, reading: usize) -> Option<EditView> {
        self.readings.get(reading).map(|r| EditView::SetLocale {
            variable: self.variable,
            locale: Some(r.locale),
        })
    }

    /// The edit that asks for `auto`: only when the person asks for it.
    #[must_use]
    pub fn request_auto(&self) -> EditView {
        EditView::SetLocale {
            variable: self.variable,
            locale: Some(LocaleChoice::Auto),
        }
    }
}

/// What the person decided about a column that looks like a number of copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopiesChoice {
    /// Not decided; nothing is used.
    Undecided,
    /// The column is the number of copies per row.
    Use,
    /// The column is ignored.
    Ignore,
}

/// A column that looks like a number of copies (P-21 state 6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopiesOffer {
    /// The column.
    pub column: ColumnPick,
    /// The smallest value.
    pub min: u64,
    /// The largest value.
    pub max: u64,
    /// The rows of the file.
    pub rows: u64,
    /// How many labels the rows would print with it, when every row has a whole number.
    pub labels: Option<u64>,
    /// What the person decided.
    pub choice: CopiesChoice,
}

impl CopiesOffer {
    /// The question's sentence.
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        display_text(
            &format!(
                "The column {} looks like a number of copies. It holds whole numbers from {} to {}. Use it to print that many labels for each row?",
                self.column.name, self.min, self.max
            ),
            300,
        )
    }

    /// "With Qty as copies, 142 rows would print 284 labels."
    #[must_use]
    pub fn total_sentence(&self) -> Option<DisplayText> {
        self.labels.map(|labels| {
            display_text(
                &format!(
                    "With {} as copies, {} row{} would print {} label{}.",
                    self.column.name,
                    self.rows,
                    if self.rows == 1 { "" } else { "s" },
                    labels,
                    if labels == 1 { "" } else { "s" }
                ),
                200,
            )
        })
    }
}

/// The note about a file that has two columns with the same name (P-21 state 5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateHeaders {
    /// The name that appeared more than once.
    pub name: DisplayText,
    /// The new names of the later columns (at most [`MAX_RENAMED_SHOWN`]).
    pub renamed: Vec<DisplayText>,
    /// How many columns were renamed in all.
    pub count: u32,
}

impl DuplicateHeaders {
    /// The note; names are cleaned and cut.
    #[must_use]
    pub fn new(name: &str, renamed: &[&str], count: u32) -> Self {
        Self {
            name: display_text(name, MAX_NAME_CHARS),
            renamed: renamed
                .iter()
                .take(MAX_RENAMED_SHOWN)
                .map(|n| display_text(n, MAX_NAME_CHARS))
                .collect(),
            count,
        }
    }

    /// The sentence.
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        let names: Vec<&str> = self.renamed.iter().map(DisplayText::as_str).collect();
        display_text(
            &format!(
                "Two columns are named {}. We called them {} and {} so you can tell them apart. We used the first one. Check that this is the one you want.",
                self.name,
                self.name,
                names.join(", ")
            ),
            400,
        )
    }
}

/// An edit the person asked for that the engine would not take, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected {
    /// The variable, by position.
    pub variable: usize,
    /// The column that was refused.
    pub column: ColumnPick,
    /// Why (always `IncompatibleType` today).
    pub kind: ProblemKind,
}

/// A variable of the label and the column it reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariableRow {
    /// The variable's position in the template.
    pub index: usize,
    /// Its name (the label if it has one).
    pub name: DisplayText,
    /// What it holds.
    pub kind: VarKind,
    /// Whether it must have a value.
    pub required: bool,
    secret_present: bool,
    /// The column it reads, if any.
    pub bound: Option<ColumnPick>,
    /// How sure the host is.
    pub confidence: Confidence,
    samples: Vec<SampleCell>,
    /// What is wrong, if anything.
    pub problems: Vec<Problem>,
    /// The text typed as "the same on every label", if any.
    pub default_text: Option<DisplayText>,
    /// How the person said the values are written, if they did.
    pub locale: Option<LocaleChoice>,
    /// Whether the column is read as text whatever it holds.
    pub as_text: bool,
    /// Whether the column comes from a saved mapping the person applied.
    pub from_saved: bool,
}

/// The parts of a [`VariableRow`] as the host has them.
#[derive(Clone, Debug)]
pub struct RowParts<'a> {
    /// Position in the template.
    pub index: usize,
    /// Name.
    pub name: &'a str,
    /// Kind.
    pub kind: VarKind,
    /// Whether it must have a value.
    pub required: bool,
    /// The column it reads.
    pub bound: Option<(usize, &'a str)>,
    /// How sure.
    pub confidence: Confidence,
    /// Sample values of the column. For a secret variable only the count is used.
    pub samples: SamplesIn<'a>,
    /// What is wrong.
    pub problems: Vec<Problem>,
    /// The typed default, if any.
    pub default_text: Option<&'a str>,
    /// The locale the person gave.
    pub locale: Option<LocaleChoice>,
    /// Whether it is read as text.
    pub as_text: bool,
    /// Whether the column comes from a saved mapping the person applied.
    pub from_saved: bool,
    /// Whether a secret variable reads the same column: its samples are masked whatever this row's
    /// own kind is.
    pub column_hidden: bool,
}

impl VariableRow {
    /// A row: every text is cleaned and cut, and a secret variable's samples are masked whatever
    /// the host passed.
    #[must_use]
    pub fn new(parts: RowParts<'_>) -> Self {
        let secret_present = parts.kind == VarKind::Secret;
        Self {
            index: parts.index,
            name: display_text(parts.name, MAX_NAME_CHARS),
            kind: parts.kind,
            required: parts.required,
            secret_present,
            bound: parts.bound.map(|(i, n)| ColumnPick::new(i, n)),
            confidence: parts.confidence,
            samples: sample_cells(parts.samples, secret_present || parts.column_hidden),
            problems: parts.problems,
            // A secret variable never has a typed default (the column's masked values are all
            // that may be shown).
            default_text: if secret_present {
                None
            } else {
                parts
                    .default_text
                    .map(|t| display_text(t, MAX_DEFAULT_CHARS))
            },
            locale: parts.locale,
            as_text: parts.as_text,
            from_saved: parts.from_saved && parts.confidence != Confidence::Chosen,
        }
    }

    /// The reason beside the chip: for a column that came from a saved mapping it says what the
    /// saved name matched, not the variable's name.
    #[must_use]
    pub const fn confidence_reason(&self) -> &'static str {
        if self.from_saved {
            match self.confidence {
                Confidence::Exact => "The column name in your saved mapping is in this file.",
                Confidence::Normalised => {
                    "The column name in your saved mapping is in this file, once capitals, spaces and punctuation are ignored."
                }
                Confidence::Alias => {
                    "Your saved mapping lists this as another name for the column."
                }
                _ => self.confidence.reason(self.bound.is_some()),
            }
        } else {
            self.confidence.reason(self.bound.is_some())
        }
    }

    /// Whether the variable is a secret.
    #[must_use]
    pub fn is_secret(&self) -> bool {
        self.secret_present
    }

    /// The sample values of its column (masked for a secret).
    #[must_use]
    pub fn samples(&self) -> &[SampleCell] {
        &self.samples
    }

    /// Whether a problem stops Next.
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        self.problems.iter().any(|p| p.blocking)
    }

    /// Whether the variable needs no column (a counter or a QR code).
    #[must_use]
    pub fn needs_column(&self) -> bool {
        self.kind.takes_column()
    }

    /// Whether the variable has a column or a typed text.
    #[must_use]
    pub fn is_filled(&self) -> bool {
        self.bound.is_some() || self.default_text.is_some()
    }

    /// The words of the Fix column: "Nothing to fix" or the first fix of the first problem.
    #[must_use]
    pub fn fix_summary(&self) -> &'static str {
        self.problems
            .iter()
            .find(|p| p.blocking)
            .or_else(|| self.problems.first())
            .and_then(|p| p.kind.fixes().first())
            .map_or("Nothing to fix", |f| f.label())
    }
}

// ---- edits --------------------------------------------------------------------------------------

/// Why a typed default is not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultRefused {
    /// The variable is a secret: its values come from the file and are never typed here.
    Secret,
    /// The variable is not text, a number, a date, a choice or a yes or no.
    NotFillable,
    /// The text is empty.
    Empty,
    /// The text is longer than [`MAX_DEFAULT_CHARS`].
    TooLong,
    /// The text holds a control character (a line break is allowed in several lines of text only).
    Control,
}

impl DefaultRefused {
    /// The sentence shown.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Secret => {
                "A secret variable takes its values from the file only. Nothing is typed here."
            }
            Self::NotFillable => "This variable cannot be filled with a typed text.",
            Self::Empty => "Type the text first.",
            Self::TooLong => "That text is too long.",
            Self::Control => "That text has characters that cannot be printed.",
        }
    }
}

/// What the person changes in the mapping. Variables and columns are positions; the one free text
/// is a typed default, which goes to the host unchanged.
#[derive(Clone, PartialEq, Eq)]
pub enum EditView {
    /// Read `column` into the variable. Refused when the values do not fit.
    Bind {
        /// The variable's position.
        variable: usize,
        /// The column's position.
        column: usize,
    },
    /// Read `column` into the variable as text whatever it holds.
    BindAsText {
        /// The variable's position.
        variable: usize,
        /// The column's position.
        column: usize,
    },
    /// Give the variable no column.
    Unbind {
        /// The variable's position.
        variable: usize,
    },
    /// Say how the values of the variable's column are written. `Auto` only on request.
    SetLocale {
        /// The variable's position.
        variable: usize,
        /// The locale; `None` takes the answer back.
        locale: Option<LocaleChoice>,
    },
    /// Trim spaces around the values.
    SetTrim {
        /// The variable's position.
        variable: usize,
        /// Whether to trim.
        trim: bool,
    },
    /// Mark the column as not needed.
    IgnoreColumn {
        /// The column's position.
        column: usize,
    },
    /// Use a column as the number of copies per row (`None` stops using one).
    UseCopies {
        /// The column's position.
        column: Option<usize>,
    },
    /// A text that is the same on every label (`None` takes it away).
    SetDefault {
        /// The variable's position.
        variable: usize,
        /// The text.
        text: Option<String>,
    },
}

impl std::fmt::Debug for EditView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The typed default is not printed: a debug line must never carry a value of the person.
        match self {
            Self::SetDefault { variable, text } => f
                .debug_struct("SetDefault")
                .field("variable", variable)
                .field("text", &text.as_ref().map(|t| t.chars().count()))
                .finish(),
            Self::Bind { variable, column } => f
                .debug_struct("Bind")
                .field("variable", variable)
                .field("column", column)
                .finish(),
            Self::BindAsText { variable, column } => f
                .debug_struct("BindAsText")
                .field("variable", variable)
                .field("column", column)
                .finish(),
            Self::Unbind { variable } => f
                .debug_struct("Unbind")
                .field("variable", variable)
                .finish(),
            Self::SetLocale { variable, locale } => f
                .debug_struct("SetLocale")
                .field("variable", variable)
                .field("locale", locale)
                .finish(),
            Self::SetTrim { variable, trim } => f
                .debug_struct("SetTrim")
                .field("variable", variable)
                .field("trim", trim)
                .finish(),
            Self::IgnoreColumn { column } => f
                .debug_struct("IgnoreColumn")
                .field("column", column)
                .finish(),
            Self::UseCopies { column } => {
                f.debug_struct("UseCopies").field("column", column).finish()
            }
        }
    }
}

impl EditView {
    /// The edit that types `text` as the value of `row` on every label.
    ///
    /// # Errors
    /// [`DefaultRefused`] for a secret variable, a variable that is not filled from text, an
    /// empty or too long text, and a text with a control character (a line break is allowed only
    /// in several lines of text).
    pub fn set_default(row: &VariableRow, text: &str) -> Result<Self, DefaultRefused> {
        if row.is_secret() {
            return Err(DefaultRefused::Secret);
        }
        if !row.kind.takes_column() || row.kind == VarKind::Image {
            return Err(DefaultRefused::NotFillable);
        }
        validate_default(text, row.kind == VarKind::Multiline)?;
        Ok(Self::SetDefault {
            variable: row.index,
            text: Some(text.to_owned()),
        })
    }
}

/// Check a typed default.
///
/// # Errors
/// [`DefaultRefused::Empty`], [`DefaultRefused::TooLong`] or [`DefaultRefused::Control`].
pub fn validate_default(text: &str, multiline: bool) -> Result<(), DefaultRefused> {
    if text.is_empty() {
        return Err(DefaultRefused::Empty);
    }
    if text.chars().count() > MAX_DEFAULT_CHARS {
        return Err(DefaultRefused::TooLong);
    }
    let bad = text
        .chars()
        .any(|c| c.is_control() && !(multiline && c == '\n'));
    if bad {
        return Err(DefaultRefused::Control);
    }
    Ok(())
}

// ---- saved mappings -----------------------------------------------------------------------------

/// A saved mapping, by its place in the host's last list. A number, never the file's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MappingId(u32);

impl MappingId {
    /// The id of the `index`-th entry of the last list. Host and fakes only.
    #[must_use]
    pub const fn issue(index: u32) -> Self {
        Self(index)
    }

    /// The position.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }
}

/// Whether a saved mapping could be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MappingStatus {
    /// It was read.
    Readable,
    /// The file is damaged, too large, from a newer version or otherwise not a mapping.
    Unreadable,
}

/// One row of the "Saved mappings" list. An unreadable file is one row with a fixed sentence:
/// its name and content are never shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappingSummary {
    /// Its place in the list.
    pub id: MappingId,
    /// Whether it could be read.
    pub status: MappingStatus,
    /// The name (a fixed sentence for an unreadable one).
    pub name: DisplayText,
    /// How many variables it binds.
    pub bindings: u32,
    /// When it was last saved (a date), or empty.
    pub updated: DisplayText,
    /// Whether it was saved for the template in use.
    pub for_this_template: bool,
}

impl MappingSummary {
    /// The sentence of an unreadable row.
    pub const UNREADABLE: &'static str =
        "A saved mapping that could not be read. It was left as it is.";

    /// A readable row; texts are cleaned and cut.
    #[must_use]
    pub fn readable(
        id: MappingId,
        name: &str,
        bindings: u32,
        updated: &str,
        for_this_template: bool,
    ) -> Self {
        Self {
            id,
            status: MappingStatus::Readable,
            name: display_text(name, MAX_NAME_CHARS),
            bindings,
            updated: display_text(updated, 20),
            for_this_template,
        }
    }

    /// An unreadable row.
    #[must_use]
    pub fn unreadable(id: MappingId) -> Self {
        Self {
            id,
            status: MappingStatus::Unreadable,
            name: DisplayText::fixed_sentence(Self::UNREADABLE),
            bindings: 0,
            updated: DisplayText::default(),
            for_this_template: false,
        }
    }
}

/// What saving a mapping did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    /// It was saved.
    Saved,
    /// A saved mapping with this name exists; nothing was written. It holds the existing mapping's
    /// name, so the screen can say which one would go. Saving again with `replace` replaces it.
    WouldReplace(DisplayText),
}

/// Why a name for a saved mapping is not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameRefused {
    /// Nothing typed.
    Empty,
    /// Longer than [`MAX_SAVE_NAME_CHARS`].
    TooLong,
    /// A control character.
    Control,
    /// The host cannot make a saved mapping of this name (a reserved name, or characters its file
    /// format does not take).
    Reserved,
}

impl NameRefused {
    /// The sentence shown.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Empty => "Give the mapping a name.",
            Self::TooLong => "That name is too long.",
            Self::Control => "That name has characters that cannot be used.",
            Self::Reserved => "That name cannot be used for a saved mapping. Try another one.",
        }
    }
}

/// Check the name typed for a saved mapping (the host checks it again).
///
/// # Errors
/// [`NameRefused`].
pub fn validate_save_name(name: &str) -> Result<(), NameRefused> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(NameRefused::Empty);
    }
    if trimmed.chars().count() > MAX_SAVE_NAME_CHARS {
        return Err(NameRefused::TooLong);
    }
    // Control characters, direction marks and invisible characters are refused: they are the ones
    // `display_text` removes, and a name that shows differently from what was typed is a trap.
    if display_text(trimmed, MAX_SAVE_NAME_CHARS * 2).as_str() != trimmed {
        return Err(NameRefused::Control);
    }
    Ok(())
}

/// How one variable differs between a saved mapping and the mapping now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffChange {
    /// Applying the saved mapping gives the variable a column it has none now.
    Added,
    /// Applying it takes the variable's column away.
    Removed,
    /// Applying it changes the column.
    Changed,
}

/// One line of the differences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    /// The variable.
    pub variable: DisplayText,
    /// What applying would do.
    pub change: DiffChange,
    /// The column in the saved mapping, if any.
    pub saved: Option<DisplayText>,
    /// The column now, if any.
    pub now: Option<DisplayText>,
}

impl DiffLine {
    /// A line; names are cleaned and cut.
    #[must_use]
    pub fn new(variable: &str, saved: Option<&str>, now: Option<&str>) -> Option<Self> {
        let change = match (saved, now) {
            (Some(a), Some(b)) if a == b => return None,
            (Some(_), Some(_)) => DiffChange::Changed,
            (Some(_), None) => DiffChange::Added,
            (None, Some(_)) => DiffChange::Removed,
            (None, None) => return None,
        };
        Some(Self {
            variable: display_text(variable, MAX_NAME_CHARS),
            change,
            saved: saved.map(|s| display_text(s, MAX_NAME_CHARS)),
            now: now.map(|s| display_text(s, MAX_NAME_CHARS)),
        })
    }
}

/// The differences between a saved mapping and the mapping now, bounded: at most
/// [`MAX_DIFF_SHOWN`] lines are kept and the rest is counted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappingDiff {
    lines: Vec<DiffLine>,
    added: u32,
    removed: u32,
    changed: u32,
}

impl MappingDiff {
    /// The differences from every line; the lines kept are the first [`MAX_DIFF_SHOWN`].
    #[must_use]
    pub fn new(mut all: Vec<DiffLine>) -> Self {
        let count = |change: DiffChange| {
            u32::try_from(all.iter().filter(|l| l.change == change).count()).unwrap_or(u32::MAX)
        };
        let (added, removed, changed) = (
            count(DiffChange::Added),
            count(DiffChange::Removed),
            count(DiffChange::Changed),
        );
        all.truncate(MAX_DIFF_SHOWN);
        Self {
            lines: all,
            added,
            removed,
            changed,
        }
    }

    /// The lines shown.
    #[must_use]
    pub fn shown(&self) -> &[DiffLine] {
        &self.lines
    }

    /// How many differences there are in all.
    #[must_use]
    pub fn total(&self) -> u32 {
        self.added + self.removed + self.changed
    }

    /// How many are not shown.
    #[must_use]
    pub fn more(&self) -> u32 {
        self.total()
            .saturating_sub(u32::try_from(self.lines.len()).unwrap_or(u32::MAX))
    }

    /// Variables the saved mapping would give a column.
    #[must_use]
    pub fn added(&self) -> u32 {
        self.added
    }

    /// Variables the saved mapping would take the column from.
    #[must_use]
    pub fn removed(&self) -> u32 {
        self.removed
    }

    /// Variables whose column would change.
    #[must_use]
    pub fn changed(&self) -> u32 {
        self.changed
    }

    /// "and 70 more" when lines are left out.
    #[must_use]
    pub fn more_sentence(&self) -> Option<String> {
        (self.more() > 0).then(|| format!("and {} more", self.more()))
    }
}

// ---- the mapping as the screen sees it ----------------------------------------------------------

/// The mapping of one template to one file, as display data. The host keeps the mapping itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappingView {
    /// One row per variable, in the template's order (at most [`MAX_VARIABLE_ROWS`]).
    pub variables: Vec<VariableRow>,
    /// How many columns the file has.
    pub columns_total: u32,
    /// How many columns no variable reads.
    pub unused_columns: u32,
    /// The question about a locale, if one is open.
    pub locale_question: Option<LocaleQuestion>,
    /// The column that looks like a number of copies, if one does.
    pub copies: Option<CopiesOffer>,
    /// The note about renamed columns, if the file had any.
    pub duplicate_headers: Option<DuplicateHeaders>,
    /// The saved mapping that recognised the file, if one did.
    pub recognised: Option<MappingId>,
    /// The name of the saved mapping applied, if one was.
    pub applied: Option<DisplayText>,
    /// An edit the engine refused, if the last one was.
    pub rejected: Option<Rejected>,
    /// The columns the host names by position: those a secret variable reads, and the renamed twin
    /// of such a column (the reader calls a repeated name `<name>_2`, which holds the hidden one).
    /// A screen that prints the file's column names must use "Column N" for these.
    pub named_by_position: std::collections::BTreeSet<usize>,
}

impl MappingView {
    /// A view of `variables`, bounded; the rest is empty.
    #[must_use]
    pub fn new(mut variables: Vec<VariableRow>, columns_total: u32, unused_columns: u32) -> Self {
        variables.truncate(MAX_VARIABLE_ROWS);
        Self {
            variables,
            columns_total,
            unused_columns,
            locale_question: None,
            copies: None,
            duplicate_headers: None,
            recognised: None,
            applied: None,
            rejected: None,
            named_by_position: std::collections::BTreeSet::new(),
        }
    }

    /// The rows that take a column.
    #[must_use]
    pub fn mappable(&self) -> usize {
        self.variables.iter().filter(|v| v.needs_column()).count()
    }

    /// How many of them have a column or a typed text.
    #[must_use]
    pub fn filled(&self) -> usize {
        self.variables
            .iter()
            .filter(|v| v.needs_column() && v.is_filled())
            .count()
    }

    /// Problems that stop Next, with the row they are on.
    #[must_use]
    pub fn blocking(&self) -> Vec<(usize, &Problem)> {
        let mut found: Vec<(usize, &Problem)> = self
            .variables
            .iter()
            .flat_map(|v| {
                v.problems
                    .iter()
                    .filter(|p| p.blocking)
                    .map(move |p| (v.index, p))
            })
            .collect();
        found.sort_by_key(|(index, _)| *index);
        found
    }

    /// Whether any variable is a secret.
    #[must_use]
    pub fn has_secret(&self) -> bool {
        self.variables.iter().any(VariableRow::is_secret)
    }

    /// The columns the screen must name by position: the host's own set
    /// ([`MappingView::named_by_position`], twins included) and the columns the secret rows say
    /// they read. The screen must not keep printing the names it was given at read time (in a file
    /// with no header row a name is the first value of the column).
    #[must_use]
    pub fn hidden_columns(&self) -> std::collections::BTreeSet<usize> {
        let mut set = self.named_by_position.clone();
        set.extend(
            self.variables
                .iter()
                .filter(|r| r.is_secret())
                .filter_map(|r| r.bound.as_ref().map(|b| b.index)),
        );
        set
    }
}

/// What the job keeps of step 3 once the screen is left: whether it may go on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MappingProgress {
    /// How many problems still stop Next.
    pub blocking: u32,
    /// Whether the label has a secret variable (a batch with one cannot resume after a restart).
    pub secret_present: bool,
}

impl MappingProgress {
    /// Whether the person may go on to the preview.
    #[must_use]
    pub fn is_ready(self) -> bool {
        self.blocking == 0
    }
}

/// The state of step 3, by the mockup's numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapState {
    /// P-21 state 1: every variable has a column and nothing is wrong.
    AllMapped,
    /// P-21 state 2: a required variable has no column.
    RequiredMissing,
    /// P-21 state 3: a column holds the wrong kind of data.
    WrongType,
    /// P-21 state 4: dates or numbers need a locale the person has not given.
    LocaleRequired,
    /// P-21 state 5: the file has two columns with the same name.
    DuplicateHeader,
    /// P-21 state 6: a column looks like a number of copies.
    CopiesLike,
    /// P-21 state 7: the label has a secret variable.
    SecretColumn,
    /// P-21 state 8: the save dialog is open.
    SaveThisMapping,
    /// P-21 state 9: a saved mapping's differences are shown before it is applied.
    SavedMappingChanged,
    /// P-21 state 10: values start with zeros or are longer than the box.
    LeadingZerosAndLong,
}

impl MapState {
    /// The number of the mockup state.
    #[must_use]
    pub const fn p21_state(self) -> u8 {
        match self {
            Self::AllMapped => 1,
            Self::RequiredMissing => 2,
            Self::WrongType => 3,
            Self::LocaleRequired => 4,
            Self::DuplicateHeader => 5,
            Self::CopiesLike => 6,
            Self::SecretColumn => 7,
            Self::SaveThisMapping => 8,
            Self::SavedMappingChanged => 9,
            Self::LeadingZerosAndLong => 10,
        }
    }
}

/// The form of the save dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveForm {
    /// The name typed.
    pub name: String,
    /// Why the name is not accepted, or that a mapping with the name exists.
    pub notice: Option<SaveNotice>,
}

/// What the save dialog says after an attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveNotice {
    /// The name was refused.
    Name(NameRefused),
    /// A saved mapping with this name exists (its name is held); a second, explicit save replaces
    /// it.
    Exists(DisplayText),
    /// The host could not write the file.
    Failed,
}

impl SaveNotice {
    /// The sentence shown.
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        match self {
            Self::Name(n) => DisplayText::fixed_sentence(n.sentence()),
            Self::Exists(name) => display_text(
                &format!(
                    "A saved mapping called {name} exists. Replace it, or give this one another name."
                ),
                200,
            ),
            Self::Failed => DisplayText::fixed_sentence(
                "Reyin could not save the mapping. Nothing was changed.",
            ),
        }
    }
}

/// What the screen has open over the mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Panel {
    /// Nothing.
    None,
    /// The save dialog.
    Save(SaveForm),
    /// The differences of a saved mapping, waiting for a decision.
    Diff {
        /// The saved mapping.
        id: MappingId,
        /// Its differences.
        diff: MappingDiff,
    },
}

/// Step 3 as the screen holds it: the mapping view and what is open over it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapStep {
    view: MappingView,
    panel: Panel,
}

impl MapStep {
    /// The step for a mapping view, with nothing open.
    #[must_use]
    pub fn new(view: MappingView) -> Self {
        Self {
            view,
            panel: Panel::None,
        }
    }

    /// The mapping.
    #[must_use]
    pub fn view(&self) -> &MappingView {
        &self.view
    }

    /// What is open.
    #[must_use]
    pub fn panel(&self) -> &Panel {
        &self.panel
    }

    /// Take a new view of the mapping (after an edit); what is open stays open.
    pub fn set_view(&mut self, view: MappingView) {
        self.view = view;
    }

    /// Open the save dialog with a suggested name.
    pub fn open_save(&mut self, suggested: &str) {
        self.panel = Panel::Save(SaveForm {
            name: suggested.chars().take(MAX_SAVE_NAME_CHARS).collect(),
            notice: None,
        });
    }

    /// The name typed in the save dialog.
    pub fn set_save_name(&mut self, name: &str) {
        if let Panel::Save(form) = &mut self.panel {
            form.name = name.chars().take(MAX_SAVE_NAME_CHARS * 2).collect();
            form.notice = None;
        }
    }

    /// Say what the save dialog should show.
    pub fn set_save_notice(&mut self, notice: Option<SaveNotice>) {
        if let Panel::Save(form) = &mut self.panel {
            form.notice = notice;
        }
    }

    /// Show the differences of a saved mapping before it is applied.
    pub fn show_diff(&mut self, id: MappingId, diff: MappingDiff) {
        self.panel = Panel::Diff { id, diff };
    }

    /// Close whatever is open.
    pub fn close_panel(&mut self) {
        self.panel = Panel::None;
    }

    /// The state by the mockup's numbers. What is open comes first, then the problems that stop
    /// Next in the order the person meets them, then the notes.
    #[must_use]
    pub fn state(&self) -> MapState {
        match &self.panel {
            Panel::Save(_) => return MapState::SaveThisMapping,
            Panel::Diff { .. } => return MapState::SavedMappingChanged,
            Panel::None => {}
        }
        let has = |kind: ProblemKind| {
            self.view
                .variables
                .iter()
                .any(|v| v.problems.iter().any(|p| p.kind == kind))
        };
        if self.view.locale_question.is_some() || has(ProblemKind::LocaleRequired) {
            MapState::LocaleRequired
        } else if has(ProblemKind::RequiredUnmapped)
            || has(ProblemKind::TwoColumns)
            || has(ProblemKind::QrNeedsText)
        {
            MapState::RequiredMissing
        } else if has(ProblemKind::IncompatibleType) || self.view.rejected.is_some() {
            MapState::WrongType
        } else if self.view.duplicate_headers.is_some() {
            MapState::DuplicateHeader
        } else if self
            .view
            .copies
            .as_ref()
            .is_some_and(|c| c.choice == CopiesChoice::Undecided)
        {
            MapState::CopiesLike
        } else if self.view.has_secret() {
            MapState::SecretColumn
        } else if has(ProblemKind::LeadingZeros) || has(ProblemKind::LongValues) {
            MapState::LeadingZerosAndLong
        } else {
            MapState::AllMapped
        }
    }

    /// How many problems stop Next. A saved mapping waiting for a decision counts as one.
    #[must_use]
    pub fn blocking_count(&self) -> u32 {
        let rows = u32::try_from(self.view.blocking().len()).unwrap_or(u32::MAX);
        let question = u32::from(
            self.view.locale_question.is_some()
                && !self.view.variables.iter().any(|v| {
                    v.problems
                        .iter()
                        .any(|p| p.kind == ProblemKind::LocaleRequired)
                }),
        );
        let panel = u32::from(matches!(self.panel, Panel::Diff { .. }));
        rows + question + panel
    }

    /// Whether Next is enabled: no problem that stops it remains.
    #[must_use]
    pub fn can_continue(&self) -> bool {
        self.blocking_count() == 0
    }

    /// What the job keeps of this step.
    #[must_use]
    pub fn progress(&self) -> MappingProgress {
        MappingProgress {
            blocking: self.blocking_count(),
            secret_present: self.view.has_secret(),
        }
    }

    /// What Next says while it is disabled ("Postcode needs a column").
    #[must_use]
    pub fn continue_blocker(&self) -> Option<DisplayText> {
        if self.can_continue() {
            return None;
        }
        if matches!(self.panel, Panel::Diff { .. }) {
            return Some(DisplayText::fixed_sentence(
                "Decide about the saved mapping first",
            ));
        }
        if self.view.locale_question.is_some() {
            return Some(DisplayText::fixed_sentence(
                "Say how the values are written first",
            ));
        }
        let (index, problem) = *self.view.blocking().first()?;
        let name = self
            .view
            .variables
            .iter()
            .find(|v| v.index == index)
            .map(|v| v.name.as_str())
            .unwrap_or_default();
        let text = match problem.kind {
            ProblemKind::RequiredUnmapped | ProblemKind::TwoColumns => {
                format!("{name} needs a column")
            }
            ProblemKind::IncompatibleType => format!("{name} has the wrong type of data"),
            ProblemKind::LocaleRequired => "Say how the values are written first".to_owned(),
            ProblemKind::QrNeedsText => format!("{name} cannot be filled from a column"),
            _ => format!("{name} needs a look"),
        };
        Some(display_text(&text, 120))
    }

    /// "6 of 7 variables have a column".
    #[must_use]
    pub fn summary_line(&self) -> String {
        format!(
            "{} of {} variable{} have a column",
            self.view.filled(),
            self.view.mappable(),
            if self.view.mappable() == 1 { "" } else { "s" }
        )
    }

    /// The count under the summary: "1 required variable open", "1 wrong type of data".
    #[must_use]
    pub fn headline_problem(&self) -> Option<String> {
        let required = self
            .view
            .blocking()
            .iter()
            .filter(|(_, p)| {
                matches!(
                    p.kind,
                    ProblemKind::RequiredUnmapped | ProblemKind::TwoColumns
                )
            })
            .count();
        let wrong = self
            .view
            .variables
            .iter()
            .filter(|v| {
                v.problems
                    .iter()
                    .any(|p| p.kind == ProblemKind::IncompatibleType)
            })
            .count();
        if required > 0 {
            Some(format!(
                "{required} required variable{} open",
                if required == 1 { "" } else { "s" }
            ))
        } else if wrong > 0 {
            Some(format!(
                "{wrong} wrong type{} of data",
                if wrong == 1 { "" } else { "s" }
            ))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::corpus::XSS_CORPUS;

    fn row(index: usize, name: &str, kind: VarKind, required: bool) -> RowParts<'_> {
        RowParts {
            index,
            name,
            kind,
            required,
            bound: None,
            confidence: Confidence::None,
            samples: SamplesIn::Values(&[]),
            problems: Vec::new(),
            default_text: None,
            locale: None,
            as_text: false,
            from_saved: false,
            column_hidden: false,
        }
    }

    fn bound<'a>(mut parts: RowParts<'a>, column: (usize, &'a str), c: Confidence) -> RowParts<'a> {
        parts.bound = Some(column);
        parts.confidence = c;
        parts.samples = SamplesIn::Values(&["Jane Example", "Sam Placeholder"]);
        parts
    }

    fn view(rows: Vec<RowParts<'_>>) -> MappingView {
        MappingView::new(rows.into_iter().map(VariableRow::new).collect(), 8, 0)
    }

    fn all_mapped() -> MappingView {
        view(vec![
            bound(
                row(0, "Name", VarKind::Text, true),
                (0, "Name"),
                Confidence::Exact,
            ),
            bound(
                row(1, "Street", VarKind::Text, true),
                (2, "Address"),
                Confidence::Alias,
            ),
        ])
    }

    fn with_problem(kind: ProblemKind, required: bool, kind_of: VarKind) -> MappingView {
        let mut parts = row(0, "Postcode", kind_of, required);
        parts.problems = vec![Problem::new(kind, required)];
        view(vec![parts])
    }

    fn question() -> LocaleQuestion {
        LocaleQuestion {
            variable: 0,
            column: ColumnPick::new(3, "Shipped"),
            dates: true,
            readings: vec![
                Reading::new(
                    ReadingKind::DayFirst,
                    LocaleChoice::PtBr,
                    "03/04/2026",
                    "3 April 2026",
                ),
                Reading::new(
                    ReadingKind::MonthFirst,
                    LocaleChoice::En,
                    "03/04/2026",
                    "4 March 2026",
                ),
            ],
        }
    }

    #[test]
    fn map_state_for_each_p21_state() {
        let state = |step: &MapStep| step.state().p21_state();
        // 1 all mapped
        assert_eq!(state(&MapStep::new(all_mapped())), 1);
        // 2 a required variable open
        let two = with_problem(ProblemKind::RequiredUnmapped, true, VarKind::Text);
        assert_eq!(state(&MapStep::new(two)), 2);
        // 3 wrong type
        let three = with_problem(ProblemKind::IncompatibleType, true, VarKind::Date);
        assert_eq!(state(&MapStep::new(three)), 3);
        // 4 locale required
        let mut four = all_mapped();
        four.locale_question = Some(question());
        assert_eq!(state(&MapStep::new(four)), 4);
        // 5 duplicate header
        let mut five = all_mapped();
        five.duplicate_headers = Some(DuplicateHeaders::new("Address", &["Address_2"], 1));
        assert_eq!(state(&MapStep::new(five)), 5);
        // 6 copies-like
        let mut six = all_mapped();
        six.copies = Some(CopiesOffer {
            column: ColumnPick::new(3, "Qty"),
            min: 1,
            max: 3,
            rows: 142,
            labels: Some(284),
            choice: CopiesChoice::Undecided,
        });
        assert_eq!(state(&MapStep::new(six)), 6);
        // 7 secret
        let mut parts = row(2, "Pickup code", VarKind::Secret, false);
        parts = bound(parts, (4, "Code"), Confidence::Exact);
        let mut seven = all_mapped();
        seven.variables.push(VariableRow::new(parts));
        assert_eq!(state(&MapStep::new(seven)), 7);
        // 8 save
        let mut eight = MapStep::new(all_mapped());
        eight.open_save("Weekly orders");
        assert_eq!(state(&eight), 8);
        // 9 saved mapping changed
        let mut nine = MapStep::new(all_mapped());
        nine.show_diff(MappingId::issue(0), MappingDiff::new(vec![]));
        assert_eq!(state(&nine), 9);
        // 10 leading zeros and long values
        let ten = with_problem(ProblemKind::LeadingZeros, true, VarKind::Text);
        assert_eq!(state(&MapStep::new(ten)), 10);
        // 11 odd names: any state with hostile text is shown as text (its goldens carry the corpus).
        for built in BUILT {
            assert!((1..=11).contains(&built));
        }
        assert_eq!(BUILT.len(), 11);
        assert!(NOT_BUILT.is_empty());
        // The numbers of the ten states are 1 to 10, each once.
        let mut numbers: Vec<u8> = [
            MapState::AllMapped,
            MapState::RequiredMissing,
            MapState::WrongType,
            MapState::LocaleRequired,
            MapState::DuplicateHeader,
            MapState::CopiesLike,
            MapState::SecretColumn,
            MapState::SaveThisMapping,
            MapState::SavedMappingChanged,
            MapState::LeadingZerosAndLong,
        ]
        .iter()
        .map(|s| s.p21_state())
        .collect();
        numbers.sort_unstable();
        assert_eq!(numbers, (1..=10).collect::<Vec<u8>>());
    }

    #[test]
    fn next_blocks_until_every_problem_is_resolved() {
        let clean = MapStep::new(all_mapped());
        assert!(clean.can_continue());
        assert_eq!(clean.continue_blocker(), None);
        // Each blocking kind stops Next on its own; each resolved view lets it through.
        for (kind, required, var) in [
            (ProblemKind::RequiredUnmapped, true, VarKind::Text),
            (ProblemKind::IncompatibleType, true, VarKind::Date),
            (ProblemKind::LocaleRequired, false, VarKind::Date),
            (ProblemKind::QrNeedsText, true, VarKind::Qr),
            (ProblemKind::TwoColumns, true, VarKind::Text),
            (ProblemKind::IncompatibleType, false, VarKind::Date),
        ] {
            let step = MapStep::new(with_problem(kind, required, var));
            assert!(!step.can_continue(), "{kind:?} must stop Next");
            assert!(step.continue_blocker().is_some(), "{kind:?}");
            assert_eq!(step.progress().blocking, 1, "{kind:?}");
        }
        // An optional variable without a column does not stop Next; neither do the notes.
        for kind in [
            ProblemKind::RequiredUnmapped,
            ProblemKind::SharedColumn,
            ProblemKind::LeadingZeros,
            ProblemKind::LongValues,
            ProblemKind::DuplicateHeader,
        ] {
            let step = MapStep::new(with_problem(kind, false, VarKind::Text));
            assert!(step.can_continue(), "optional {kind:?} does not stop Next");
        }
        // A saved mapping still being decided stops Next; closing the panel lets it through.
        let mut step = MapStep::new(all_mapped());
        step.show_diff(MappingId::issue(2), MappingDiff::new(vec![]));
        assert!(!step.can_continue());
        assert_eq!(
            step.continue_blocker().map(|t| t.to_string()),
            Some("Decide about the saved mapping first".to_owned())
        );
        step.close_panel();
        assert!(step.can_continue());
        // An open locale question stops Next until it is answered.
        let mut asked = all_mapped();
        asked.locale_question = Some(question());
        let mut step = MapStep::new(asked);
        assert!(!step.can_continue());
        step.set_view(all_mapped());
        assert!(step.can_continue());
        // The words of the blocker name the variable.
        let step = MapStep::new(with_problem(
            ProblemKind::RequiredUnmapped,
            true,
            VarKind::Text,
        ));
        assert_eq!(
            step.continue_blocker().map(|t| t.to_string()),
            Some("Postcode needs a column".to_owned())
        );
        assert_eq!(
            step.headline_problem(),
            Some("1 required variable open".to_owned())
        );
        assert_eq!(step.summary_line(), "0 of 1 variable have a column");
    }

    #[test]
    fn confidence_has_no_fuzzy_level() {
        let words = [
            "fuzzy", "close", "guess", "similar", "likely", "maybe", "probabl", "approx",
        ];
        let mut labels = Vec::new();
        for level in Confidence::ALL {
            for text in [level.label(), level.reason(true), level.reason(false)] {
                let lower = text.to_ascii_lowercase();
                for word in words {
                    assert!(!lower.contains(word), "{level:?}: {text}");
                }
            }
            labels.push(level.label());
        }
        assert_eq!(
            labels,
            [
                "Exact",
                "Normalised",
                "Alias",
                "From saved mapping",
                "Chosen by you",
                "None"
            ]
        );
        // The fixed sentences of problems and fixes carry none of those words either.
        for kind in ProblemKind::ALL {
            for text in [kind.sentence(), kind.cause(), kind.fix_text()] {
                let lower = text.to_ascii_lowercase();
                for word in words {
                    assert!(!lower.contains(word), "{kind:?}: {text}");
                }
            }
            for fix in kind.fixes() {
                assert!(!fix.label().to_ascii_lowercase().contains("guess"));
            }
        }
    }

    #[test]
    fn locale_required_shows_both_readings_and_asks_once() {
        let q = question();
        assert!(q.dates);
        assert_eq!(q.readings.len(), 2);
        assert_eq!(q.readings[0].kind.label(), "Day first");
        assert_eq!(q.readings[1].kind.label(), "Month first");
        assert_eq!(q.readings[0].example, q.readings[1].example);
        assert_ne!(q.readings[0].meaning, q.readings[1].meaning);
        assert!(q.sentence().as_str().contains("We ask once"));
        assert!(q.sentence().as_str().contains("03/04/2026"));
        // Answering is one edit for the variable, with a concrete locale.
        assert_eq!(
            q.answer(1),
            Some(EditView::SetLocale {
                variable: 0,
                locale: Some(LocaleChoice::En)
            })
        );
        assert_eq!(q.answer(2), None);
        // Once answered the host no longer sends the question: the view without it is the whole
        // step again, and Next is open.
        let step = MapStep::new(all_mapped());
        assert!(step.view().locale_question.is_none());
        assert!(step.can_continue());
        // Numbers are asked the same way.
        let numbers = LocaleQuestion {
            dates: false,
            readings: vec![
                Reading::new(ReadingKind::DecimalPoint, LocaleChoice::En, "1,234", "1234"),
                Reading::new(
                    ReadingKind::DecimalComma,
                    LocaleChoice::PtBr,
                    "1,234",
                    "1.234",
                ),
            ],
            ..question()
        };
        assert!(
            numbers
                .sentence()
                .as_str()
                .starts_with("How are the numbers")
        );
    }

    #[test]
    fn auto_locale_only_on_request() {
        // `auto` is not a reading: it cannot be made into one, and the concrete list has none.
        assert!(!LocaleChoice::CONCRETE.contains(&LocaleChoice::Auto));
        let made = std::panic::catch_unwind(|| {
            Reading::new(ReadingKind::DayFirst, LocaleChoice::Auto, "1", "1")
        });
        assert!(made.is_err(), "auto cannot be a reading");
        // No answer to a question is `auto`; it is only the explicit request.
        let q = question();
        for i in 0..q.readings.len() {
            assert_ne!(
                q.answer(i),
                Some(EditView::SetLocale {
                    variable: 0,
                    locale: Some(LocaleChoice::Auto)
                })
            );
        }
        assert_eq!(
            q.request_auto(),
            EditView::SetLocale {
                variable: 0,
                locale: Some(LocaleChoice::Auto)
            }
        );
        // A row starts with no locale at all, never `auto`.
        let r = VariableRow::new(row(0, "Date", VarKind::Date, false));
        assert_eq!(r.locale, None);
    }

    #[test]
    fn default_is_refused_for_a_secret_variable() {
        let secret = VariableRow::new(row(3, "Pickup code", VarKind::Secret, false));
        assert_eq!(
            EditView::set_default(&secret, "1234"),
            Err(DefaultRefused::Secret)
        );
        // Even when the host hands a typed default for a secret row, the row drops it.
        let mut parts = row(3, "Pickup code", VarKind::Secret, false);
        parts.default_text = Some("typed-secret-value");
        let secret = VariableRow::new(parts);
        assert_eq!(secret.default_text, None);
        assert!(!format!("{secret:?}").contains("typed-secret-value"));
        // The other kinds take a text, with the limits.
        let text = VariableRow::new(row(0, "Name", VarKind::Text, true));
        assert_eq!(
            EditView::set_default(&text, "Same on every label"),
            Ok(EditView::SetDefault {
                variable: 0,
                text: Some("Same on every label".to_owned())
            })
        );
        assert_eq!(EditView::set_default(&text, ""), Err(DefaultRefused::Empty));
        assert_eq!(
            EditView::set_default(&text, &"x".repeat(MAX_DEFAULT_CHARS + 1)),
            Err(DefaultRefused::TooLong)
        );
        assert_eq!(
            EditView::set_default(&text, "a\u{7}b"),
            Err(DefaultRefused::Control)
        );
        assert_eq!(
            EditView::set_default(&text, "a\nb"),
            Err(DefaultRefused::Control)
        );
        let multi = VariableRow::new(row(1, "Note", VarKind::Multiline, false));
        assert!(EditView::set_default(&multi, "a\nb").is_ok());
        let qr = VariableRow::new(row(2, "Link", VarKind::Qr, false));
        assert_eq!(
            EditView::set_default(&qr, "x"),
            Err(DefaultRefused::NotFillable)
        );
        // The debug line of a typed default carries its length, never the text.
        let edit = EditView::set_default(&text, "private words").expect("ok");
        assert!(!format!("{edit:?}").contains("private"));
    }

    #[test]
    fn secret_samples_are_built_masked() {
        // The raw values are passed in and never come out.
        let mut parts = row(0, "Code", VarKind::Secret, false);
        parts.samples = SamplesIn::Values(&["canary-1", "canary-2"]);
        let r = VariableRow::new(parts);
        assert_eq!(r.samples().len(), 2);
        assert!(r.samples().iter().all(SampleCell::is_masked));
        assert!(!format!("{r:?}").contains("canary"));
        assert_eq!(r.samples()[0].text().as_str(), SECRET_MASK);
        // A column picked for a secret is masked too.
        let c = ColumnView::new(
            1,
            "Code",
            ColumnKind::Text,
            SamplesIn::Values(&["canary-3"]),
            true,
        );
        assert!(c.samples().iter().all(SampleCell::is_masked));
        assert!(!format!("{c:?}").contains("canary"));
        // A plain column keeps its values.
        let p = ColumnView::new(
            1,
            "Name",
            ColumnKind::Text,
            SamplesIn::Values(&["Jane", "Sam", "Al", "Extra"]),
            false,
        );
        assert_eq!(p.samples().len(), MAX_SAMPLES);
        assert!(p.samples().iter().all(|s| !s.is_masked()));
    }

    #[test]
    fn a_row_on_a_column_a_secret_reads_is_built_masked() {
        // The row is a plain text variable, but a secret variable reads the same column.
        let mut parts = row(0, "Code", VarKind::Text, false);
        parts.bound = Some((3, "Code"));
        parts.samples = SamplesIn::Values(&["canary-1", "canary-2"]);
        parts.column_hidden = true;
        let r = VariableRow::new(parts);
        assert!(!r.is_secret());
        assert_eq!(r.samples().len(), 2);
        assert!(r.samples().iter().all(SampleCell::is_masked));
        assert!(!format!("{r:?}").contains("canary"));
        // Without the flag the row keeps its values.
        let mut parts = row(0, "Code", VarKind::Text, false);
        parts.samples = SamplesIn::Values(&["plain"]);
        assert!(!VariableRow::new(parts).samples()[0].is_masked());
        // A locale question about a hidden column has no example to show.
        let mut q = question();
        for r in &mut q.readings {
            r.example = display_text("", 1);
        }
        assert!(q.sentence().as_str().contains("secret variable"));
        assert!(!q.sentence().as_str().contains("has values like"));
    }

    #[test]
    fn diff_is_bounded_and_counts_the_rest() {
        let lines: Vec<DiffLine> = (0..120)
            .map(|n| {
                let name = format!("Variable {n}");
                match n % 3 {
                    0 => DiffLine::new(&name, Some("A"), Some("B")),
                    1 => DiffLine::new(&name, Some("A"), None),
                    _ => DiffLine::new(&name, None, Some("B")),
                }
                .expect("a line")
            })
            .collect();
        let diff = MappingDiff::new(lines);
        assert_eq!(diff.shown().len(), MAX_DIFF_SHOWN);
        assert_eq!(diff.total(), 120);
        assert_eq!(diff.more(), 70);
        assert_eq!(diff.more_sentence(), Some("and 70 more".to_owned()));
        assert_eq!((diff.changed(), diff.added(), diff.removed()), (40, 40, 40));
        // No lines, no "more"; an identical pair is no line at all.
        let none = MappingDiff::new(vec![]);
        assert_eq!(
            (none.total(), none.more(), none.more_sentence()),
            (0, 0, None)
        );
        assert!(DiffLine::new("V", Some("A"), Some("A")).is_none());
        assert!(DiffLine::new("V", None, None).is_none());
        // Exactly at the cap: nothing is left over.
        let exact: Vec<DiffLine> = (0..MAX_DIFF_SHOWN)
            .filter_map(|n| DiffLine::new(&format!("V{n}"), Some("A"), Some("B")))
            .collect();
        assert_eq!(MappingDiff::new(exact).more(), 0);
    }

    #[test]
    fn save_names_are_checked() {
        assert_eq!(validate_save_name("  "), Err(NameRefused::Empty));
        assert_eq!(validate_save_name("Weekly orders"), Ok(()));
        assert_eq!(
            validate_save_name(&"n".repeat(MAX_SAVE_NAME_CHARS + 1)),
            Err(NameRefused::TooLong)
        );
        assert_eq!(validate_save_name("a\u{0}b"), Err(NameRefused::Control));
        // Markup is allowed in a name: it is only ever shown as text.
        assert_eq!(validate_save_name("<b>x</b>"), Ok(()));
        let mut step = MapStep::new(all_mapped());
        step.open_save("Weekly orders");
        step.set_save_notice(Some(SaveNotice::Exists(display_text("Weekly orders", 80))));
        assert!(
            matches!(step.panel(), Panel::Save(f) if matches!(f.notice, Some(SaveNotice::Exists(_))))
        );
        step.set_save_name("Other");
        assert!(matches!(step.panel(), Panel::Save(f) if f.notice.is_none() && f.name == "Other"));
    }

    #[test]
    fn every_problem_has_a_sentence_a_cause_and_a_fix() {
        for kind in ProblemKind::ALL {
            for text in [kind.sentence(), kind.cause(), kind.fix_text()] {
                assert!(!text.is_empty(), "{kind:?}");
                assert!(!text.contains(['<', '>', '{', '&']), "{kind:?}");
                // Plain words: no codes.
                assert!(!text.contains("E-"), "{kind:?}");
            }
        }
        for fix in [
            FixKind::AnotherColumn,
            FixKind::LeaveEmpty,
            FixKind::SameText,
            FixKind::ColumnLocale,
            FixKind::TreatAsText,
            FixKind::UseAsCopies,
            FixKind::IgnoreColumn,
        ] {
            assert!(!fix.label().is_empty());
        }
        // The row's fix column says "Nothing to fix" with no problem.
        let fine = VariableRow::new(row(0, "Name", VarKind::Text, true));
        assert_eq!(fine.fix_summary(), "Nothing to fix");
    }

    #[test]
    fn the_views_clean_every_text_from_outside() {
        for &text in XSS_CORPUS {
            let mut parts = row(0, text, VarKind::Text, true);
            parts.bound = Some((1, text));
            let one = [text];
            parts.samples = SamplesIn::Values(&one);
            parts.default_text = Some(text);
            let r = VariableRow::new(parts);
            for shown in [
                r.name.as_str(),
                r.bound.as_ref().map_or("", |b| b.name.as_str()),
            ] {
                assert!(shown.chars().count() <= MAX_NAME_CHARS);
                assert!(!shown.chars().any(char::is_control));
            }
            assert!(r.samples()[0].text().chars() <= MAX_SAMPLE_CHARS);
            let line = DiffLine::new(text, Some(text), None).expect("a line");
            assert!(line.variable.chars() <= MAX_NAME_CHARS);
            let note = DuplicateHeaders::new(text, &[text, text], 2);
            assert!(!note.sentence().as_str().chars().any(char::is_control));
        }
        let unreadable = MappingSummary::unreadable(MappingId::issue(4));
        assert_eq!(unreadable.status, MappingStatus::Unreadable);
        assert_eq!(unreadable.name.as_str(), MappingSummary::UNREADABLE);
    }
}
