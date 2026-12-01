//! The exposure gate: the one place of the host that reads what a column of the held table says.
//!
//! A person's file is data, and a template may read a column of it as a **secret**. Everything the
//! host can tell the screens about a column (its cells, samples, the length of its values, whether
//! they have leading zeros, which type they look like, how a date in it is written, the totals of
//! a copies column, the text of its header) is derived from the same cells. This module is the
//! only code allowed to read any of that. It takes the committed mapping and answers, for every
//! column a secret variable reads, with a masked or a neutral result:
//!
//! | Question | A column a secret variable reads |
//! |---|---|
//! | its cells, in a page of rows | the mask |
//! | its samples | `Hidden`: how many, never a value |
//! | its kind, in a picker | text (and text for every column in the picker of a secret variable) |
//! | leading zeros, values longer than a box | none |
//! | how dates or numbers in it are written | always asked, never from an example |
//! | totals of a copies column | none; a refusal that does not depend on the values |
//! | whether a typed variable fits it | not checked: it is bound as text |
//! | its header text | its position ("Column 4"), also in the saved signature |
//!
//! A secret variable is one of the kind `Secret`, or of a kind this build does not know (the kind
//! enum can grow: an unknown kind fails closed, as a secret). The set of such columns is **not
//! kept anywhere**: [`secret_columns`] computes it from the committed mapping each time it is
//! asked, so there is no copy that can fall behind a change (a structural rule of the map step).
//!
//! **The preview.** The records a plan is made from, the report of the data layer, the rows a
//! plan holds and the engine's `ready_records()` are read here too: [`map_for_plan`] makes the records
//! (the engine's `map`), [`PlanRows`] holds them and answers a page of rows or the detail of one. A
//! variable that is secret, and any variable that reads a column a secret variable reads, comes back
//! masked with no value (the type of a masked text takes none); the copies column is refused when a
//! secret variable reads it, before any value is looked at; a file with no column names names them
//! `column_N`. The scan below fails when another file names the records, the report or `ready_records`.
//!
//! A scan test (`only_the_gate_reads_a_column`) fails when another file of this folder reads cells,
//! samples, flags, kinds, headers or the engine's typing of a column; planted cases show it works.
//! Before a secret variable is bound, a column is the person's own text and is shown as such (the
//! rows of step 1, the picker); what is masked is a column *while a secret variable reads it*.

use super::data::choice_of;
use reyin::batch::{
    BatchPlan, BatchSpec, IssueKind, RowIssue, RowQuantities, RowRange, TemplateRef,
};
use reyin::data::{
    Budget, ColumnBinding, ColumnMapping, ColumnRef, ColumnResolver, DataError, Format, HeaderMode,
    HeaderReason, InferOptions, InferredType, Limits, LocaleTag, MappedRecords, MappingEdit,
    MappingPreset, Overridden, Proposal, ProposeOptions, Record, RecordReport, Row, SAMPLE_MASK,
    SourceInfo, SourceKind, Table, TableBuilder, TableProfile, TemplateCandidate, TemplateMatch,
    TypeTarget, Typed, TypingOptions, ValidateOptions, apply_overrides, map, parse_cell, propose,
    rank_templates, type_column,
};
use reyin::templates::ResolvedLabel;
use reyin_editor_core::screens::TableHandle;
use reyin_editor_core::screens::batch::data_step::{
    DataNote, DataParts, DataSummary, DelimiterChoice, FIRST_ROWS, FormatChoice, HeaderChoice,
    HeaderWhy, NOTE_EXAMPLES, NoteKind, RowView, Unsure,
};
use reyin_editor_core::screens::batch::map_step::{
    ColumnKind, LocaleChoice, MAX_SAMPLES, Reading, ReadingKind, SamplesIn, VarKind,
};
use reyin_editor_core::screens::batch::preview_step::{DRAWING_TEXT_CAP, DrawingReason, MASK};
use reyin_editor_core::screens::batch::preview_step::{
    IssueClass, MAX_ROW_TEXTS, PlanRow, RowFilterView, RowIssueView, RowState, RowText,
    class_of_data_code,
};
use reyin_editor_core::screens::pack::entry::wipe_texts;
use reyin_editor_core::screens::{DisplayText, display_text};
use reyin_model::ids::PrinterId;
use reyin_model::label::{
    Element, ElementCommon, Fill, HAlign, LabelDocument, RectElement, TextElement, TextFit, VAlign,
    VariableDecl, VariableKind,
};
use reyin_model::options::PrintOptions;
use reyin_model::units::Um;
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

/// The cells scanned to find two readings of a value (the first rows are enough).
const READING_SCAN: usize = 2000;
/// The most labels a copies column may add up to before it is not offered.
const COPIES_CELL_MAX: u64 = 100_000;

// ---- the table ----------------------------------------------------------------------------------------

/// Why the entry form's fields made no table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EnteredError {
    /// A field has the shape of a private key.
    PrivateKey,
    /// The engine's limits refuse a value.
    Refused,
}

/// The table of the job. Its field is private to this module, so no other file of the host can
/// reach a cell, a header, a diagnostic or a profile of it: it can hold the table, pass it on and
/// ask the gate. (The scan test below stays as a second net for the engine's own entry points.)
#[derive(Clone)]
pub(super) struct Guarded(Arc<Table>, bool);

/// Whether `c` is a character a typed value may not carry: the strict shared predicate of
/// `reyin-data`, which the data policy for a file agrees with. A multi-line field allows the line
/// feed at its call site.
pub(super) use reyin::data::is_hidden_char;

/// Overwrite the text of every header and cell of a table built from the entry form.
fn wipe_table(table: &mut Table) {
    wipe_texts(
        table.headers.iter_mut().chain(
            table
                .rows
                .iter_mut()
                .flat_map(|r| r.cells.iter_mut().map(|c| &mut c.text)),
        ),
    );
}

impl Guarded {
    /// Take a table the reader made.
    #[must_use]
    pub(super) fn new(table: Table) -> Self {
        Self(Arc::new(table), false)
    }

    /// Overwrite the text of a table built from the entry form, when no other holder shares it (a
    /// shared one is wiped by its last holder). A table of a file is public data of the person's
    /// own and is left as it is. `Drop` calls exactly this; the test reads the buffer after it.
    fn wipe_if_entered_and_last(&mut self) {
        if self.1
            && let Some(table) = Arc::get_mut(&mut self.0)
        {
            wipe_table(table);
        }
    }

    /// The number of columns.
    #[must_use]
    pub(super) fn width(&self) -> usize {
        self.0.width()
    }

    /// Whether the file's first row was read as the names, as it was decided.
    #[must_use]
    pub(super) fn header_mode(&self) -> HeaderMode {
        self.0.header_decision.value
    }

    /// The engine's proposals of a mapping (it reads the headers and the types of the columns; the
    /// answer holds names, keys and reasons).
    ///
    /// # Errors
    /// The engine's error.
    pub(super) fn propose(
        &self,
        decls: &[VariableDecl],
        presets: &[MappingPreset],
        options: &ProposeOptions,
    ) -> Result<Vec<Proposal>, DataError> {
        propose(&self.0, decls, presets, options)
    }

    /// The headers of the table for a saved matching, kept in the host: names only, never
    /// a cell. Empty when the file has no header row. **Not for the page**: an unconfirmed header
    /// row may be the first row of data; the page gets [`Self::confirmed_column_names`].
    #[must_use]
    pub(super) fn column_names(&self) -> Vec<String> {
        if self.0.header_decision.value == HeaderMode::Absent {
            return Vec::new();
        }
        self.0.headers.clone()
    }

    /// The headers a column picker may show the page: only when the header row is settled (see
    /// [`Self::header_confirmed`]). Otherwise empty: the first row may be data.
    #[must_use]
    pub(super) fn confirmed_column_names(&self) -> Vec<String> {
        if self.header_confirmed() {
            self.0.headers.clone()
        } else {
            Vec::new()
        }
    }

    /// The first row was taken as the header row but the person has not confirmed it, so it may be
    /// data: no text of it is shown.
    #[must_use]
    pub(super) fn first_row_unconfirmed(&self) -> bool {
        self.0.header_decision.value == HeaderMode::Present
            && self.0.header_decision.needs_confirmation
    }

    /// Whether the person settled the header row (the decision needs no confirmation) and the file
    /// has one. A saved matching keeps headers only then.
    #[must_use]
    pub(super) fn header_confirmed(&self) -> bool {
        self.0.header_decision.value == HeaderMode::Present
            && !self.0.header_decision.needs_confirmation
            && !self.0.headers.is_empty()
    }

    /// The number of data rows (a count, never a value).
    #[must_use]
    pub(super) fn row_count(&self) -> usize {
        self.0.rows.len()
    }

    /// The engine's ranking of label packs against the table. The answer holds ids,
    /// scores and member titles' ids: no cell.
    ///
    /// # Errors
    /// The engine's error.
    pub(super) fn rank_packs(
        &self,
        packs: &[reyin::data::pack::LabelPack],
        candidates: &[reyin::data::pack::PackCandidate],
        options: &ProposeOptions,
        budget: &Budget,
    ) -> Result<Vec<reyin::data::pack::PackMatch>, reyin::data::pack::PackError> {
        reyin::data::pack::rank_packs(&self.0, packs, candidates, &[], options, budget)
    }

    /// The columns a pack's own bindings name that this file does not have: `(member id, variable
    /// key)` pairs. Only names are compared; no cell is read.
    #[must_use]
    pub(super) fn pack_missing_columns(
        &self,
        pack: &reyin::data::pack::LabelPack,
    ) -> Vec<(String, String)> {
        let mut missing = Vec::new();
        for member in &pack.members {
            for binding in &member.columns {
                let b = &binding.binding;
                let found = match &b.column {
                    ColumnRef::ByHeader(name) => {
                        self.0.headers.iter().any(|h| h == name)
                            || b.aliases
                                .iter()
                                .any(|a| self.0.headers.iter().any(|h| h == a))
                    }
                    ColumnRef::Index(i) => *i < self.0.width(),
                    _ => true,
                };
                if !found {
                    missing.push((member.id.clone(), b.key.clone()));
                }
            }
        }
        missing
    }

    /// A table of one entered row, built **here, from the fields of the entry form**: the
    /// host never takes a table a caller made for a typed plan. It has no provenance (no file, no
    /// hash), which is what the engine reads as "typed in the editor". Each value is trimmed at its
    /// ends and nothing else is changed. A field with the shape of a private key (LP-844) makes no
    /// table at all, so the text is never held here.
    ///
    /// # Errors
    /// [`EnteredError::PrivateKey`] for a field that looks like a private key;
    /// [`EnteredError::Refused`] when the engine's limits refuse a value.
    pub(super) fn from_entered(
        form: &reyin_editor_core::screens::pack::entry::EntryForm,
    ) -> Result<Self, EnteredError> {
        use reyin_editor_core::screens::pack::entry::{EntryField, EntryFieldFlag};
        let columns = form.columns_for_host();
        if EntryField::ALL.iter().any(|field| {
            super::pack::entry_flag(*field, columns[field.index()].1)
                == EntryFieldFlag::PrivateKeyShape
        }) {
            return Err(EnteredError::PrivateKey);
        }
        // The strict data policy, the same as for a file value: no control, bidirectional or
        // invisible character (a line feed only in the public key), and no field past its length.
        if EntryField::ALL.iter().any(|field| {
            let value = columns[field.index()].1;
            value.chars().count() > field.max_chars()
                || value
                    .chars()
                    .any(|c| is_hidden_char(c) && !(c == '\n' && field.multiline()))
        }) {
            return Err(EnteredError::Refused);
        }
        let table = Table::from_entered(
            columns.iter().map(|(header, _)| *header),
            [columns.iter().map(|(_, value)| value.trim())],
        )
        .map_err(|_| EnteredError::Refused)?;
        let mut guarded = Self::new(table);
        guarded.1 = true;
        Ok(guarded)
    }

    /// The table, for the pack planner inside the engine. A pack plan masks what a Secret variable
    /// reads itself, and a plan that holds a secret value is refused before it is shown or sent.
    #[must_use]
    pub(super) fn table_for_pack_plan(&self) -> Table {
        (*self.0).clone()
    }

    /// The engine's ranking of templates against the table.
    ///
    /// # Errors
    /// The engine's error.
    pub(super) fn rank(
        &self,
        candidates: &[TemplateCandidate],
        presets: &[MappingPreset],
        options: &ProposeOptions,
    ) -> Result<Vec<TemplateMatch>, DataError> {
        rank_templates(&self.0, candidates, presets, options)
    }
}

impl Drop for Guarded {
    fn drop(&mut self) {
        self.wipe_if_entered_and_last();
    }
}

/// The profile of the table (it holds samples and the kinds the engine inferred). Its field is
/// private to this module, like the table's.
#[derive(Clone)]
pub(super) struct Profile(Arc<TableProfile>);

// ---- the kind of a variable ------------------------------------------------------------------------

/// The kind of a variable as the screens know it. A kind this build does not know is a secret
/// (masked, no typed default) until it is handled: failing closed.
#[must_use]
pub(super) fn var_kind(kind: &VariableKind) -> VarKind {
    match kind {
        VariableKind::Text { .. } => VarKind::Text,
        VariableKind::Multiline { .. } => VarKind::Multiline,
        VariableKind::Number { .. } => VarKind::Number,
        VariableKind::Date { .. } => VarKind::Date,
        VariableKind::Counter { .. } => VarKind::Counter,
        VariableKind::Choice { .. } => VarKind::Choice,
        VariableKind::Boolean => VarKind::Boolean,
        VariableKind::Image => VarKind::Image,
        VariableKind::Secret { .. } => VarKind::Secret,
        VariableKind::Qr => VarKind::Qr,
        _ => VarKind::Secret,
    }
}

// ---- what the engine proposes and checks (the typing reads the cells) ----------------------------

/// The profile of a table, with samples. It is kept in the handle and read only through the gate.
///
/// # Errors
/// The engine's error (a limit, a timeout, a cancel).
pub(super) fn profile_of(table: &Guarded, budget: Budget) -> Result<Profile, DataError> {
    let mut infer = InferOptions::default();
    infer.include_samples = true;
    infer.budget = budget;
    table.0.profile(&infer).map(|p| Profile(Arc::new(p)))
}

/// Apply `edits` over `base`: the engine checks that a bound column fits its variable by reading
/// the column's cells, so the call is the gate's.
///
/// # Errors
/// The engine's error; `Incompatible` when a column does not fit its variable.
pub(super) fn apply(
    table: &Guarded,
    base: &ColumnMapping,
    edits: &[MappingEdit],
    decls: &[VariableDecl],
    budget: &Budget,
) -> Result<Overridden, DataError> {
    apply_overrides(&table.0, base, edits, decls, None, budget)
}

// ---- the table before any mapping: step 1's rows and the notes ----------------------------------

/// The number of rows.
#[must_use]
fn row_count(table: &Table) -> u64 {
    table.rows.len() as u64
}

/// The names of the columns as the file gave them (step 1, before any template is chosen). A file
/// read with "no column names" has none: its columns are named by position (`column_1`, ...), as
/// the picker and the mapping name them (BA-27).
#[must_use]
fn column_names(table: &Table) -> Vec<String> {
    if table.headers.is_empty() {
        return (1..=table.width()).map(|n| format!("column_{n}")).collect();
    }
    table.headers.clone()
}

/// How many header names the file gave (one means the separator may be wrong).
#[must_use]
fn header_count(table: &Table) -> usize {
    table.headers.len()
}

/// The first rows, as the file has them (no mapping exists yet: nothing is secret).
#[must_use]
fn first_rows(table: &Table, count: usize) -> Vec<RowView> {
    table
        .rows
        .iter()
        .take(count)
        .map(|r| row_view(r, &BTreeSet::new()))
        .collect()
}

/// A page of rows from `start`, at most `limit`: the cells of the columns in `secret` come back as
/// the mask. Returns the page and the total number of rows.
#[must_use]
pub(super) fn rows_page(
    table: &Guarded,
    start: usize,
    limit: usize,
    secret: &BTreeSet<usize>,
) -> (Vec<RowView>, usize) {
    let rows = &table.0.rows;
    let start = start.min(rows.len());
    let items = rows[start..]
        .iter()
        .take(limit)
        .map(|r| row_view(r, secret))
        .collect();
    (items, rows.len())
}

/// The rows with the wrong number of cells: how many, and the numbers of the first `keep`.
#[must_use]
fn ragged_rows(table: &Table, keep: usize) -> (u64, Vec<u64>) {
    let mut count = 0u64;
    let mut first = Vec::new();
    for row in &table.rows {
        if row.issues.iter().any(|d| d.code == "E-ROW-RAGGED") {
            count += 1;
            if first.len() < keep {
                first.push(row.origin.row_no());
            }
        }
    }
    (count, first)
}

fn row_view(row: &Row, secret: &BTreeSet<usize>) -> RowView {
    let cells: Vec<&str> = row
        .cells
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if secret.contains(&i) {
                SAMPLE_MASK
            } else {
                c.text.as_str()
            }
        })
        .collect();
    RowView::new(row.origin.row_no(), row.origin.line, &cells)
}

fn header_choice(mode: HeaderMode) -> HeaderChoice {
    match mode {
        HeaderMode::Absent => HeaderChoice::Absent,
        // `Auto` is never a decision; anything else is the default.
        _ => HeaderChoice::Present,
    }
}

fn header_why(reason: HeaderReason) -> HeaderWhy {
    match reason {
        HeaderReason::Requested => HeaderWhy::Requested,
        HeaderReason::Heuristic => HeaderWhy::Detected,
        // The host passes no header hints, so the reader never reports `Hints`.
        HeaderReason::Hints => HeaderWhy::Detected,
        HeaderReason::NoRows => HeaderWhy::NoRows,
        _ => HeaderWhy::Default,
    }
}

/// The notes and the uncertainty of a table, from its diagnostics and its rows.
fn notes_of(
    table: &Table,
    explicit_delimiter: Option<DelimiterChoice>,
) -> (Vec<DataNote>, Option<Unsure>) {
    let mut notes = Vec::new();
    let mut unsure = None;
    // Rows with the wrong number of cells carry the issue on the row.
    let (ragged, ragged_rows) = ragged_rows(table, NOTE_EXAMPLES);
    if ragged > 0 {
        notes.push(DataNote {
            kind: NoteKind::RowsOffShape,
            count: ragged,
            rows: ragged_rows,
        });
    }
    let mut chars = 0u64;
    for d in &table.diagnostics {
        let count = d.count.max(1);
        match d.code.as_str() {
            "W-ENC-GUESSED" | "W-ENC-FALLBACK" => unsure = Some(Unsure::Encoding),
            "W-ROW-PADDED" => notes.push(DataNote {
                kind: NoteKind::RowsPadded,
                count,
                rows: Vec::new(),
            }),
            "W-ROW-EMPTY-DROPPED" => notes.push(DataNote {
                kind: NoteKind::BlankRowsDropped,
                count,
                rows: Vec::new(),
            }),
            "W-HEADER-DUP" => notes.push(DataNote {
                kind: NoteKind::DuplicateHeaders,
                count,
                rows: Vec::new(),
            }),
            "W-DELIM-OVERRIDE" => notes.push(DataNote {
                kind: NoteKind::SeparatorGuessed,
                count: 1,
                rows: Vec::new(),
            }),
            c if c.starts_with("W-CHAR-") => chars += count,
            // A separator line the reader dropped is housekeeping, not news.
            "W-SEP-LINE" => {}
            _ => notes.push(DataNote {
                kind: NoteKind::Other,
                count,
                rows: Vec::new(),
            }),
        }
    }
    if chars > 0 {
        notes.push(DataNote {
            kind: NoteKind::UnusualCharacters,
            count: chars,
            rows: Vec::new(),
        });
    }
    // Everything in one column of a delimited file: the separator may be wrong.
    let delimited = matches!(table.source.format, Format::Csv | Format::Tsv);
    if unsure.is_none()
        && delimited
        && explicit_delimiter.is_none()
        && header_count(table) == 1
        && row_count(table) > 0
    {
        unsure = Some(Unsure::Separator);
    }
    (notes, unsure)
}

/// The summary of a table: counts, names and the first rows, as the file has them (no mapping
/// exists yet, so no column is secret).
pub(super) fn summarize(
    handle: TableHandle,
    name: &str,
    guarded: &Guarded,
    explicit_delimiter: Option<DelimiterChoice>,
) -> DataSummary {
    let table = &*guarded.0;
    let (notes, unsure) = notes_of(table, explicit_delimiter);
    let decision = table.header_decision;
    DataSummary::from_parts(DataParts {
        table: handle,
        file_name: name,
        format: choice_of(table.source.format).unwrap_or(FormatChoice::Csv),
        encoding: table.source.encoding.as_ref().map(|e| e.0.as_str()),
        delimiter: explicit_delimiter,
        unsure,
        header: header_choice(decision.value),
        header_why: header_why(decision.reason),
        header_needs_confirmation: decision.needs_confirmation,
        rows: row_count(table),
        columns: column_names(table).iter().map(String::as_str).collect(),
        size_bytes: table.source.byte_len,
        notes,
        first_rows: first_rows(table, FIRST_ROWS),
    })
}

// ---- the committed mapping ----------------------------------------------------------------------

/// The column each declaration reads in `mapping`, by position of the declaration.
fn columns_of(
    resolver: &ColumnResolver,
    decls: &[VariableDecl],
    mapping: &ColumnMapping,
) -> Vec<Option<usize>> {
    decls
        .iter()
        .map(|d| {
            mapping
                .bindings
                .iter()
                .find(|b| b.key == d.key)
                .and_then(|b| resolver.resolve(b).ok())
                .map(|found| found.column)
        })
        .collect()
}

fn hidden_of(decls: &[VariableDecl], columns: &[Option<usize>]) -> BTreeSet<usize> {
    decls
        .iter()
        .zip(columns)
        .filter(|(d, _)| var_kind(&d.kind) == VarKind::Secret)
        .filter_map(|(_, c)| *c)
        .collect()
}

/// The columns a secret variable reads in `mapping`: the one definition of "secret column".
#[must_use]
pub(super) fn secret_columns(
    table: &Guarded,
    decls: &[VariableDecl],
    mapping: &ColumnMapping,
) -> BTreeSet<usize> {
    let resolver = ColumnResolver::new(&table.0);
    hidden_of(decls, &columns_of(&resolver, decls, mapping))
}

/// The columns renamed because the file had two with the same name, as the gate shows them.
#[derive(Default)]
pub(super) struct Duplicates {
    /// The columns that were renamed.
    pub(super) renamed: HashSet<usize>,
    /// The columns that kept the name the others were renamed from.
    pub(super) twins: HashSet<usize>,
    /// How many were renamed.
    pub(super) total: usize,
    /// The name they share, and the names they got, for the first group.
    pub(super) first: Option<(String, Vec<String>)>,
}

/// What a column shows of its samples.
pub(super) enum Shown<'a> {
    /// How many samples there are, and no value.
    Hidden(usize),
    /// The first samples.
    Values(Vec<&'a str>),
}

impl Shown<'_> {
    /// The samples as the view-model takes them.
    #[must_use]
    pub(super) fn as_samples(&self) -> SamplesIn<'_> {
        match self {
            Self::Hidden(count) => SamplesIn::Hidden(*count),
            Self::Values(values) => SamplesIn::Values(values),
        }
    }
}

/// Whether a column's values leave a question to ask the person (how are dates written?).
pub(super) enum LocaleFact {
    /// The engine reads the column one way only.
    NotNeeded,
    /// The person must say; these are the readings of the first value that has more than one
    /// (none for a column a secret variable reads: the question has no example).
    Ask(Vec<Reading>),
}

/// What the gate says about asking for a copies column.
pub(super) enum CopiesCheck {
    /// A secret variable reads the column: refused, whatever the values are.
    Secret,
    /// The values are not all small whole numbers.
    NotWholeNumbers,
    /// Usable as the number of copies per row.
    Usable,
}

/// The gate over one table, its profile and a committed mapping.
pub(super) struct Exposure<'a> {
    table: &'a Table,
    profile: &'a TableProfile,
    resolver: ColumnResolver,
    columns: Vec<Option<usize>>,
    hidden: BTreeSet<usize>,
    /// The columns named by position: the hidden ones and the renamed twin of a hidden one (the
    /// twin's name, `<header>_2`, holds the hidden header).
    positional: BTreeSet<usize>,
}

/// The pairs of columns the reader renamed because the file had two with the same name: the
/// renamed one and the one that kept the name.
fn duplicate_pairs(table: &Table) -> Vec<(usize, usize)> {
    if !table.diagnostics.iter().any(|d| d.code == "W-HEADER-DUP") {
        return Vec::new();
    }
    let headers = &table.headers;
    let mut pairs = Vec::new();
    for (i, header) in headers.iter().enumerate() {
        let Some((base, n)) = header.rsplit_once('_') else {
            continue;
        };
        if n.parse::<u64>().is_ok_and(|n| n >= 2)
            && let Some(twin) = headers[..i].iter().position(|h| h == base)
        {
            pairs.push((i, twin));
        }
    }
    pairs
}

impl<'a> Exposure<'a> {
    /// The gate for `mapping` (the committed one, or the one an edit has just computed).
    #[must_use]
    pub(super) fn new(
        table: &'a Guarded,
        profile: &'a Profile,
        decls: &[VariableDecl],
        mapping: &ColumnMapping,
    ) -> Self {
        let table: &'a Table = &table.0;
        let profile: &'a TableProfile = &profile.0;
        let resolver = ColumnResolver::new(table);
        let columns = columns_of(&resolver, decls, mapping);
        let hidden = hidden_of(decls, &columns);
        let mut positional = hidden.clone();
        for (renamed, twin) in duplicate_pairs(table) {
            if hidden.contains(&renamed) || hidden.contains(&twin) {
                positional.insert(renamed);
                positional.insert(twin);
            }
        }
        Self {
            table,
            profile,
            resolver,
            columns,
            hidden,
            positional,
        }
    }

    /// The column the declaration at `index` reads.
    #[must_use]
    pub(super) fn column_of(&self, index: usize) -> Option<usize> {
        self.columns.get(index).copied().flatten()
    }

    /// The column a binding resolves to in this table.
    #[must_use]
    pub(super) fn resolve(&self, binding: &ColumnBinding) -> Option<usize> {
        self.resolver.resolve(binding).ok().map(|r| r.column)
    }

    /// Whether a secret variable reads column `c`.
    #[must_use]
    pub(super) fn hidden(&self, c: usize) -> bool {
        self.hidden.contains(&c)
    }

    /// Whether column `c` is named by its position: a column a secret variable reads, or the
    /// renamed twin of one.
    #[must_use]
    pub(super) fn named_by_position(&self, c: usize) -> bool {
        self.positional.contains(&c)
    }

    /// Every column named by position (see [`Exposure::named_by_position`]): the screens rename
    /// the same set.
    #[must_use]
    pub(super) fn positional_columns(&self) -> &BTreeSet<usize> {
        &self.positional
    }

    /// The number of columns.
    #[must_use]
    pub(super) fn width(&self) -> usize {
        self.table.width()
    }

    /// The number of rows.
    #[must_use]
    pub(super) fn row_total(&self) -> u64 {
        self.table.rows.len() as u64
    }

    /// The name of column `c` on a screen: its header (`column_N` when it has none), and for a
    /// column a secret variable reads its position. A header can be the first row of a file that
    /// has none, that is, a value.
    #[must_use]
    pub(super) fn name(&self, c: usize) -> String {
        if self.named_by_position(c) {
            return format!("Column {}", c + 1);
        }
        match self.table.headers.get(c) {
            Some(h) if !h.is_empty() => h.clone(),
            _ => format!("column_{}", c + 1),
        }
    }

    /// Whether the name of column `c` contains `needle` (lower case). The filter of a picker uses
    /// the shown name, so a typed filter cannot find out a header that is not shown.
    #[must_use]
    pub(super) fn name_matches(&self, c: usize, needle: &str) -> bool {
        needle.is_empty() || self.name(c).to_lowercase().contains(needle)
    }

    /// The samples of column `c`: none for a column a secret variable reads, and none when
    /// `for_secret` (the picker of a secret variable: any column in it may be bound).
    #[must_use]
    pub(super) fn preview(&self, c: usize, for_secret: bool) -> Shown<'a> {
        let samples = self.profile.columns.get(c).map(|p| &p.samples);
        if for_secret || self.hidden(c) {
            return Shown::Hidden(samples.map_or(0, Vec::len));
        }
        Shown::Values(
            samples
                .map(|s| s.iter().take(MAX_SAMPLES).map(String::as_str).collect())
                .unwrap_or_default(),
        )
    }

    /// The kind of column `c` for a picker: text for a column a secret variable reads and for every
    /// column of the picker of a secret variable.
    #[must_use]
    pub(super) fn kind(&self, c: usize, for_secret: bool) -> ColumnKind {
        if for_secret || self.hidden(c) {
            return ColumnKind::Text;
        }
        self.profile
            .columns
            .get(c)
            .map_or(ColumnKind::Text, |p| column_kind(p.inferred))
    }

    /// Whether the values of column `c` have leading zeros (a number would lose them).
    #[must_use]
    pub(super) fn zeros_at_risk(&self, c: usize) -> bool {
        !self.hidden(c)
            && self
                .profile
                .columns
                .get(c)
                .is_some_and(|p| p.flags.leading_zero > 0)
    }

    /// How many values of column `c` are longer than `limit` characters.
    #[must_use]
    pub(super) fn long_values(&self, c: usize, limit: usize) -> usize {
        if self.hidden(c) {
            return 0;
        }
        self.table
            .rows
            .iter()
            .filter(|r| {
                r.cells
                    .get(c)
                    .is_some_and(|cell| cell.text.chars().count() > limit)
            })
            .count()
    }

    /// Whether the person must say how column `c` is written (dates or numbers), with the readings
    /// of its first ambiguous value. For a column a secret variable reads the answer does not
    /// depend on the values: the question is always asked, without an example.
    ///
    /// # Errors
    /// The engine's error from typing the column.
    pub(super) fn locale(
        &self,
        c: usize,
        target: TypeTarget,
        budget: &Budget,
    ) -> Result<LocaleFact, DataError> {
        if self.hidden(c) {
            return Ok(LocaleFact::Ask(Vec::new()));
        }
        let mut options = TypingOptions::default();
        options.max_issues = 0;
        options.budget = budget.clone();
        let typed = type_column(self.table, c, target, &options)?;
        if typed.locale_required.is_none() {
            return Ok(LocaleFact::NotNeeded);
        }
        Ok(LocaleFact::Ask(readings_of(self.table, c, target)))
    }

    /// Whether column `c` may be offered or taken as the number of copies per row. The secret
    /// check comes first, so a refusal never depends on the values.
    #[must_use]
    pub(super) fn copies_check(&self, c: usize) -> CopiesCheck {
        if self.hidden(c) {
            CopiesCheck::Secret
        } else if copies_stats(self.table, c).is_some() {
            CopiesCheck::Usable
        } else {
            CopiesCheck::NotWholeNumbers
        }
    }

    /// The smallest, largest and total of a column of whole numbers; none for a column a secret
    /// variable reads.
    #[must_use]
    pub(super) fn copies_totals(&self, c: usize) -> Option<(u64, u64, u64)> {
        if self.hidden(c) {
            None
        } else {
            copies_stats(self.table, c)
        }
    }

    /// The columns of a file with two columns of one name, as the screens may show them. A column
    /// a secret variable reads, or the twin of one, is left out.
    #[must_use]
    pub(super) fn duplicates(&self) -> Duplicates {
        let mut found = Duplicates::default();
        let headers = &self.table.headers;
        for (i, twin) in duplicate_pairs(self.table) {
            if self.positional.contains(&i) || self.positional.contains(&twin) {
                continue;
            }
            let (base, _) = headers[i].rsplit_once('_').unwrap_or((&headers[i], ""));
            found.renamed.insert(i);
            found.twins.insert(twin);
            found.total += 1;
            match &mut found.first {
                None => found.first = Some((base.to_owned(), vec![headers[i].clone()])),
                Some((first, names)) if first == base => names.push(headers[i].clone()),
                Some(_) => {}
            }
        }
        found
    }

    /// The headers a saved mapping records as the file's signature: a column a secret variable
    /// reads is named by its position, so that neither a header nor, in a file with no header
    /// row, the first value of the column is written to disk.
    #[must_use]
    pub(super) fn signature_headers(&self) -> Vec<String> {
        if self.table.headers.is_empty() {
            return Vec::new();
        }
        (0..self.table.headers.len())
            .map(|c| {
                if self.named_by_position(c) {
                    self.name(c)
                } else {
                    self.table.headers[c].clone()
                }
            })
            .collect()
    }

    /// `names` without the header of a column named by position.
    #[must_use]
    pub(super) fn without_hidden_names(&self, names: &[String]) -> Vec<String> {
        names
            .iter()
            .filter(|n| {
                !self
                    .positional
                    .iter()
                    .any(|c| self.table.headers.get(*c).is_some_and(|h| h == *n))
            })
            .cloned()
            .collect()
    }
}

fn column_kind(inferred: InferredType) -> ColumnKind {
    match inferred {
        InferredType::Empty => ColumnKind::Empty,
        InferredType::Boolean => ColumnKind::Boolean,
        InferredType::Integer => ColumnKind::Whole,
        InferredType::Decimal => ColumnKind::Decimal,
        InferredType::Date => ColumnKind::Date,
        InferredType::DateTime => ColumnKind::DateTime,
        InferredType::Time => ColumnKind::Time,
        InferredType::Identifier => ColumnKind::Identifier,
        InferredType::Multiline => ColumnKind::Multiline,
        _ => ColumnKind::Text,
    }
}

pub(super) fn locale_tag(choice: LocaleChoice) -> LocaleTag {
    match choice {
        LocaleChoice::En => LocaleTag::En,
        LocaleChoice::PtBr => LocaleTag::PtBr,
        LocaleChoice::De => LocaleTag::De,
        LocaleChoice::Fr => LocaleTag::Fr,
        LocaleChoice::Es => LocaleTag::Es,
        LocaleChoice::Auto => LocaleTag::Auto,
    }
}

/// The whole numbers of a column, when every row has one: smallest, largest and their sum.
fn copies_stats(table: &Table, column: usize) -> Option<(u64, u64, u64)> {
    let (mut min, mut max, mut sum) = (u64::MAX, 0u64, 0u64);
    if table.rows.is_empty() {
        return None;
    }
    for row in &table.rows {
        let text = row.cells.get(column)?.text.trim();
        if text.is_empty() || text.len() > 6 || !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: u64 = text.parse().ok()?;
        if n == 0 || n > COPIES_CELL_MAX {
            return None;
        }
        min = min.min(n);
        max = max.max(n);
        sum = sum.saturating_add(n);
    }
    Some((min, max, sum))
}

/// The words of a date in the form `3 April 2026`; anything else as it is.
fn date_words(iso: &str) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let day = iso.split('T').next().unwrap_or(iso);
    let mut parts = day.split('-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(y), Some(m), Some(d)) => match (m.parse::<usize>(), d.parse::<u32>()) {
            (Ok(m), Ok(d)) if (1..=12).contains(&m) => format!("{d} {} {y}", MONTHS[m - 1]),
            _ => iso.to_owned(),
        },
        _ => iso.to_owned(),
    }
}

fn typed_words(value: &Typed, dates: bool) -> String {
    match value {
        Typed::Integer(n) => n.to_string(),
        Typed::Decimal { canonical, .. } => canonical.clone(),
        Typed::Date(s) | Typed::DateTime(s) if dates => date_words(s),
        Typed::Date(s) | Typed::DateTime(s) | Typed::Time(s) => s.clone(),
        Typed::Boolean(b) => b.to_string(),
        _ => String::new(),
    }
}

/// The readings of the values of `column`: one per distinct meaning of the first value that has
/// more than one, so the person sees what each choice would do.
fn readings_of(table: &Table, column: usize, target: TypeTarget) -> Vec<Reading> {
    let dates = matches!(target, TypeTarget::Date | TypeTarget::DateTime);
    let kind_of = |locale: LocaleChoice| match (dates, locale) {
        (true, LocaleChoice::En) => ReadingKind::MonthFirst,
        (true, _) => ReadingKind::DayFirst,
        (false, LocaleChoice::En) => ReadingKind::DecimalPoint,
        (false, _) => ReadingKind::DecimalComma,
    };
    let mut fallback: Option<Vec<Reading>> = None;
    let mut seen_text: HashSet<&str> = HashSet::new();
    for row in table.rows.iter().take(READING_SCAN) {
        let Some(cell) = row.cells.get(column).filter(|c| !c.text.is_empty()) else {
            continue;
        };
        if !seen_text.insert(cell.text.as_str()) {
            continue;
        }
        let mut groups: Vec<(String, LocaleChoice)> = Vec::new();
        for choice in LocaleChoice::CONCRETE {
            let mut options = TypingOptions::default();
            options.locale = Some(locale_tag(choice));
            if let Ok(parsed) = parse_cell(&cell.text, SourceKind::Text, target, &options) {
                let words = typed_words(&parsed.value, dates);
                if !groups.iter().any(|(w, _)| *w == words) {
                    groups.push((words, choice));
                }
            }
        }
        let readings: Vec<Reading> = groups
            .iter()
            .map(|(words, choice)| Reading::new(kind_of(*choice), *choice, &cell.text, words))
            .collect();
        if readings.len() >= 2 {
            return readings;
        }
        if fallback.is_none() && !readings.is_empty() {
            fallback = Some(readings);
        }
    }
    fallback.unwrap_or_default()
}

// ---- the preview: what a plan is made from, and what its rows say ----------------------------------------

/// The most bytes of records the host holds for the rows of one plan. It is the engine's own cap on
/// the records of a batch (`MAX_RECORD_BYTES`, 64 MiB, measured a different way). The bytes are
/// those of the whole file's records, whatever the range, because the data layer converts every
/// row; a plan above it is refused (`plan_too_large`), never paged lazily from a partial copy. The
/// check that decides is the one on the records, measured after `map`. A first check adds up the
/// text of all the cells (mapped or not) before anything is converted; with the reader's own limit
/// on a file's decoded text it can only fire for a cap smaller than that limit (it is a guard, and
/// a test lowers the cap), and the sum is not a lower bound of the records'.
pub(super) const HELD_RECORDS_MAX_BYTES: usize = 64 * 1024 * 1024;

/// The ceiling of a row's own number of copies (`RowQuantities::new` takes `1..=1000`).
const QUANTITY_CEILING: u32 = 1000;

/// What a plan is made from: a snapshot of the committed mapping, owned so a blocking thread can
/// take it.
pub(super) struct PlanInput {
    /// The held table.
    pub(super) table: Guarded,
    /// The template's variables.
    pub(super) decls: Arc<Vec<VariableDecl>>,
    /// The committed mapping.
    pub(super) mapping: ColumnMapping,
    /// The headers the person marked "not needed".
    pub(super) ignore: Vec<String>,
    /// The typed texts that fill a variable with no column, by variable position.
    pub(super) defaults: std::collections::BTreeMap<usize, String>,
    /// The column chosen as the number of copies per row.
    pub(super) copies_column: Option<usize>,
    /// The first and last row to print, by row number.
    pub(super) range: Option<(u32, Option<u32>)>,
    /// Time and cancel.
    pub(super) budget: Budget,
    /// The most bytes of records the host holds ([`HELD_RECORDS_MAX_BYTES`]; a test makes it small).
    pub(super) cap: usize,
}

/// Why the data layer could not make the records of a plan.
pub(super) enum PlanFault {
    /// The engine's error (a limit, a timeout, a cancel).
    Data(DataError),
    /// The records are more than the host holds.
    TooLarge,
    /// A typed text does not fit its variable.
    DefaultUnfit,
    /// A secret variable reads the column chosen for copies.
    CopiesSecret,
}

/// How a typed text becomes the default of a variable: `None` when it does not fit the variable's
/// kind (a number that is not one or is integral beyond `i64`, a date written two ways, a choice
/// not on the list, a text longer than the variable allows, an image).
///
/// The conversion is the data layer's own: the text is run through `map` as the only cell of a
/// one-cell table bound to the variable, so it is typed, bounded and refused exactly as a cell of a
/// column would be (`10.0` becomes the integer 10, `123456789012345678901` is refused, never
/// rounded). A copy of that code here could drift from it.
fn typed_default(decl: &VariableDecl, text: &str) -> Option<serde_json::Value> {
    // A secret never takes a typed text; an image names an asset; a counter is assigned.
    if matches!(
        var_kind(&decl.kind),
        VarKind::Secret | VarKind::Image | VarKind::Counter
    ) {
        return None;
    }
    let mut builder = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    builder.headers(["v"]).ok()?;
    builder.push_text_row(1, [text.to_owned()]).ok()?;
    let table = builder.finish();
    let mut one = decl.clone();
    one.required = false;
    one.default = None;
    // A comma is refused in a typed number: read with a point it would be a grouping (`1,234` is
    // 1234), and a person who meant 1.234 would get a factor of a thousand without a word.
    if matches!(var_kind(&decl.kind), VarKind::Number) && text.contains(',') {
        return None;
    }
    let mut binding = ColumnBinding::new(one.key.clone(), ColumnRef::ByHeader("v".to_owned()));
    // A typed number is written with a point (`1.5`, `10.0`): a column says how its numbers are
    // written, a text typed here has no column to say it. A date is not given a reading: one that
    // can be read two ways is refused, and an ISO date (`2026-04-03`) is always accepted.
    if matches!(var_kind(&decl.kind), VarKind::Number) {
        binding.locale = Some(LocaleTag::En);
    }
    let mapping = ColumnMapping::new(vec![binding]);
    let made = map(&table, &mapping, &[one], &ValidateOptions::default()).ok()?;
    if !made.skipped.is_empty() {
        return None;
    }
    made.records
        .first()
        .and_then(|record| record.get(&decl.key))
        .filter(|v| !v.is_null())
        .cloned()
}

/// The variables with the typed texts set as their defaults, for a variable with no column. A text
/// that does not fit its variable's kind is refused: it was not checked before the preview.
fn with_typed_defaults(
    decls: &[VariableDecl],
    columns: &[Option<usize>],
    defaults: &std::collections::BTreeMap<usize, String>,
) -> Result<Vec<VariableDecl>, PlanFault> {
    let mut out = decls.to_vec();
    for (i, text) in defaults {
        let Some(decl) = out.get_mut(*i) else {
            continue;
        };
        if columns.get(*i).copied().flatten().is_some() {
            // With a column, the column wins.
            continue;
        }
        if var_kind(&decl.kind) == VarKind::Secret {
            return Err(PlanFault::DefaultUnfit);
        }
        let value = typed_default(decl, text).ok_or(PlanFault::DefaultUnfit)?;
        decl.default = Some(value);
    }
    Ok(out)
}

/// The variables of the template document with the typed texts applied: the document the plan is
/// made for resolves with the same defaults the records were made with.
pub(super) fn template_variables(input: &PlanInput) -> Result<Vec<VariableDecl>, PlanFault> {
    let resolver = ColumnResolver::new(&input.table.0);
    let columns = columns_of(&resolver, &input.decls, &input.mapping);
    with_typed_defaults(&input.decls, &columns, &input.defaults)
}

/// A finding of one row, as the gate keeps it: a class, the variable it is about and the code.
#[derive(Clone)]
struct Found {
    class: IssueClass,
    key: Option<String>,
    code: Option<String>,
}

/// One row of the table, in order.
struct Slot {
    /// The position in the table's rows.
    at: usize,
    row_no: u64,
    line: u64,
    state: RowState,
    /// The position in the held records, for a row that was converted.
    record: Option<usize>,
    found: Vec<Found>,
}

/// What the data layer made for one plan: the records the engine plans from, and the rows the
/// screens page. Not `Debug`: it holds values.
pub(super) struct Mapped {
    records: MappedRecords,
    quantities: Option<RowQuantities>,
    rows: PlanRows,
}

/// What identifies the data and the mapping a plan was made from: the run step plans again under the
/// person's origin and compares these (not only the counts) before it starts. Hashes only, no value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Fingerprint {
    /// SHA-256 of the source file; none for a source with no file hash.
    pub(super) source_sha256: Option<String>,
    /// SHA-256 of the canonical column mapping.
    pub(super) mapping_sha256: String,
}

/// The rows of one plan, held by the host. Every value read from the table or from a record is read
/// here, and a value is returned only when its variable is not masked.
pub(super) struct PlanRows {
    table: Guarded,
    keys: Vec<String>,
    labels: Vec<String>,
    masked: Vec<bool>,
    columns: Vec<Option<usize>>,
    defaults: Vec<Option<serde_json::Value>>,
    slots: Vec<Slot>,
    records: Vec<Record>,
    fingerprint: Fingerprint,
    copies_column: Option<usize>,
    checked: bool,
    attention: Vec<u32>,
    invalid: Vec<u32>,
    skipped: Vec<u32>,
}

/// The counts of a plan's rows.
#[derive(Clone, Copy, Default)]
pub(super) struct RowCounts {
    pub(super) in_file: u64,
    pub(super) selected: u64,
    pub(super) ready: u64,
    pub(super) attention: u64,
    pub(super) invalid: u64,
    pub(super) skipped: u64,
}

fn approx_bytes(record: &Record) -> usize {
    record
        .iter()
        .map(|(k, v)| {
            k.len()
                + match v {
                    serde_json::Value::String(s) => s.len(),
                    _ => 16,
                }
        })
        .sum()
}

fn text_of_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Null => String::new(),
        _ => "(structured value)".to_owned(),
    }
}

fn class_of_kind(kind: &IssueKind) -> IssueClass {
    match kind {
        IssueKind::Data => IssueClass::Data,
        IssueKind::Template | IssueKind::Include | IssueKind::Group => IssueClass::Template,
        IssueKind::QrFit => IssueClass::QrFit,
        IssueKind::PrinterLimit => IssueClass::PrinterLimit,
        IssueKind::Control => IssueClass::Control,
        IssueKind::QuantityOverCeiling | IssueKind::Copies => IssueClass::Copies,
        IssueKind::TooLarge => IssueClass::TooLarge,
        IssueKind::Secret => IssueClass::Secret,
        IssueKind::KeyMaterial => IssueClass::KeyMaterial,
        _ => IssueClass::Unknown,
    }
}

/// The variable key the engine's fixed message names (`... (variable key)`), when there is one.
fn key_of_message(message: &str) -> Option<String> {
    let (_, rest) = message.rsplit_once("(variable ")?;
    let key = rest.strip_suffix(')')?;
    (!key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then(|| key.to_owned())
}

/// Make the records of a plan and the rows the screens page, from a snapshot of the committed
/// mapping. The gate's work: it reads the table's cells (`map`), the copies column and the report.
///
/// # Errors
/// [`PlanFault`].
pub(super) fn map_for_plan(input: &PlanInput) -> Result<Mapped, PlanFault> {
    let table = &input.table.0;
    let resolver = ColumnResolver::new(table);
    let columns = columns_of(&resolver, &input.decls, &input.mapping);
    let decls = with_typed_defaults(&input.decls, &columns, &input.defaults)?;
    let hidden = hidden_of(&decls, &columns);
    // The copies column: never one a secret variable reads, and the check comes before any value.
    let copies_column = match input.copies_column {
        Some(c) if hidden.contains(&c) => return Err(PlanFault::CopiesSecret),
        other => other,
    };
    // A first, cheap look before the data layer builds a record: the text of all the cells. The
    // reader already refuses a file above its own limit, so this guards a smaller cap; the check that
    // decides is the one on the records after `map`.
    let estimate: usize = table
        .rows
        .iter()
        .map(|r| r.cells.iter().map(|c| c.text.len()).sum::<usize>())
        .sum();
    if estimate > input.cap {
        return Err(PlanFault::TooLarge);
    }
    let mut options = ValidateOptions::default();
    options.ignore = input.ignore.clone();
    options.budget = input.budget.clone();
    let records = map(table, &input.mapping, &decls, &options).map_err(PlanFault::Data)?;
    let held: usize = records.records.iter().map(approx_bytes).sum();
    if held > input.cap {
        return Err(PlanFault::TooLarge);
    }
    let quantities = copies_column.map(|c| quantities_of(table, c)).transpose()?;
    let in_range = |n: u64| {
        input
            .range
            .is_none_or(|(a, b)| n >= u64::from(a) && b.is_none_or(|b| n <= u64::from(b)))
    };
    // What the report says about each row: warnings, and the errors of the rows not converted.
    let mut report_of: std::collections::HashMap<u64, &RecordReport> =
        std::collections::HashMap::new();
    for r in &records.report.records {
        report_of.insert(r.row_no, r);
    }
    let converted: std::collections::HashMap<u64, usize> = records
        .rows
        .iter()
        .enumerate()
        .map(|(i, o)| (o.row_no(), i))
        .collect();
    let mut slots = Vec::with_capacity(table.rows.len());
    for (at, row) in table.rows.iter().enumerate() {
        let row_no = row.origin.row_no();
        let found: Vec<Found> = report_of
            .get(&row_no)
            .map(|r| {
                r.issues
                    .iter()
                    .take(8)
                    .map(|i| Found {
                        class: class_of_data_code(&i.code),
                        key: i.key.clone(),
                        code: Some(i.code.clone()),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let record = converted.get(&row_no).copied();
        let state = if !in_range(row_no) {
            RowState::Skipped
        } else if record.is_none() {
            RowState::Invalid
        } else if found.is_empty() {
            RowState::Ok
        } else {
            RowState::Attention
        };
        slots.push(Slot {
            at,
            row_no,
            line: row.origin.line,
            state,
            record,
            found,
        });
    }
    // The default a variable with no column takes (a typed text as the data layer converted it, or the
    // template's own), shown as it will print; with a column, the column wins.
    let defaults_shown: Vec<Option<serde_json::Value>> = decls
        .iter()
        .enumerate()
        .map(|(i, d)| {
            d.default
                .clone()
                .filter(|v| !v.is_null() && columns[i].is_none())
        })
        .collect();
    let fingerprint = Fingerprint {
        source_sha256: (!records.source.sha256.is_empty()).then(|| records.source.sha256.clone()),
        mapping_sha256: records.mapping_sha256.clone(),
    };
    let mut rows = PlanRows {
        table: input.table.clone(),
        keys: decls.iter().map(|d| d.key.clone()).collect(),
        labels: decls.iter().map(|d| d.label.clone()).collect(),
        masked: decls
            .iter()
            .zip(&columns)
            .map(|(d, c)| {
                var_kind(&d.kind) == VarKind::Secret || c.is_some_and(|c| hidden.contains(&c))
            })
            .collect(),
        columns,
        defaults: defaults_shown,
        slots,
        records: records.records.clone(),
        fingerprint,
        copies_column,
        checked: false,
        attention: Vec::new(),
        invalid: Vec::new(),
        skipped: Vec::new(),
    };
    rows.reindex();
    Ok(Mapped {
        records,
        quantities,
        rows,
    })
}

/// A row's own number of copies from the copies column: a whole number, or 0 (the plan lists a row
/// whose quantity is 0 as invalid, and one above the ceiling as over it; neither is clamped).
fn quantities_of(table: &Table, column: usize) -> Result<RowQuantities, PlanFault> {
    let mut q = RowQuantities::new(QUANTITY_CEILING).map_err(|_| PlanFault::TooLarge)?;
    for row in &table.rows {
        let text = row.cells.get(column).map_or("", |c| c.text.trim());
        let n = if text.len() <= 18 && !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
        {
            text.parse::<u64>().unwrap_or(0)
        } else {
            0
        };
        let row_no = u32::try_from(row.origin.row_no()).map_err(|_| PlanFault::TooLarge)?;
        q.set(row_no, n).map_err(|_| PlanFault::TooLarge)?;
    }
    Ok(q)
}

/// What a spec is built with: the choices of the header of step 4.
pub(super) struct SpecParts {
    pub(super) template: LabelDocument,
    pub(super) printer: PrinterId,
    pub(super) copies: u32,
    pub(super) range: Option<(u32, Option<u32>)>,
    pub(super) title: String,
    pub(super) header_confirmed: bool,
}

impl Mapped {
    /// The spec the engine plans, and the rows the host keeps: the records move into the spec (the
    /// host's own copy is the one in the rows), untrusted values (the default), the typed-text
    /// template, the range and the copies of every row or of the row from its column.
    pub(super) fn into_spec(self, parts: SpecParts) -> (BatchSpec, PlanRows) {
        let options = PrintOptions {
            media_size: Some(parts.template.media.size),
            ..PrintOptions::default()
        };
        let mut spec = BatchSpec::new(
            TemplateRef::Document(Box::new(parts.template)),
            self.records,
            parts.printer,
        );
        spec.options = options;
        spec.copies = parts.copies;
        spec.range = parts.range.map(|(a, b)| RowRange::new(a, b));
        spec.title = parts.title;
        spec.header_confirmed = parts.header_confirmed;
        spec.quantities = self.quantities;
        (spec, self.rows)
    }

    /// Whether the data layer's own header decision still needs the person (the plan refuses it).
    pub(super) fn needs_header_confirmation(&self) -> bool {
        self.records.header_decision.needs_confirmation
    }
}

impl PlanRows {
    fn reindex(&mut self) {
        self.attention.clear();
        self.invalid.clear();
        self.skipped.clear();
        for (i, s) in self.slots.iter().enumerate() {
            let i = i as u32;
            match s.state {
                RowState::Attention => self.attention.push(i),
                RowState::Invalid => self.invalid.push(i),
                RowState::Skipped => self.skipped.push(i),
                _ => {}
            }
        }
    }

    /// Take what the engine's plan found: which rows it kept, and why it refused the others. A plan
    /// blocked by the printer gate did no row work: the rows keep what the data layer said and are
    /// marked not checked yet.
    pub(super) fn absorb_plan(&mut self, plan: &BatchPlan) {
        let preview = plan.preview();
        if !preview.blocking.is_empty() {
            self.checked = false;
            for s in &mut self.slots {
                if s.state == RowState::Ok {
                    s.state = RowState::Unchecked;
                }
            }
            self.reindex();
            return;
        }
        self.checked = true;
        let kept: std::collections::HashSet<u64> =
            plan.ready_records().map(|(n, _)| u64::from(n)).collect();
        let why: std::collections::HashMap<u64, &RowIssue> = preview
            .invalid_rows
            .iter()
            .map(|r| (u64::from(r.row_no), &r.issue))
            .collect();
        for s in &mut self.slots {
            let in_batch = matches!(s.state, RowState::Ok | RowState::Attention);
            if in_batch && !kept.contains(&s.row_no) {
                s.state = RowState::Invalid;
                s.found = vec![match why.get(&s.row_no) {
                    Some(issue) => Found {
                        class: class_of_kind(&issue.kind),
                        key: key_of_message(&issue.message),
                        code: None,
                    },
                    // Past the 1,000 the plan lists.
                    None => Found {
                        class: IssueClass::Unknown,
                        key: None,
                        code: None,
                    },
                }];
            }
        }
        self.reindex();
    }

    /// What the data and the mapping of this plan are (for the second plan of the run step).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn fingerprint(&self) -> &Fingerprint {
        &self.fingerprint
    }

    /// Change the data hash (tests: the file changed after the preview).
    #[cfg(test)]
    pub(super) fn tamper_with_the_fingerprint(&mut self) {
        self.fingerprint.source_sha256 = Some("0".repeat(64));
    }

    /// Whether the plan's row checks ran.
    pub(super) fn checked(&self) -> bool {
        self.checked
    }

    /// The counts, from the rows.
    pub(super) fn counts(&self) -> RowCounts {
        let mut c = RowCounts {
            in_file: self.slots.len() as u64,
            ..RowCounts::default()
        };
        for s in &self.slots {
            match s.state {
                RowState::Skipped => c.skipped += 1,
                RowState::Invalid => {
                    c.selected += 1;
                    c.invalid += 1;
                }
                RowState::Attention => {
                    c.selected += 1;
                    c.ready += 1;
                    c.attention += 1;
                }
                RowState::Ok | RowState::Unchecked => {
                    c.selected += 1;
                    c.ready += 1;
                }
            }
        }
        c
    }

    /// The first and last row number of the file.
    pub(super) fn row_bounds(&self) -> (u64, u64) {
        (
            self.slots.first().map_or(0, |s| s.row_no),
            self.slots.last().map_or(0, |s| s.row_no),
        )
    }

    /// The first problem all rows of the batch share, when every row of the batch has the same one.
    pub(super) fn same_problem(&self) -> Option<IssueClass> {
        let mut shared: Option<IssueClass> = None;
        for s in self.slots.iter().filter(|s| s.state != RowState::Skipped) {
            if s.state != RowState::Invalid {
                return None;
            }
            let class = s.found.first()?.class;
            match shared {
                None => shared = Some(class),
                Some(c) if c == class => {}
                Some(_) => return None,
            }
        }
        shared
    }

    /// The labels of the template's secret variables.
    pub(super) fn secret_labels(&self, decls: &[VariableDecl]) -> Vec<String> {
        decls
            .iter()
            .filter(|d| var_kind(&d.kind) == VarKind::Secret)
            .map(|d| d.label.clone())
            .collect()
    }

    /// The name of the copies column, when copies come from one.
    pub(super) fn copies_column_name(&self) -> Option<String> {
        let c = self.copies_column?;
        match self.table.0.headers.get(c) {
            Some(h) if !h.is_empty() => Some(h.clone()),
            _ => Some(format!("column_{}", c + 1)),
        }
    }

    fn slot_text(&self, slot: &Slot, i: usize) -> String {
        if let Some(r) = slot.record {
            if let Some(v) = self.records.get(r).and_then(|rec| rec.get(&self.keys[i])) {
                return text_of_value(v);
            }
        } else if let Some(c) = self.columns[i]
            && let Some(cell) = self.table.0.rows[slot.at].cells.get(c)
        {
            return cell.text.clone();
        }
        self.defaults[i]
            .as_ref()
            .map(text_of_value)
            .unwrap_or_default()
    }

    fn issues_of(&self, slot: &Slot) -> Vec<RowIssueView> {
        slot.found
            .iter()
            .map(|f| {
                let label = f
                    .key
                    .as_ref()
                    .and_then(|k| self.keys.iter().position(|x| x == k))
                    .map(|i| self.labels[i].as_str());
                RowIssueView::new(f.class, label, f.code.as_deref())
            })
            .collect()
    }

    fn title_of(&self, slot: &Slot) -> Option<DisplayText> {
        (0..self.keys.len())
            .filter(|i| !self.masked[*i])
            .map(|i| self.slot_text(slot, i))
            .find(|t| !t.trim().is_empty())
            .map(|t| display_text(&t, 80))
    }

    fn row_of(&self, slot: &Slot, detail: bool) -> PlanRow {
        let texts = if detail {
            (0..self.keys.len())
                .take(MAX_ROW_TEXTS)
                .map(|i| {
                    if self.masked[i] {
                        RowText::masked(&self.labels[i])
                    } else {
                        RowText::new(&self.labels[i], &self.slot_text(slot, i))
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let copies = self.copies_column.and_then(|c| {
            let cell = self.table.0.rows[slot.at].cells.get(c)?;
            cell.text.trim().parse::<u64>().ok()
        });
        PlanRow {
            row_no: slot.row_no,
            line: slot.line,
            state: slot.state,
            title: self.title_of(slot),
            texts,
            issues: self.issues_of(slot),
            copies,
        }
    }

    /// A page of the rows under `filter`, from the `from`-th row of it, at most `limit`, and how many
    /// rows the filter has.
    pub(super) fn page(
        &self,
        filter: RowFilterView,
        from: usize,
        limit: usize,
    ) -> (Vec<PlanRow>, u64) {
        let at = |slot: &Slot| self.row_of(slot, false);
        match filter {
            RowFilterView::All => (
                self.slots.iter().skip(from).take(limit).map(at).collect(),
                self.slots.len() as u64,
            ),
            other => {
                let list = match other {
                    RowFilterView::Attention => &self.attention,
                    RowFilterView::Invalid => &self.invalid,
                    _ => &self.skipped,
                };
                (
                    list.iter()
                        .skip(from)
                        .take(limit)
                        .map(|i| at(&self.slots[*i as usize]))
                        .collect(),
                    list.len() as u64,
                )
            }
        }
    }

    /// One row with the text of every variable.
    pub(super) fn detail(&self, row_no: u64) -> Option<PlanRow> {
        let at = self.slots.partition_point(|s| s.row_no < row_no);
        self.slots
            .get(at)
            .filter(|s| s.row_no == row_no)
            .map(|s| self.row_of(s, true))
    }

    /// The row numbers of the rows the engine kept, in order (the cross-check of the tests).
    #[cfg(test)]
    pub(super) fn ready_row_numbers(&self) -> Vec<u64> {
        self.slots
            .iter()
            .filter(|s| matches!(s.state, RowState::Ok | RowState::Attention))
            .map(|s| s.row_no)
            .collect()
    }
}

// ---- the drawing of one row ---------------------------------------------------------------------------

/// The label of one row, ready to be drawn: resolved from the plan's record with every masked
/// variable replaced by the mask text, every symbol that reads one replaced by a labelled box, every
/// picture replaced by a labelled box and every QR centre logo dropped. It holds no secret value
/// (a masked value never enters it) and wipes its text when it is dropped.
pub(super) struct Drawable {
    pub(super) label: ResolvedLabel,
    /// The label has pictures (drawn as a box with a word).
    pub(super) images: bool,
    /// A symbol that reads a masked value was replaced by a box.
    pub(super) hidden: bool,
}

#[cfg(test)]
pub(super) static WIPED_LABELS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

impl Drop for Drawable {
    fn drop(&mut self) {
        wipe_document(&mut self.label.document);
    }
}

/// Overwrite the text of a label that was made from a row (best effort: texts, symbol data, table
/// cells and the strings of a structured payload).
pub(super) fn wipe_document(doc: &mut LabelDocument) {
    use zeroize::Zeroize as _;
    fn payload(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(s) => s.zeroize(),
            serde_json::Value::Array(items) => items.iter_mut().for_each(payload),
            serde_json::Value::Object(map) => map.values_mut().for_each(payload),
            _ => {}
        }
    }
    fn walk(els: &mut [Element]) {
        for e in els {
            match e {
                Element::Text(t) => t.text.zeroize(),
                Element::Qr(q) => payload(&mut q.payload),
                Element::Barcode(b) => b.data.zeroize(),
                Element::Matrix2d(m) => m.data.zeroize(),
                Element::Table(t) => t
                    .rows
                    .iter_mut()
                    .flatten()
                    .for_each(|cell| cell.text.zeroize()),
                Element::Group(g) => walk(&mut g.children),
                _ => {}
            }
        }
    }
    walk(&mut doc.elements);
    #[cfg(test)]
    WIPED_LABELS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// A string of one character and one of many: a value a symbol reads is compared across three
/// different mask texts, so a symbol whose payload changes with any of them reads a masked value,
/// whatever the template does with it (a length, a condition, a slice).
fn mask_variants() -> [String; 3] {
    [
        MASK.to_owned(),
        "\u{25AA}".to_owned(),
        "\u{25AA}".repeat(40),
    ]
}

/// `value` with every string cut at `max` characters.
fn cut_strings(value: &serde_json::Value, max: usize) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) if s.chars().count() > max => {
            serde_json::Value::String(s.chars().take(max).collect())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(|v| cut_strings(v, max)).collect())
        }
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), cut_strings(v, max)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// [`cut_strings`] at the cap (tests).
#[cfg(test)]
pub(super) fn cut_for_test(value: &serde_json::Value) -> serde_json::Value {
    cut_strings(value, DRAWING_TEXT_CAP)
}

/// [`redraw`] with the ids in `hide` hidden (tests).
#[cfg(test)]
pub(super) fn redraw_for_test(doc: &mut LabelDocument, hide: &[&str]) -> (bool, bool) {
    let mut found = Redrawn::default();
    let elements = std::mem::take(&mut doc.elements);
    doc.elements = redraw(elements, &|id| hide.contains(&id), &mut found);
    (found.images, found.hidden)
}

/// Whether an element is a symbol or a table, whose content a masked value must not reach.
fn is_symbol(element: &Element) -> bool {
    matches!(
        element,
        Element::Qr(_) | Element::Barcode(_) | Element::Matrix2d(_) | Element::Table(_)
    )
}

/// The symbols of a resolved label by element id, each as its own JSON (`None` when it cannot be
/// written down, which counts as different).
fn symbols_of(elements: &[Element], out: &mut std::collections::BTreeMap<String, Option<String>>) {
    for element in elements {
        if is_symbol(element) {
            out.insert(
                element.common().id.clone(),
                serde_json::to_string(element).ok(),
            );
        } else if let Element::Group(group) = element {
            symbols_of(&group.children, out);
        }
    }
}

/// A box with a word, in the place of an element: the frame of the element, an outline and a short
/// fixed word that shrinks to fit.
fn word_box(common: &ElementCommon, word: &str) -> Vec<Element> {
    let frame = common.frame;
    let plain = |id: String| ElementCommon {
        id,
        frame,
        rotation: common.rotation,
        locked: false,
        hidden: common.hidden,
        print_if: None,
    };
    vec![
        Element::Rect(RectElement {
            common: plain(common.id.clone()),
            stroke_um: Um(150),
            fill: Fill::None,
            corner_radius_um: Um(0),
        }),
        Element::Text(TextElement {
            common: plain(format!("{}~word", common.id)),
            text: word.to_owned(),
            font: None,
            size_pt: 8.0,
            weight: 400,
            italic: false,
            underline: false,
            strikethrough: false,
            align: HAlign::Center,
            valign: VAlign::Middle,
            line_spacing: 1.0,
            fit: TextFit::Shrink,
            invert: false,
            runs: Vec::new(),
        }),
    ]
}

/// What `redraw` found.
#[derive(Default)]
struct Redrawn {
    images: bool,
    hidden: bool,
}

/// The elements with the hidden symbols and the pictures replaced by boxes, and the logos dropped.
fn redraw(
    elements: Vec<Element>,
    hide: &dyn Fn(&str) -> bool,
    found: &mut Redrawn,
) -> Vec<Element> {
    let mut out = Vec::with_capacity(elements.len());
    for element in elements {
        match element {
            Element::Image(image) => {
                found.images = true;
                out.extend(word_box(&image.common, "image"));
            }
            Element::Qr(mut qr) => {
                if qr.logo.take().is_some() {
                    found.images = true;
                }
                if hide(&qr.common.id) {
                    found.hidden = true;
                    out.extend(word_box(&qr.common, "hidden"));
                } else {
                    out.push(Element::Qr(qr));
                }
            }
            other @ (Element::Barcode(_) | Element::Matrix2d(_) | Element::Table(_)) => {
                if hide(&other.common().id) {
                    found.hidden = true;
                    out.extend(word_box(other.common(), "hidden"));
                } else {
                    out.push(other);
                }
            }
            Element::Group(mut group) => {
                group.children = redraw(std::mem::take(&mut group.children), hide, found);
                out.push(Element::Group(group));
            }
            other => out.push(other),
        }
    }
    out
}

/// Every element of `elements` (groups opened), by path of indexes.
fn leaf_paths(elements: &[Element], at: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    for (i, element) in elements.iter().enumerate() {
        at.push(i);
        if let Element::Group(group) = element {
            leaf_paths(&group.children, at, out);
        } else {
            out.push(at.clone());
        }
        at.pop();
    }
}

/// The list that holds the element at `path`, and its index in it.
fn list_of<'a>(
    elements: &'a mut Vec<Element>,
    path: &[usize],
) -> Option<(&'a mut Vec<Element>, usize)> {
    let (first, rest) = path.split_first()?;
    if rest.is_empty() {
        return Some((elements, *first));
    }
    match elements.get_mut(*first)? {
        Element::Group(group) => list_of(&mut group.children, rest),
        _ => None,
    }
}

// ---- the layout drawing of a pack entry ---------------------------------------------------------------

/// The text the engine sampled for one text element of a pack entry. A masked text carries none: the
/// engine withholds it, so no secret is ever held here.
pub(super) struct LayoutText {
    pub(super) element_id: String,
    pub(super) text: String,
    pub(super) masked: bool,
}

/// The elements of a member's template as a layout drawing: each text element takes its sampled text
/// (a masked one is a box showing the mask), a text with no sample is left out, and a QR code,
/// barcode, 2D code, table, date, counter or image is an outline with a word. No symbol is made, so
/// no data, and no key, can be in one.
///
/// The sample holds resolved printed text only. A text that has a sample did print, so it is drawn
/// and its condition, which the engine already decided, is dropped. Nothing else says whether it
/// printed: a group, a shape, a code, a table, a date, a counter or an image with a condition is
/// left out rather than drawn without it, because the drawing must not imply it printed. No record
/// is read and no condition is evaluated, so no data is needed to settle it. The drawing can
/// therefore be incomplete (see `ENTRY_LAYOUT_NOTE`).
fn layout_elements(
    elements: Vec<Element>,
    texts: &[LayoutText],
    found: &mut Redrawn,
) -> Vec<Element> {
    let mut out = Vec::with_capacity(elements.len());
    for mut element in elements {
        if !matches!(element, Element::Text(_)) && element.common().print_if.is_some() {
            continue;
        }
        match &mut element {
            Element::Text(t) => {
                t.common.print_if = None;
                match texts.iter().find(|s| s.element_id == t.common.id) {
                    Some(s) if s.masked => {
                        out.extend(word_box(&t.common, MASK));
                    }
                    Some(s) => {
                        t.text = s.text.chars().take(DRAWING_TEXT_CAP).collect();
                        // The template's styled runs count characters of the template
                        // text, not of this sample: kept, they could reach past it.
                        t.runs.clear();
                        out.push(element);
                    }
                    None => {}
                }
            }
            Element::Group(g) => {
                g.children = layout_elements(std::mem::take(&mut g.children), texts, found);
                out.push(element);
            }
            Element::Qr(_) => out.extend(word_box(element.common(), "QR code")),
            Element::Barcode(_) => out.extend(word_box(element.common(), "barcode")),
            Element::Matrix2d(_) => out.extend(word_box(element.common(), "2D code")),
            Element::Table(_) => out.extend(word_box(element.common(), "table")),
            Element::Date(_) => out.extend(word_box(element.common(), "date")),
            Element::Counter(_) => out.extend(word_box(element.common(), "counter")),
            Element::Image(_) => {
                found.images = true;
                out.extend(word_box(element.common(), "image"));
            }
            Element::Line(_) | Element::Rect(_) | Element::Ellipse(_) => out.push(element),
            // Raw printer commands are not drawn.
            _ => {}
        }
    }
    out
}

/// The layout drawing of one pack entry: the member's template with the entry's sampled text. It
/// reads no record and no cell (the pack hands over text the engine already withheld secrets from).
pub(super) fn layout_drawable(template: &LabelDocument, texts: &[LayoutText]) -> Drawable {
    let mut document = template.clone();
    let mut found = Redrawn::default();
    document.elements = layout_elements(std::mem::take(&mut document.elements), texts, &mut found);
    Drawable {
        label: ResolvedLabel {
            document,
            contains_secrets: false,
        },
        images: found.images,
        hidden: false,
    }
}

impl PlanRows {
    /// The template, with each element that cannot be resolved once a masked variable has the mask
    /// text (a masked number or date that a format refuses) replaced by a box that shows the mask.
    /// An element that fails and names no masked variable is left: the drawing then fails, as it
    /// should. A template that resolves is returned as it is.
    fn with_mask_boxes(
        &self,
        engine: &reyin::templates::Engine,
        template: &LabelDocument,
        record: &Record,
    ) -> LabelDocument {
        let one_resolves = |doc: &LabelDocument| {
            let mut ctx = reyin::templates::RenderContext::fixed().with_untrusted_values(true);
            ctx.now = time::OffsetDateTime::now_utc();
            ctx.timezone = reyin::templates::local_timezone();
            engine
                .resolve(doc, std::slice::from_ref(record), &mut ctx)
                .is_ok()
        };
        if one_resolves(template) {
            return template.clone();
        }
        let masked_names: Vec<&str> = self
            .keys
            .iter()
            .zip(&self.masked)
            .filter(|(_, masked)| **masked)
            .map(|(key, _)| key.as_str())
            .collect();
        let mut fixed = template.clone();
        let mut paths = Vec::new();
        leaf_paths(&template.elements, &mut Vec::new(), &mut paths);
        // Last first, so the indexes of the earlier paths stay right when a box takes two places.
        for path in paths.into_iter().rev() {
            let Some((list, at)) = list_of(&mut fixed.elements, &path) else {
                continue;
            };
            let Some(element) = list.get(at) else {
                continue;
            };
            let mut probe = template.clone();
            probe.elements = vec![element.clone()];
            if one_resolves(&probe) {
                continue;
            }
            let written = serde_json::to_string(element).unwrap_or_default();
            if masked_names.iter().any(|name| written.contains(name)) {
                let boxed = word_box(element.common(), MASK);
                list.splice(at..=at, boxed);
            }
        }
        fixed
    }

    /// The label of one row for drawing, from the same record the text table reads. A row with no
    /// record (invalid, or left out) has none. A masked variable is given the mask text before the
    /// label is resolved, so no secret value, and no cell text of a masked column, ever enters it;
    /// a symbol whose content changes when the mask text changes is replaced by a box. The masks are
    /// the plan's own flags, read now.
    ///
    /// # Errors
    /// The reason no label is drawn.
    pub(super) fn drawing_of(
        &self,
        row_no: u64,
        template: &LabelDocument,
    ) -> Result<Drawable, DrawingReason> {
        let at = self.slots.partition_point(|s| s.row_no < row_no);
        let slot = self
            .slots
            .get(at)
            .filter(|s| s.row_no == row_no && s.state.prints())
            .ok_or(DrawingReason::NotPrinted)?;
        let record = slot
            .record
            .and_then(|r| self.records.get(r))
            .ok_or(DrawingReason::NotPrinted)?;
        let any_masked = self.masked.iter().any(|m| *m);
        let made = |mask: &str| -> Record {
            let mut out = Record::new();
            for (key, value) in record.iter() {
                // A masked value is never copied (not even to be overwritten): no second copy of a
                // secret is left on the heap.
                let is_masked = self
                    .keys
                    .iter()
                    .zip(&self.masked)
                    .any(|(k, masked)| *masked && k == key);
                if !is_masked {
                    out.insert(key.clone(), cut_strings(value, DRAWING_TEXT_CAP));
                }
            }
            for (i, key) in self.keys.iter().enumerate() {
                if self.masked[i] {
                    out.insert(key.clone(), serde_json::Value::String(mask.to_owned()));
                }
            }
            out
        };
        let engine = reyin::templates::Engine::new();
        let fixed_template;
        let template = if any_masked {
            fixed_template = self.with_mask_boxes(&engine, template, &made(MASK));
            &fixed_template
        } else {
            template
        };
        let resolve = |mask: &str| -> Result<ResolvedLabel, DrawingReason> {
            let mut ctx = reyin::templates::RenderContext::fixed().with_untrusted_values(true);
            ctx.now = time::OffsetDateTime::now_utc();
            ctx.timezone = reyin::templates::local_timezone();
            engine
                .resolve(template, &[made(mask)], &mut ctx)
                .ok()
                .and_then(|outcome| outcome.labels.into_iter().next())
                .ok_or(DrawingReason::CouldNotDraw)
        };
        let [shown, one, many] = mask_variants();
        let mut label = resolve(&shown)?;
        // The symbols that read a masked value: their content differs between mask texts.
        let mut all_hidden = false;
        let mut differs = std::collections::BTreeSet::new();
        if any_masked {
            let mut first = std::collections::BTreeMap::new();
            symbols_of(&label.document.elements, &mut first);
            for variant in [&one, &many] {
                match resolve(variant) {
                    Ok(other) => {
                        let mut seen = std::collections::BTreeMap::new();
                        symbols_of(&other.document.elements, &mut seen);
                        for (id, content) in &first {
                            if content.is_none() || seen.get(id) != Some(content) {
                                differs.insert(id.clone());
                            }
                        }
                    }
                    // Not told apart: every symbol is hidden rather than guessed.
                    Err(_) => all_hidden = true,
                }
            }
        }
        let hide = |id: &str| all_hidden || differs.contains(id);
        let mut found = Redrawn::default();
        let elements = std::mem::take(&mut label.document.elements);
        label.document.elements = redraw(elements, &hide, &mut found);
        Ok(Drawable {
            label,
            images: found.images,
            hidden: found.hidden,
        })
    }
}

// ---- the scan -----------------------------------------------------------------------------------------

#[cfg(test)]
mod scan_tests {
    use std::path::Path;

    /// What reads a column of the held table, as it is spelt in source. Another file of the host
    /// names none of these: it asks this module. (The table itself is held in `Guarded`, whose
    /// field only this module can reach; this scan is the second net, for the engine's entry points
    /// and for anything spelt another way.)
    const READS: &[&str] = &[
        ".rows",
        ".cells",
        ".samples",
        ".flags",
        ".inferred",
        ".headers",
        ".columns(",
        ".column(",
        ".diagnostics",
        ".header_decision",
        ".profile(",
        ".locale_fit",
        ".suggested_locale",
        ".min_len",
        ".max_len",
        ".p95_len",
        ".distinct",
        ".non_empty",
        "leading_zero",
        "type_column",
        "parse_cell",
        "apply_overrides",
        "ColumnResolver",
        "copies_stats",
        "readings_of",
        "row_view(",
        "Table {",
        "Arc<Table>",
        // The records and rows of a plan: made and read by the gate only.
        ".records",
        "ready_records",
        "MappedRecords",
        "RecordReport",
        "DataReport",
        ".skipped.iter",
        "ValidateOptions",
        "RowQuantities",
        // The label of a row is resolved in the gate only: a masked value is replaced
        // before it, so the engine's resolve step is named nowhere else.
        "RenderContext",
        "resolve_records",
        "templates::Engine",
    ];

    /// Words that name the engine's table or its profile: no other file holds one.
    const WORDS: &[&str] = &["Table", "TableProfile", "Row", "Record"];

    /// The one named exemption: a spelling that contains a word of [`WORDS`] and is not the thing
    /// the word names, with the reason. The pack crate's shape of "exactly one row" is the enum
    /// variant `Shape::Record`; it holds no data and reads none. The exemption is the exact path,
    /// whole: a bare `Record`, `Row` or `Table` still fails.
    const ALLOWED: &[(&str, &str)] = &[(
        "Shape::Record",
        "the pack shape of one row: an enum variant of the pack crate, not the engine's record type",
    )];

    /// `code` without the spellings of [`ALLOWED`] (each only where it stands as a whole path).
    fn without_allowed(code: &str) -> String {
        let mut out = code.to_owned();
        for (spelling, _reason) in ALLOWED {
            let mut kept = String::new();
            let mut rest = out.as_str();
            while let Some(at) = rest.find(spelling) {
                let before = rest[..at].chars().next_back();
                let after = rest[at + spelling.len()..].chars().next();
                let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
                kept.push_str(&rest[..at]);
                if edge(before) && edge(after) {
                    kept.push_str("EXEMPT");
                } else {
                    kept.push_str(spelling);
                }
                rest = &rest[at + spelling.len()..];
            }
            kept.push_str(rest);
            out = kept;
        }
        out
    }

    /// `line` without a `//` comment (a `//` inside a string literal is kept).
    fn code_of(line: &str) -> String {
        let bytes: Vec<char> = line.chars().collect();
        let mut out = String::new();
        let mut in_string = false;
        let mut i = 0;
        while i < bytes.len() {
            let c = bytes[i];
            if in_string {
                if c == '\\' && i + 1 < bytes.len() {
                    out.push(c);
                    out.push(bytes[i + 1]);
                    i += 2;
                    continue;
                }
                if c == '"' {
                    in_string = false;
                }
            } else if c == '"' {
                in_string = true;
            } else if c == '/' && bytes.get(i + 1) == Some(&'/') {
                break;
            }
            out.push(c);
            i += 1;
        }
        out
    }

    fn has_word(code: &str, word: &str) -> bool {
        code.match_indices(word).any(|(at, _)| {
            let before = code[..at].chars().next_back();
            let after = code[at + word.len()..].chars().next();
            let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            edge(before) && edge(after)
        })
    }

    /// Where the test module of a file starts: the first `#[cfg(test)]` followed by a module with
    /// a body (`mod name {`). A line such as `#[cfg(test)] mod name;` only declares one: what comes
    /// after it is code.
    fn code_part(source: &str) -> &str {
        let mut from = 0;
        while let Some(at) = source[from..].find("#[cfg(test)]\nmod ") {
            let start = from + at;
            let rest = &source[start + "#[cfg(test)]\n".len()..];
            let line = rest.lines().next().unwrap_or("");
            if line.trim_end().ends_with('{') {
                return &source[..start];
            }
            from = start + 1;
        }
        source
    }

    /// The lines of `source` that read a column, outside comments and outside the test module.
    fn violations(source: &str) -> Vec<(usize, String)> {
        let mut found = Vec::new();
        for (n, line) in code_part(source).lines().enumerate() {
            let code = without_allowed(&code_of(line));
            for read in READS {
                if code.contains(read) {
                    found.push((n + 1, format!("{read} in `{}`", line.trim())));
                }
            }
            for word in WORDS {
                if has_word(&code, word) {
                    found.push((n + 1, format!("the word {word} in `{}`", line.trim())));
                }
            }
        }
        found
    }

    #[test]
    fn the_scan_finds_planted_reads() {
        // Planted cases: each of these is a read the scan has to see.
        let planted = [
            "let t = table.rows[0].cells[1].text.clone();",
            "let h = &table.headers[3];",
            "let s = profile.columns[c].samples.len();",
            "if p.flags.leading_zero > 0 {}",
            "let k = column.inferred;",
            "let typed = type_column(table, c, target, &options)?;",
            "let v = parse_cell(&text, kind, target, &options);",
            "let r = ColumnResolver::new(table);",
            "let n = apply_overrides(table, base, edits, decls, None, &budget)?;",
            "let p = table.profile(&infer)?;",
            "let t = copies_stats(table, c);",
            "let v = row_view(row, &set);",
            // The records of a plan.
            "let r = plan.ready_records().count();",
            "let n = mapped.records.len();",
            "fn f(r: &Record) {}",
            "fn f(m: MappedRecords) {}",
            // The ways the first version of the scan did not see.
            "let n = table.columns().len();",
            "let c = table.column(\"x\");",
            "let Table { rows, .. } = &*table;",
            "let d = &table.diagnostics;",
            "fn f(t: &Arc<Table>) {}",
            "fn f(row: &Row) {}",
            "fn f(p: &TableProfile) {}",
            // A `//` inside a string does not hide the rest of the line.
            "let u = \"http://x\"; let n = t.rows.len();",
        ];
        for line in planted {
            assert!(!violations(line).is_empty(), "missed: {line}");
        }
        // The one named exemption is the exact path, whole: it passes, and nothing else rides on it.
        assert!(violations("let s = Shape::Record;").is_empty());
        assert!(violations("let s = reyin::data::pack::Shape::Record;").is_empty());
        for line in [
            "fn f(r: Record) {}",
            "let s = Shape::Record; fn f(r: &Record) {}",
            "let s = OtherShape::Record;",
            "let r = Shape::Record.rows;",
            "fn f(t: Table, s: Shape::Record) {}",
        ] {
            assert!(!violations(line).is_empty(), "exempted too much: {line}");
        }
        // Code after a declaration of a test module (`mod x;`) is code; after a test module with a
        // body it is not.
        let after_declaration =
            "fn a() {}\n#[cfg(test)]\nmod invariant_tests;\nfn b() { let n = t.rows.len(); }\n";
        assert!(!violations(after_declaration).is_empty());
        // A comment, a doc line, a word inside another word and a test module are not code that reads.
        let quiet = "// the rows and cells are read by the gate\n/// `.headers` are names\nfn x(h: TableHandle, p: &TableBuilder) {}\n#[cfg(test)]\nmod tests {\n    fn y() { let _ = t.rows; }\n}\n";
        assert!(violations(quiet).is_empty(), "{:?}", violations(quiet));
    }

    #[test]
    fn the_table_is_held_in_a_type_only_the_gate_can_open() {
        // The compile-time net: the field of `Guarded` is private to this module, and the type has
        // no `Debug`, so no other file can reach a cell, a header or format the table.
        let source = include_str!("exposure.rs");
        let code = code_part(source);
        let at = code.find("struct Guarded(").expect("the newtype");
        let line = code[at..].lines().next().unwrap_or("");
        assert!(
            line.ends_with("(Arc<Table>, bool);"),
            "the field must be private: {line}"
        );
        let before = &code[..at];
        let attrs = before.lines().rev().take(3).collect::<Vec<_>>().join(" ");
        assert!(
            !attrs.contains("Debug"),
            "Guarded must not derive Debug: {attrs}"
        );
    }

    #[test]
    fn only_the_gate_reads_a_column() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/host");
        let mut scanned = 0;
        let mut bad = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("the host folder") {
            let path = entry.expect("entry").path();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            // The gate itself, the test files and folders (the control adapter has no table).
            if !name.ends_with(".rs") || name == "exposure.rs" || name.ends_with("_tests.rs") {
                continue;
            }
            scanned += 1;
            let source = std::fs::read_to_string(&path).expect("source");
            for (line, what) in violations(&source) {
                bad.push(format!("{name}:{line}: {what}"));
            }
        }
        assert!(scanned >= 8, "the scan reached only {scanned} files");
        assert!(
            bad.is_empty(),
            "a file other than the gate reads a column:\n{}",
            bad.join("\n")
        );
    }
}

#[cfg(test)]
mod entered_tests {
    use super::*;
    use reyin_editor_core::screens::pack::entry::EntryForm;

    const CANARY: &str = "CANARY-9a1f-NOT-A-REAL-KEY";

    #[test]
    fn the_last_holder_of_an_entered_table_overwrites_its_text() {
        let form = EntryForm::new("name", "Ed25519", "SHA256:x", CANARY);
        let mut table = Guarded::from_entered(&form).expect("table");
        assert_eq!(table.0.rows[0].cells[3].text, CANARY);
        // Shared: the other holder still needs it, so nothing is wiped yet.
        let other = table.clone();
        table.wipe_if_entered_and_last();
        assert_eq!(table.0.rows[0].cells[3].text, CANARY);
        drop(other);
        // The last holder wipes every cell and header. That the bytes are overwritten, not merely
        // forgotten, is read in `wipe_texts_overwrites_every_buffer_it_is_given` (this crate
        // forbids the unsafe read); here the wipe is shown to reach the table, and to call it.
        table.wipe_if_entered_and_last();
        assert!(table.0.rows[0].cells.iter().all(|c| c.text.is_empty()));
        assert!(table.0.headers.iter().all(String::is_empty));
        let src = include_str!("exposure.rs");
        let body = src.split("fn wipe_table(").nth(1).expect("wipe");
        assert!(
            body.split("\n}\n")
                .next()
                .expect("body")
                .contains("wipe_texts(")
        );
    }

    #[test]
    fn a_files_table_is_left_alone_and_drop_calls_the_wipe() {
        let file = Table::from_entered(["a"], [[CANARY]]).expect("table");
        let mut table = Guarded::new(file);
        table.wipe_if_entered_and_last();
        assert_eq!(table.0.rows[0].cells[0].text, CANARY);
        let src = include_str!("exposure.rs");
        let body = src.split("impl Drop for Guarded {").nth(1).expect("drop");
        let body = body.split("\n}\n").next().expect("body");
        assert!(body.contains("self.wipe_if_entered_and_last()"));
        // Only the entered constructor marks a table.
        let production = src.split("#[cfg(test)]").next().expect("production");
        assert_eq!(production.matches("guarded.1 = true;").count(), 1);
    }

    #[test]
    fn hidden_and_bidirectional_characters_are_refused_in_every_field() {
        for c in [
            '\u{202E}',
            '\u{202A}',
            '\u{2066}',
            '\u{2069}',
            '\u{200E}',
            '\u{200F}',
            '\u{061C}',
            '\u{200B}',
            '\u{2060}',
            '\u{FEFF}',
            '\u{00AD}',
            '\u{0007}',
            '\u{0085}',
            '\u{2028}',
            '\u{E0041}',
        ] {
            for at in 0..4 {
                let mut f = ["name", "Ed25519", "SHA256:x", "ssh-ed25519 AAAA"].map(str::to_owned);
                f[at] = format!("{}{c}{}", &f[at][..2], &f[at][2..]);
                let form = EntryForm::new(&f[0], &f[1], &f[2], &f[3]);
                assert!(
                    matches!(Guarded::from_entered(&form), Err(EnteredError::Refused)),
                    "{c:?} in field {at}"
                );
            }
        }
        // A line feed is the public key's alone; a tab is nobody's.
        let ok = EntryForm::new("n", "t", "f", "ssh-ed25519 A\nssh-ed25519 B");
        assert!(Guarded::from_entered(&ok).is_ok());
        for form in [
            EntryForm::new("n\nm", "t", "f", "p"),
            EntryForm::new("n", "t", "f", "p\tq"),
        ] {
            assert!(matches!(
                Guarded::from_entered(&form),
                Err(EnteredError::Refused)
            ));
        }
        // Too long for its field.
        let long = EntryForm::new("n n ".repeat(33), "t", "f", "p");
        assert!(matches!(
            Guarded::from_entered(&long),
            Err(EnteredError::Refused)
        ));
    }
}
