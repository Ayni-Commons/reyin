//! Step 3 of the batch job in the host: the mapping of one template to the held table.
//!
//! The host builds the template's variable declarations, asks the engine for a proposal
//! (`propose`, with the saved mappings as presets), keeps the proposal and the person's edits,
//! applies the edits with `apply_overrides` and hands the screens a [`MappingView`]: display data.
//! The [`ColumnMapping`] itself, the profile of the table (which holds sample values) and the
//! typed defaults stay here, behind the handle of the current table (the preview step reads them from here
//! to plan the preview).
//!
//! **Secrets.** A variable of the kind `Secret` (or of a kind this build does not know) is never
//! proposed a column, and the person's pick of a column for it is the only way to bind one. **While a
//! secret variable reads a column** that column is a secret column: nothing built from its values
//! reaches a view, a picker page, an error, a row page, a saved file or a diff, and its header is
//! shown by its position. Before the person binds the variable the column is their own text and is
//! shown as such (step 1 shows the first rows; a script in the page can also read rows, or
//! unbind the secret variable and read them: the masks protect what is shown, not the page; see
//! BA-23). The rule has one home, the exposure gate (`exposure.rs`), the only file that reads what a
//! column says; it takes the committed mapping and the set of secret columns is computed from it on
//! every call ([`MappingHost::secret_columns`]), kept nowhere. An edit is computed on a copy of the
//! committed mapping and committed whole, only if nothing else changed the state meanwhile; the
//! calls that change the mapping are private to the host folder. A saved mapping holds column names
//! and settings, never a value, a secret binding or the header of a secret column. A typed default
//! for a secret variable is refused.
//!
//! **Saved mappings** live in `<data dir>/mapping-presets` through `FsPresetStore` (MD-46: "Saved
//! mappings", apart from the library). The file name is made from the name typed by
//! [`id_from_name`] and validated by `PresetId`; a name never becomes a path. Saving over an
//! existing name writes nothing until the call is repeated with `replace`.
//!
//! **Edits** are kept as the person's intent per variable (a column, a locale, trim) and replayed
//! in a fixed order over the proposal each time, so the same intent always gives the same
//! mapping (test `edit_then_propose_is_stable`): the engine's `Bind` replaces a whole binding,
//! so settings are applied after every bind.

use super::data::map_data_error;
use super::exposure::{
    self, CopiesCheck, Exposure, Guarded, LocaleFact, PlanInput, Profile, locale_tag, var_kind,
};
use super::templates::saved_mappings;
use reyin::data::{
    Budget, ColumnMapping, ColumnRef, DataError, FsPresetStore, LocaleTag, MAX_EDITS,
    MAX_VARIABLES, MappingEdit, MappingError, MappingPreset, PresetError, PresetId, PresetStore,
    Proposal, ProposalTarget, ProposeOptions, Reason, SAMPLE_MASK, Signature, TemplateRef,
    TypeTarget, variables_digest,
};
use reyin_editor_core::screens::batch::map_step::{
    self as view, ColumnPick, ColumnView, Confidence, CopiesChoice, CopiesOffer, DiffLine,
    DuplicateHeaders, EditView, LocaleChoice, LocaleQuestion, MappingDiff, MappingId,
    MappingSummary, MappingView, Problem, ProblemKind, Reading, ReadingKind, Rejected, RowParts,
    SaveOutcome, VarKind, VariableRow,
};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, Cursor, DATA_PAGE_CAP, MAX_MAPPING_EDITS, Page, PageRequest,
};
use reyin_model::label::{VariableDecl, VariableKind};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// How long one engine call of this step may take.
const WORK_TIME: Duration = Duration::from_secs(30);

/// The code of a refused typed default.
pub const CODE_DEFAULT_REFUSED: &str = "default_refused";
/// The code of an edit that names a variable or column the mapping does not have.
pub const CODE_EDIT_UNKNOWN: &str = "edit_unknown";
/// The code of a copies column that a secret variable reads.
pub const CODE_COPIES_SECRET: &str = "copies_secret";
/// The code of a name for a saved mapping that is not accepted.
pub const CODE_NAME_REFUSED: &str = "name_refused";
/// The code of a replace that was not asked for by an earlier "a mapping with this name exists".
pub const CODE_REPLACE_UNASKED: &str = "replace_unasked";
/// The code of a saved mapping that does not fit this file.
pub const CODE_NOT_APPLICABLE: &str = "not_applicable";
/// The code of a saved mapping that cannot be read.
pub const CODE_UNREADABLE: &str = "unreadable";

// ---- what the host keeps -------------------------------------------------------------------------

/// What the engine proposed (or what a saved mapping gives), kept as the base of the edits.
#[derive(Clone, Default)]
struct Base {
    mapping: ColumnMapping,
    ignore: Vec<String>,
    /// Confidence per variable key.
    confidence: HashMap<String, Confidence>,
    /// A variable key whose name matched a column of the wrong type: key to column.
    blocked: HashMap<String, usize>,
    /// Variable keys whose saved binding matched more than one column.
    ambiguous: HashSet<String>,
    /// Columns that look like a number of copies.
    copies_like: Vec<usize>,
}

/// What the person chose for one variable.
#[derive(Clone, Copy, Debug, Default)]
struct Choice {
    bind: Option<Bind>,
    locale: Option<Option<LocaleTag>>,
    trim: Option<bool>,
}

#[derive(Clone, Copy, Debug)]
enum Bind {
    Column { column: usize, as_text: bool },
    Nothing,
}

/// The mapping for the table being worked on.
#[derive(Clone)]
struct Handle {
    table_id: u64,
    table: Guarded,
    decls: Arc<Vec<VariableDecl>>,
    template_id: String,
    profile: Profile,
    base: Base,
    choices: BTreeMap<usize, Choice>,
    ignored: BTreeSet<usize>,
    copies: Option<usize>,
    defaults: BTreeMap<usize, String>,
    applied: Option<String>,
    recognised: Option<MappingId>,
    /// The mapping and the ignore list now (what the preview will use).
    current: Current,
}

#[derive(Clone, Default)]
struct Current {
    mapping: ColumnMapping,
    ignore: Vec<String>,
}

/// What an edit can change, kept so a refused edit leaves nothing behind.
struct Snapshot {
    choices: BTreeMap<usize, Choice>,
    ignored: BTreeSet<usize>,
    copies: Option<usize>,
    defaults: BTreeMap<usize, String>,
}

impl Snapshot {
    fn of(h: &Handle) -> Self {
        Self {
            choices: h.choices.clone(),
            ignored: h.ignored.clone(),
            copies: h.copies,
            defaults: h.defaults.clone(),
        }
    }

    fn restore(self, h: &mut Handle) {
        h.choices = self.choices;
        h.ignored = self.ignored;
        h.copies = self.copies;
        h.defaults = self.defaults;
    }
}

/// The inputs of one computation, owned so a blocking thread can take them.
struct Inputs {
    table: Guarded,
    decls: Arc<Vec<VariableDecl>>,
    profile: Profile,
    base: Base,
    choices: BTreeMap<usize, Choice>,
    ignored: BTreeSet<usize>,
    copies: Option<usize>,
    defaults: BTreeMap<usize, String>,
    applied: Option<String>,
    recognised: Option<MappingId>,
}

impl Handle {
    fn inputs(&self) -> Inputs {
        Inputs {
            table: self.table.clone(),
            decls: Arc::clone(&self.decls),
            profile: self.profile.clone(),
            base: self.base.clone(),
            choices: self.choices.clone(),
            ignored: self.ignored.clone(),
            copies: self.copies,
            defaults: self.defaults.clone(),
            applied: self.applied.clone(),
            recognised: self.recognised,
        }
    }
}

/// The result of a computation.
struct Computed {
    view: MappingView,
    current: Current,
}

/// An entry of the id table: the saved mapping's id in the store, and whether it could be read.
struct IdEntry {
    preset: String,
    readable: bool,
}

/// What a proposal is made from: the held table and the chosen template.
pub(super) struct Job {
    /// The id of the held table.
    pub(super) table_id: u64,
    /// The table.
    pub(super) table: Guarded,
    /// The template's variables.
    pub(super) decls: Vec<VariableDecl>,
    /// The template's id.
    pub(super) template_id: String,
    /// The saved mapping this template was recognised by, if any.
    pub(super) recognised: Option<String>,
}

/// The mapping side of the host.
pub struct MappingHost {
    store_dir: Option<PathBuf>,
    state: RefCell<Option<Handle>>,
    ids: RefCell<Vec<IdEntry>>,
    /// The id of the saved mapping the last save found with the same name; only a save for it may
    /// replace.
    asked_replace: RefCell<Option<String>>,
    /// Counts every change of the committed state (a mapping made, an edit committed, a clear): an
    /// edit that started before a change does not commit its older result over the newer state.
    epoch: Cell<u64>,
    /// Counts the proposals started and the clears. A proposal builds its mapping from the table
    /// alone, so only a newer proposal or a clear makes it stale: the newest start wins, whatever
    /// the order the calls finish in.
    tickets: Cell<u64>,
}

fn refused(code: &'static str) -> ApiError {
    ApiError::new(ApiErrorKind::Refused).with_code(code)
}

/// The gate over the table of `h` and its committed mapping.
fn exposure_of(h: &Handle) -> Exposure<'_> {
    Exposure::new(&h.table, &h.profile, &h.decls, &h.current.mapping)
}

fn tokio_failed() -> ApiError {
    ApiError::new(ApiErrorKind::Refused)
}

/// A preset error as the screens get it: a kind and a fixed sentence, a code from a short list.
#[must_use]
pub fn map_preset_error(error: &PresetError) -> ApiError {
    use reyin::data::codes;
    let code = error.code();
    let kind = if code == codes::PRESET_LIMIT || code == codes::PRESET_TOO_LARGE {
        ApiErrorKind::Limit
    } else {
        ApiErrorKind::Refused
    };
    let known: Option<&'static str> = [
        codes::PRESET_SYNTAX,
        codes::PRESET_TOO_LARGE,
        codes::PRESET_FORMAT,
        codes::PRESET_VERSION_NEWER,
        codes::PRESET_ID,
        codes::PRESET_LIMIT,
        codes::PRESET_EXISTS,
        codes::PRESET_IO,
    ]
    .into_iter()
    .find(|c| *c == code);
    let mut mapped = ApiError::new(kind);
    mapped.code = known;
    mapped
}

/// The id a saved mapping gets from its name: lower-case letters and digits, with a single dash
/// for every run of anything else, at most 56 characters, never empty. It is checked by
/// `PresetId` as well: a name can never make a path.
#[must_use]
pub fn id_from_name(name: &str) -> String {
    let name = name.trim();
    let mut out = String::new();
    let mut dash = true;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    // A name with a character outside ASCII (Cyrillic, CJK, an accented letter) loses it in the
    // stem, so two such names would make one file: a hash of the whole name keeps them apart, and
    // the same name still makes the same file. A name with no letter or digit at all does too.
    if !name.is_ascii() || out.is_empty() {
        out.truncate(47);
        while out.ends_with('-') {
            out.pop();
        }
        if out.is_empty() {
            out.push_str("mapping");
        }
        return format!("{out}-{:08x}", fnv32(name));
    }
    out.truncate(56);
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// FNV-1a over the bytes of `text`: a short, stable, dependency-free hash (not a security one).
fn fnv32(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

fn now_rfc3339() -> String {
    let t = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// Whether a saved mapping may hold a binding of this kind of variable. A secret is never saved or
/// applied (the engine binds none from a proposal), and a QR code or a counter takes no column.
fn saves_binding(kind: &VariableKind) -> bool {
    let kind = var_kind(kind);
    kind.takes_column() && kind != VarKind::Secret
}

fn locale_choice(tag: LocaleTag) -> LocaleChoice {
    match tag {
        LocaleTag::En => LocaleChoice::En,
        LocaleTag::PtBr => LocaleChoice::PtBr,
        LocaleTag::De => LocaleChoice::De,
        LocaleTag::Fr => LocaleChoice::Fr,
        LocaleTag::Es => LocaleChoice::Es,
        _ => LocaleChoice::Auto,
    }
}

/// The confidence the reasons of a proposed column give: the name stage that found it.
#[must_use]
pub fn confidence_of(reasons: &[Reason]) -> Confidence {
    let has = |f: fn(&Reason) -> bool| reasons.iter().any(f);
    if has(|r| {
        matches!(
            r,
            Reason::ExactKey | Reason::ExactLabel | Reason::HeaderExact
        )
    }) {
        Confidence::Exact
    } else if has(|r| matches!(r, Reason::Index)) {
        Confidence::SavedMapping
    } else if has(|r| matches!(r, Reason::Normalized | Reason::Compact)) {
        Confidence::Normalised
    } else if has(|r| matches!(r, Reason::Alias | Reason::Synonym(_))) {
        Confidence::Alias
    } else {
        Confidence::None
    }
}

/// The base of the edits made from a proposal.
fn base_of(proposal: &Proposal, preset: Option<&MappingPreset>) -> Base {
    let mut base = Base {
        mapping: proposal.mapping.clone(),
        ignore: preset.map(|p| p.ignore.clone()).unwrap_or_default(),
        ..Base::default()
    };
    for m in &proposal.columns {
        base.confidence
            .insert(m.key.clone(), confidence_of(&m.reasons));
    }
    for u in &proposal.unmapped_columns {
        if let Some(key) = &u.blocked_key {
            base.blocked.insert(key.clone(), u.column);
        }
        if u.reasons.contains(&Reason::CopiesLike) {
            base.copies_like.push(u.column);
        }
    }
    for u in &proposal.unresolved {
        if u.reason == Reason::HeaderAmbiguous {
            base.ambiguous.insert(u.key.clone());
        }
    }
    base
}

fn budget() -> Budget {
    let mut budget = Budget::default();
    budget.wall_time = WORK_TIME;
    budget
}

/// The engine edits the person's choices come to, in a fixed order: every bind or unbind first
/// (the engine's `Bind` replaces a whole binding), then the settings of the bindings that remain,
/// then the columns marked "not needed".
fn compile_edits(inputs: &Inputs) -> Vec<MappingEdit> {
    let decls = &inputs.decls;
    let key = |i: usize| decls.get(i).map(|d| d.key.clone());
    let mut edits = Vec::new();
    let mut bound: HashSet<String> = inputs
        .base
        .mapping
        .bindings
        .iter()
        .map(|b| b.key.clone())
        .collect();
    for (i, choice) in &inputs.choices {
        let Some(key) = key(*i) else { continue };
        match choice.bind {
            Some(Bind::Column { column, as_text }) => {
                edits.push(MappingEdit::Bind {
                    key: key.clone(),
                    column,
                    force: as_text,
                });
                bound.insert(key);
            }
            Some(Bind::Nothing) => {
                edits.push(MappingEdit::Unbind { key: key.clone() });
                bound.remove(&key);
            }
            None => {}
        }
    }
    for (i, choice) in &inputs.choices {
        let Some(key) = key(*i) else { continue };
        if !bound.contains(&key) {
            continue;
        }
        if matches!(choice.bind, Some(Bind::Column { as_text: true, .. })) {
            edits.push(MappingEdit::SetKind {
                key: key.clone(),
                kind: Some(reyin::data::CellKind::Text),
            });
        }
        if let Some(locale) = choice.locale {
            edits.push(MappingEdit::SetLocale {
                key: key.clone(),
                locale,
            });
        }
        if let Some(trim) = choice.trim {
            edits.push(MappingEdit::SetTrim { key, trim });
        }
    }
    for column in &inputs.ignored {
        edits.push(MappingEdit::Ignore { column: *column });
    }
    edits
}

/// Apply the choices over the base and build what the screens see. Whatever it says about a column
/// it asks the gate, which answers for the columns a secret variable reads in the new mapping.
fn compute(inputs: &Inputs) -> Result<Computed, DataError> {
    let table = &inputs.table;
    let decls = &**inputs.decls;
    let edits = compile_edits(inputs);
    if edits.len() > MAX_EDITS {
        return Err(MappingError::Column.into());
    }
    let out = exposure::apply(table, &inputs.base.mapping, &edits, decls, &budget())?;
    let mut ignore = inputs.base.ignore.clone();
    for h in &out.ignore {
        if !ignore.contains(h) {
            ignore.push(h.clone());
        }
    }
    let ex = Exposure::new(table, &inputs.profile, decls, &out.mapping);
    let width = ex.width();
    let dups = ex.duplicates();
    let mut users: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..decls.len() {
        if let Some(c) = ex.column_of(i) {
            users.entry(c).or_default().push(i);
        }
    }
    let mut question: Option<LocaleQuestion> = None;
    let mut rows: Vec<VariableRow> = Vec::new();
    for (i, decl) in decls.iter().enumerate().take(view::MAX_VARIABLE_ROWS) {
        let kind = var_kind(&decl.kind);
        let name = if decl.label.is_empty() {
            decl.key.as_str()
        } else {
            decl.label.as_str()
        };
        let choice = inputs.choices.get(&i).copied().unwrap_or_default();
        let typed_default = inputs.defaults.get(&i);
        let bound = ex.column_of(i).and_then(|c| {
            out.mapping
                .bindings
                .iter()
                .find(|b| b.key == decl.key)
                .map(|b| (c, b))
        });
        let mut problems: Vec<Problem> = Vec::new();
        let mut confidence = Confidence::None;
        let mut shown = exposure::Shown::Values(Vec::new());
        let mut as_text = false;
        let mut locale = None;
        let mut hidden = false;
        if kind == VarKind::Qr {
            problems.push(Problem::new(ProblemKind::QrNeedsText, decl.required));
        } else if kind.takes_column() {
            if let Some((c, binding)) = bound {
                confidence = match choice.bind {
                    Some(Bind::Column { .. }) => Confidence::Chosen,
                    _ => inputs
                        .base
                        .confidence
                        .get(&decl.key)
                        .copied()
                        .unwrap_or(Confidence::None),
                };
                as_text = matches!(choice.bind, Some(Bind::Column { as_text: true, .. }))
                    || (binding.kind == Some(reyin::data::CellKind::Text)
                        && matches!(kind, VarKind::Number | VarKind::Date | VarKind::Boolean));
                locale = binding.locale.map(locale_choice);
                // A column a secret variable reads is hidden for every row that reads it, whatever
                // the row's own kind: the gate gives no sample, example, length or total for it.
                hidden = ex.hidden(c);
                shown = ex.preview(c, kind == VarKind::Secret);
                if dups.renamed.contains(&c) || dups.twins.contains(&c) {
                    problems.push(
                        Problem::new(ProblemKind::DuplicateHeader, decl.required)
                            .with_detail(&format!("The column is called {}.", ex.name(c))),
                    );
                }
                if users.get(&c).is_some_and(|v| v.len() > 1) {
                    problems.push(Problem::new(ProblemKind::SharedColumn, decl.required));
                }
                if kind.is_locale_dependent() && binding.locale.is_none() && !as_text {
                    let target = if kind == VarKind::Date {
                        TypeTarget::Date
                    } else {
                        TypeTarget::Number
                    };
                    if let LocaleFact::Ask(readings) = ex.locale(c, target, &budget())? {
                        problems.push(Problem::new(ProblemKind::LocaleRequired, decl.required));
                        if question.is_none() {
                            let mut readings = readings;
                            if readings.is_empty() {
                                readings = LocaleChoice::CONCRETE
                                    .iter()
                                    .map(|l| {
                                        let kind = if target == TypeTarget::Number {
                                            if *l == LocaleChoice::En {
                                                ReadingKind::DecimalPoint
                                            } else {
                                                ReadingKind::DecimalComma
                                            }
                                        } else if *l == LocaleChoice::En {
                                            ReadingKind::MonthFirst
                                        } else {
                                            ReadingKind::DayFirst
                                        };
                                        Reading::new(kind, *l, "", l.label())
                                    })
                                    .collect();
                            }
                            question = Some(LocaleQuestion {
                                variable: i,
                                column: ColumnPick::new(c, &ex.name(c)),
                                dates: target == TypeTarget::Date,
                                readings,
                            });
                        }
                    }
                }
                if matches!(kind, VarKind::Text | VarKind::Multiline | VarKind::Choice)
                    && ex.zeros_at_risk(c)
                {
                    problems.push(Problem::new(ProblemKind::LeadingZeros, decl.required));
                }
                if let VariableKind::Text {
                    max_len: Some(limit),
                }
                | VariableKind::Multiline {
                    max_len: Some(limit),
                } = &decl.kind
                {
                    let over = ex.long_values(c, *limit as usize);
                    if over > 0 {
                        problems.push(
                            Problem::new(ProblemKind::LongValues, decl.required).with_detail(
                                &format!(
                                    "{over} value{} {} longer than the box ({limit} characters).",
                                    if over == 1 { "" } else { "s" },
                                    if over == 1 { "is" } else { "are" }
                                ),
                            ),
                        );
                    }
                }
            } else if typed_default.is_none() {
                // The proposal's "wrong kind of data" for a column a secret variable now reads is a
                // fact about its values: not shown.
                if let Some(c) = inputs
                    .base
                    .blocked
                    .get(&decl.key)
                    .filter(|c| !ex.hidden(**c))
                    && choice.bind.is_none()
                {
                    problems.push(
                        Problem::new(ProblemKind::IncompatibleType, decl.required)
                            .with_detail(&format!("{} holds the wrong kind of data.", ex.name(*c)))
                            .on_column(*c),
                    );
                } else if inputs.base.ambiguous.contains(&decl.key) {
                    problems.push(Problem::new(ProblemKind::TwoColumns, decl.required));
                } else if decl.required {
                    problems.push(Problem::new(ProblemKind::RequiredUnmapped, true));
                }
            }
        }
        let bound_name = bound.map(|(c, _)| (c, ex.name(c)));
        rows.push(VariableRow::new(RowParts {
            index: i,
            name,
            kind,
            required: decl.required,
            bound: bound_name.as_ref().map(|(c, h)| (*c, h.as_str())),
            confidence,
            samples: shown.as_samples(),
            problems,
            // A typed text fills a variable that has no column; with a column, the column wins.
            default_text: typed_default
                .filter(|_| bound.is_none())
                .map(String::as_str),
            locale,
            as_text,
            from_saved: inputs.applied.is_some() && choice.bind.is_none(),
            column_hidden: hidden,
        }));
    }
    let used: HashSet<usize> = (0..decls.len()).filter_map(|i| ex.column_of(i)).collect();
    let ignored_names: HashSet<String> = ignore.iter().cloned().collect();
    let unused = (0..width)
        .filter(|c| {
            !used.contains(c)
                && !inputs.ignored.contains(c)
                && inputs.copies != Some(*c)
                && !ignored_names.contains(&ex.name(*c))
        })
        .count();
    let mut result = MappingView::new(
        rows,
        u32::try_from(width).unwrap_or(u32::MAX),
        u32::try_from(unused).unwrap_or(u32::MAX),
    );
    result.locale_question = question;
    result.named_by_position = ex.positional_columns().clone();
    result.recognised = inputs.recognised;
    result.applied = inputs
        .applied
        .as_deref()
        .map(|n| reyin_editor_core::screens::display_text(n, view::MAX_NAME_CHARS));
    if let Some((base, names)) = &dups.first {
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        result.duplicate_headers = Some(DuplicateHeaders::new(
            base,
            &names,
            u32::try_from(dups.total).unwrap_or(u32::MAX),
        ));
    }
    // A column that looks like a number of copies: offered until the person decides, and kept
    // (marked) afterwards so the decision can be taken back. The gate gives no totals for a column
    // a secret variable reads.
    let copies_column = inputs.copies.or_else(|| {
        inputs
            .base
            .copies_like
            .iter()
            .copied()
            .find(|c| !used.contains(c))
    });
    if let Some(c) = copies_column
        && let Some((min, max, sum)) = ex.copies_totals(c)
    {
        let choice = if inputs.copies == Some(c) {
            CopiesChoice::Use
        } else if inputs.ignored.contains(&c) {
            CopiesChoice::Ignore
        } else {
            CopiesChoice::Undecided
        };
        result.copies = Some(CopiesOffer {
            column: ColumnPick::new(c, &ex.name(c)),
            min,
            max,
            rows: ex.row_total(),
            labels: Some(sum),
            choice,
        });
    }
    Ok(Computed {
        view: result,
        current: Current {
            mapping: out.mapping,
            ignore,
        },
    })
}

// ---- the host ------------------------------------------------------------------------------------

/// What the blocking part of a proposal gives back.
struct Proposed {
    base: Base,
    profile: Profile,
}

fn propose_blocking(
    table: &Guarded,
    decls: &[VariableDecl],
    presets: &[MappingPreset],
    template_id: &str,
    pick: Option<&str>,
) -> Result<Proposed, DataError> {
    let mut options = ProposeOptions::default();
    options.template_id = Some(template_id.to_owned());
    options.budget = budget();
    let proposals = table.propose(decls, presets, &options)?;
    let chosen = match pick {
        Some(id) => proposals
            .iter()
            .find(|p| p.target == ProposalTarget::Preset(id.to_owned())),
        None => proposals.iter().find(|p| p.target == ProposalTarget::New),
    };
    let Some(chosen) = chosen else {
        return Err(MappingError::Column.into());
    };
    let preset = pick.and_then(|id| presets.iter().find(|p| p.id == id));
    let profile = exposure::profile_of(table, budget())?;
    Ok(Proposed {
        base: base_of(chosen, preset),
        profile,
    })
}

impl MappingHost {
    /// The real host: the saved mappings of the data directory.
    #[must_use]
    pub fn native() -> Self {
        Self::new(super::control::data_dir().map(|d| d.join(super::templates::PRESET_DIR)))
    }

    /// A host with its own saved mappings folder (`None`: nothing can be saved or listed).
    #[must_use]
    pub fn new(store_dir: Option<PathBuf>) -> Self {
        Self {
            store_dir,
            state: RefCell::new(None),
            ids: RefCell::new(Vec::new()),
            asked_replace: RefCell::new(None),
            epoch: Cell::new(0),
            tickets: Cell::new(0),
        }
    }

    fn store(&self) -> Option<FsPresetStore> {
        self.store_dir.clone().map(FsPresetStore::new)
    }

    /// The id a saved mapping gets in this host's table (the same preset always gets the same one).
    fn id_for(&self, preset: &str, readable: bool) -> MappingId {
        let mut ids = self.ids.borrow_mut();
        let at = ids
            .iter()
            .position(|e| e.preset == preset)
            .unwrap_or_else(|| {
                ids.push(IdEntry {
                    preset: preset.to_owned(),
                    readable,
                });
                ids.len() - 1
            });
        ids[at].readable = readable;
        MappingId::issue(u32::try_from(at).unwrap_or(u32::MAX))
    }

    fn preset_of(&self, id: MappingId) -> Result<String, ApiError> {
        let ids = self.ids.borrow();
        let entry = ids
            .get(id.index() as usize)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        if !entry.readable {
            return Err(refused(CODE_UNREADABLE));
        }
        Ok(entry.preset.clone())
    }

    /// The columns a secret variable reads in the committed mapping. Asked on every read of a page
    /// of rows: the state is the only home of this fact, nothing keeps a copy of it.
    #[must_use]
    pub fn secret_columns(&self) -> BTreeSet<usize> {
        self.state
            .borrow()
            .as_ref()
            .map(|h| exposure::secret_columns(&h.table, &h.decls, &h.current.mapping))
            .unwrap_or_default()
    }

    /// The keys of the variables of the committed mapping's template, in order (the harness).
    #[cfg(test)]
    pub(super) fn variable_keys(&self) -> Vec<String> {
        self.state
            .borrow()
            .as_ref()
            .map(|h| h.decls.iter().map(|d| d.key.clone()).collect())
            .unwrap_or_default()
    }

    /// Forget the mapping (a new file, or the workspace was left).
    pub(super) fn clear(&self) {
        self.epoch.set(self.epoch.get() + 1);
        self.tickets.set(self.tickets.get() + 1);
        *self.state.borrow_mut() = None;
    }

    /// Whether a mapping is held for `table_id` (the answer to a call is stale otherwise).
    #[must_use]
    pub fn holds(&self, table_id: u64) -> bool {
        self.state
            .borrow()
            .as_ref()
            .is_some_and(|h| h.table_id == table_id)
    }

    /// A snapshot of the committed mapping for the plan of `table_id` (step 4): the table, the
    /// variables, the mapping, the typed texts and the copies column. The gate checks the copies
    /// column again. `NotFound` when no mapping is held for that table.
    pub(super) fn plan_input(
        &self,
        table_id: u64,
        range: Option<(u32, Option<u32>)>,
        budget: Budget,
    ) -> Result<PlanInput, ApiError> {
        let state = self.state.borrow();
        let h = state
            .as_ref()
            .filter(|h| h.table_id == table_id)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        Ok(PlanInput {
            table: h.table.clone(),
            decls: Arc::clone(&h.decls),
            mapping: h.current.mapping.clone(),
            ignore: h.current.ignore.clone(),
            defaults: h.defaults.clone(),
            copies_column: h.copies,
            range,
            budget,
            cap: super::exposure::HELD_RECORDS_MAX_BYTES,
        })
    }

    /// The library id of the committed mapping's template (step 4 finds the document with it).
    pub(super) fn template_id(&self) -> Option<String> {
        self.state.borrow().as_ref().map(|h| h.template_id.clone())
    }

    /// Counts every change of the committed state: a plan made across a change is stale.
    pub(super) fn epoch(&self) -> u64 {
        self.epoch.get()
    }

    /// The mapping and the ignore list now, for the preview.
    #[must_use]
    pub fn current_mapping(&self) -> Option<(ColumnMapping, Vec<String>)> {
        self.state
            .borrow()
            .as_ref()
            .map(|h| (h.current.mapping.clone(), h.current.ignore.clone()))
    }

    /// The typed default texts by variable key, for the preview.
    #[must_use]
    pub fn defaults(&self) -> BTreeMap<String, String> {
        let state = self.state.borrow();
        let Some(h) = state.as_ref() else {
            return BTreeMap::new();
        };
        h.defaults
            .iter()
            .filter_map(|(i, t)| h.decls.get(*i).map(|d| (d.key.clone(), t.clone())))
            .collect()
    }

    /// The column used as the number of copies per row, if the person chose one.
    #[must_use]
    pub fn copies_column(&self) -> Option<usize> {
        // Never a column a secret variable reads: no total, minimum or maximum may come from it.
        let state = self.state.borrow();
        let h = state.as_ref()?;
        let c = h.copies?;
        (!exposure_of(h).hidden(c)).then_some(c)
    }

    /// Propose a mapping of `table` to `decls`; `saved` (a saved mapping the person has seen the
    /// differences of) makes the proposal start from it instead.
    ///
    /// The mapping is committed only if no newer proposal was started and nothing was cleared while
    /// the engine worked, and `held` still says the table is the one the job holds (checked in the
    /// same step as the commit).
    ///
    /// # Errors
    /// The engine's error, mapped; `Refused` with the code `not_applicable` when the saved
    /// mapping does not fit this file; `NotFound` when the answer is stale.
    pub(super) async fn propose(
        &self,
        job: Job,
        saved: Option<MappingId>,
        held: &dyn Fn(u64) -> bool,
    ) -> Result<MappingView, ApiError> {
        let Job {
            table_id,
            table,
            decls,
            template_id,
            recognised,
        } = job;
        if decls.len() > MAX_VARIABLES {
            return Err(ApiError::new(ApiErrorKind::Limit));
        }
        let ticket = self.tickets.get() + 1;
        self.tickets.set(ticket);
        let pick = saved.map(|id| self.preset_of(id)).transpose()?;
        let dir = self.store_dir.clone();
        let decls = Arc::new(decls);
        let task_table = table.clone();
        let task_decls = Arc::clone(&decls);
        let task_id = template_id.clone();
        let task_pick = pick.clone();
        let done = tokio::task::spawn_blocking(move || {
            let (presets, _unreadable) = match dir {
                Some(dir) => saved_mappings(&FsPresetStore::new(dir)),
                None => (Vec::new(), 0),
            };
            let proposed = propose_blocking(
                &task_table,
                &task_decls,
                &presets,
                &task_id,
                task_pick.as_deref(),
            )?;
            let applied = task_pick
                .as_deref()
                .and_then(|id| presets.iter().find(|p| p.id == id))
                .map(|p| p.name.clone());
            Ok::<_, DataError>((proposed, applied))
        })
        .await
        .map_err(|_| tokio_failed())?
        .map_err(|e| match e {
            DataError::Mapping(MappingError::Column) if pick.is_some() => {
                refused(CODE_NOT_APPLICABLE)
            }
            other => map_data_error(&other),
        })?;
        let (proposed, applied) = done;
        let recognised = recognised.map(|id| self.id_for(&id, true));
        let mut handle = Handle {
            table_id,
            table,
            decls,
            template_id,
            profile: proposed.profile,
            base: proposed.base,
            choices: BTreeMap::new(),
            ignored: BTreeSet::new(),
            copies: None,
            defaults: BTreeMap::new(),
            applied,
            recognised,
            current: Current::default(),
        };
        let computed = Self::run(handle.inputs())
            .await
            .map_err(|e| map_data_error(&e))?;
        handle.current = computed.current;
        // No newer proposal was started and nothing was cleared while the engine worked, and the
        // table is still the held one: an older answer never replaces a newer one, and a mapping
        // never outlives its table. (An edit that was committed meanwhile is replaced: this
        // proposal started after it began.)
        if self.tickets.get() != ticket || !held(table_id) {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        self.epoch.set(self.epoch.get() + 1);
        *self.state.borrow_mut() = Some(handle);
        Ok(computed.view)
    }

    async fn run(inputs: Inputs) -> Result<Computed, DataError> {
        tokio::task::spawn_blocking(move || compute(&inputs))
            .await
            .map_err(|_| DataError::Io("the task ended".to_owned()))?
    }

    /// Apply the person's edits (see the trait). The batch is atomic: it is computed on a copy of
    /// the committed mapping and committed only if every edit was accepted and nothing else changed
    /// the state meanwhile. An error, a stale answer or a call that is dropped half way leaves the
    /// committed mapping exactly as it was.
    ///
    /// # Errors
    /// `NotFound` without a mapping, or when the state changed while the edits ran; `Limit` for too
    /// many edits; `Refused` for an edit that names something the mapping does not have, a default
    /// for a secret variable, or a locale for a variable with no column.
    pub(super) async fn edit(&self, edits: &[EditView]) -> Result<MappingView, ApiError> {
        if edits.len() > MAX_MAPPING_EDITS {
            return Err(ApiError::new(ApiErrorKind::Limit));
        }
        // The committed mapping stays in its cell while the engine works: the edits are computed on
        // a copy, and the copy is committed only if nothing else changed the state meanwhile.
        let (mut work, epoch) = {
            let state = self.state.borrow();
            let handle = state
                .as_ref()
                .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
            (handle.clone(), self.epoch.get())
        };
        let outcome = Self::edit_with(&mut work, edits).await;
        if self.epoch.get() != epoch {
            // Another change was committed (a proposal, an edit, a clear) while this one ran: its
            // copy is the older one and does not replace the newer state.
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        // A refused batch commits nothing: the copy is dropped with its half-applied edits.
        let view = outcome?;
        self.epoch.set(epoch + 1);
        *self.state.borrow_mut() = Some(work);
        Ok(view)
    }

    async fn edit_with(handle: &mut Handle, edits: &[EditView]) -> Result<MappingView, ApiError> {
        let mut rejected: Option<Rejected> = None;
        for edit in edits {
            let before = Snapshot::of(handle);
            Self::apply_edit(handle, edit)?;
            match Self::run(handle.inputs()).await {
                Ok(computed) => {
                    handle.current = computed.current;
                    rejected = None;
                }
                Err(DataError::Mapping(MappingError::Incompatible)) => {
                    // The column does not fit the variable: the variable stays as it was, and the
                    // answer says which column was refused.
                    before.restore(handle);
                    if let EditView::Bind { variable, column } = edit {
                        let name = exposure_of(handle).name(*column);
                        rejected = Some(Rejected {
                            variable: *variable,
                            column: ColumnPick::new(*column, &name),
                            kind: ProblemKind::IncompatibleType,
                        });
                    }
                }
                Err(other) => {
                    before.restore(handle);
                    return Err(map_data_error(&other));
                }
            }
        }
        let mut computed = Self::run(handle.inputs())
            .await
            .map_err(|e| map_data_error(&e))?;
        handle.current = computed.current.clone();
        computed.view.rejected = rejected;
        Ok(computed.view)
    }

    fn apply_edit(handle: &mut Handle, edit: &EditView) -> Result<(), ApiError> {
        let width = handle.table.width();
        let decl = |i: usize| -> Result<&VariableDecl, ApiError> {
            handle
                .decls
                .get(i)
                .ok_or_else(|| refused(CODE_EDIT_UNKNOWN))
        };
        match edit {
            EditView::Bind { variable, column } | EditView::BindAsText { variable, column } => {
                let d = decl(*variable)?;
                if *column >= width {
                    return Err(refused(CODE_EDIT_UNKNOWN));
                }
                let kind = var_kind(&d.kind);
                if !kind.takes_column() {
                    return Err(refused(CODE_EDIT_UNKNOWN));
                }
                // A variable other than a secret that is bound to a column a secret variable reads
                // is bound as text, always: the engine then does not look at the values to accept
                // or refuse the bind, so the answer says nothing about what the column holds.
                let reads_secret = kind != VarKind::Secret && exposure_of(handle).hidden(*column);
                let as_text = matches!(edit, EditView::BindAsText { .. }) || reads_secret;
                let entry = handle.choices.entry(*variable).or_default();
                // A new column starts from nothing: the engine drops the settings of the old one.
                *entry = Choice {
                    bind: Some(Bind::Column {
                        column: *column,
                        as_text,
                    }),
                    ..Choice::default()
                };
            }
            EditView::Unbind { variable } => {
                decl(*variable)?;
                handle.choices.insert(
                    *variable,
                    Choice {
                        bind: Some(Bind::Nothing),
                        ..Choice::default()
                    },
                );
            }
            EditView::SetLocale { variable, locale } => {
                decl(*variable)?;
                handle.choices.entry(*variable).or_default().locale = Some(locale.map(locale_tag));
            }
            EditView::SetTrim { variable, trim } => {
                decl(*variable)?;
                handle.choices.entry(*variable).or_default().trim = Some(*trim);
            }
            EditView::IgnoreColumn { column } => {
                if *column >= width {
                    return Err(refused(CODE_EDIT_UNKNOWN));
                }
                handle.ignored.insert(*column);
                if handle.copies == Some(*column) {
                    handle.copies = None;
                }
            }
            EditView::UseCopies { column } => match column {
                Some(c) => {
                    if *c >= width {
                        return Err(refused(CODE_EDIT_UNKNOWN));
                    }
                    // The gate checks for a secret first: the refusal does not depend on the values.
                    match exposure_of(handle).copies_check(*c) {
                        CopiesCheck::Secret => return Err(refused(CODE_COPIES_SECRET)),
                        CopiesCheck::NotWholeNumbers => return Err(refused(CODE_EDIT_UNKNOWN)),
                        CopiesCheck::Usable => {}
                    }
                    handle.ignored.remove(c);
                    handle.copies = Some(*c);
                }
                None => {
                    handle.copies = None;
                }
            },
            EditView::SetDefault { variable, text } => {
                let d = decl(*variable)?;
                let kind = var_kind(&d.kind);
                match text {
                    // Taking a default away is always allowed.
                    None => {
                        handle.defaults.remove(variable);
                    }
                    Some(text) => {
                        if kind == VarKind::Secret {
                            return Err(refused(CODE_DEFAULT_REFUSED));
                        }
                        if !kind.takes_column() || kind == VarKind::Image {
                            return Err(refused(CODE_DEFAULT_REFUSED));
                        }
                        view::validate_default(text, kind == VarKind::Multiline)
                            .map_err(|_| refused(CODE_DEFAULT_REFUSED))?;
                        handle.defaults.insert(*variable, text.clone());
                    }
                }
            }
        }
        Ok(())
    }

    /// A page of the file's columns for the picker of `variable`.
    ///
    /// # Errors
    /// `NotFound` without a mapping, `Refused` for a variable the template does not have.
    pub(super) fn picker(
        &self,
        variable: usize,
        query: Option<String>,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<ColumnView>, ApiError> {
        let state = self.state.borrow();
        let handle = state
            .as_ref()
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        let decl = handle
            .decls
            .get(variable)
            .ok_or_else(|| refused(CODE_EDIT_UNKNOWN))?;
        let for_secret = var_kind(&decl.kind) == VarKind::Secret;
        let ex = exposure_of(handle);
        let mut used: HashMap<usize, usize> = HashMap::new();
        for i in 0..handle.decls.len() {
            if let Some(c) = ex.column_of(i) {
                used.entry(c).or_insert(i);
            }
        }
        let duplicates = ex.duplicates();
        // The filter is run on the names the screen shows: a typed filter cannot find a header
        // that is not shown (the header of a column a secret variable reads is its position).
        let needle = query.as_deref().map(str::to_lowercase).unwrap_or_default();
        let mut found: Vec<usize> = (0..ex.width())
            .filter(|c| ex.name_matches(*c, &needle))
            .collect();
        let total = found.len() as u64;
        let start = usize::try_from(from).unwrap_or(usize::MAX).min(found.len());
        found.drain(..start);
        let limit = page.limit().min(DATA_PAGE_CAP) as usize;
        let more = found.len() > limit;
        found.truncate(limit);
        let items: Vec<ColumnView> = found
            .iter()
            .map(|c| {
                // For a secret variable every column is masked and shows no kind (any of them may
                // be bound); for the others, the column a secret reads is.
                let shown = ex.preview(*c, for_secret);
                let hide = for_secret || ex.hidden(*c);
                let mut item = ColumnView::new(
                    *c,
                    &ex.name(*c),
                    ex.kind(*c, for_secret),
                    shown.as_samples(),
                    hide,
                );
                item.used_by = used.get(c).copied();
                item.renamed = duplicates.renamed.contains(c);
                item
            })
            .collect();
        let next = more.then(|| Cursor::new((start + items.len()).to_string()));
        Ok(Page::new(
            items,
            PageRequest::data(page.limit()),
            next,
            Some(total),
        ))
    }

    /// The saved mappings, a page at a time.
    ///
    /// # Errors
    /// `Refused` when the folder of saved mappings cannot be listed at all (not for one damaged
    /// file: that is one `Unreadable` row).
    pub(super) async fn list(
        &self,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<MappingSummary>, ApiError> {
        let Some(store) = self.store() else {
            return Ok(Page::new(Vec::new(), page, None, Some(0)));
        };
        let listed = tokio::task::spawn_blocking(move || store.list())
            .await
            .map_err(|_| tokio_failed())?
            .map_err(|e| map_preset_error(&e))?;
        let template = self.state.borrow().as_ref().map(|h| h.template_id.clone());
        let total = listed.len() as u64;
        let start = usize::try_from(from)
            .unwrap_or(usize::MAX)
            .min(listed.len());
        let limit = page.limit().min(DATA_PAGE_CAP) as usize;
        let mut items = Vec::new();
        for entry in listed.iter().skip(start).take(limit) {
            let readable = entry.error.is_none() && PresetId::new(&entry.id).is_ok();
            let id = self.id_for(&entry.id, readable);
            items.push(if readable {
                MappingSummary::readable(
                    id,
                    &entry.name,
                    u32::try_from(entry.bindings).unwrap_or(u32::MAX),
                    entry.updated.get(..10).unwrap_or(""),
                    template.is_some() && entry.template_id == template,
                )
            } else {
                MappingSummary::unreadable(id)
            });
        }
        let end = start + items.len();
        let next = (end < listed.len()).then(|| Cursor::new(end.to_string()));
        Ok(Page::new(
            items,
            PageRequest::data(page.limit()),
            next,
            Some(total),
        ))
    }

    fn load(&self, id: MappingId) -> Result<MappingPreset, ApiError> {
        let preset = self.preset_of(id)?;
        let store = self
            .store()
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        let id = PresetId::new(&preset).map_err(|e| map_preset_error(&e))?;
        store.load(&id).map_err(|e| {
            let mut mapped = map_preset_error(&e);
            mapped.code = Some(CODE_UNREADABLE);
            mapped
        })
    }

    /// What applying the saved mapping would change.
    ///
    /// # Errors
    /// `NotFound` without a mapping or a saved mapping, `Refused` for an unreadable one.
    pub(super) fn diff(&self, id: MappingId) -> Result<MappingDiff, ApiError> {
        let preset = self.load(id)?;
        let state = self.state.borrow();
        let handle = state
            .as_ref()
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        let ex = exposure_of(handle);
        let mut lines = Vec::new();
        for decl in handle.decls.iter() {
            // A saved mapping holds no binding of a secret, QR or counter variable, and applying
            // one never binds them: they are not part of the differences.
            if !saves_binding(&decl.kind) {
                continue;
            }
            let name = if decl.label.is_empty() {
                decl.key.as_str()
            } else {
                decl.label.as_str()
            };
            let saved = preset
                .mapping
                .bindings
                .iter()
                .find(|b| b.key == decl.key)
                .map(|b| match &b.column {
                    ColumnRef::ByHeader(h) => h.clone(),
                    ColumnRef::Index(n) => format!("column {}", n + 1),
                    _ => String::new(),
                });
            let now = handle
                .current
                .mapping
                .bindings
                .iter()
                .find(|b| b.key == decl.key)
                .and_then(|b| ex.resolve(b))
                .map(|c| ex.name(c));
            if let Some(line) = DiffLine::new(name, saved.as_deref(), now.as_deref()) {
                lines.push(line);
            }
        }
        Ok(MappingDiff::new(lines))
    }

    /// Apply the saved mapping as the new base.
    ///
    /// # Errors
    /// As [`MappingHost::propose`].
    pub(super) async fn apply(
        &self,
        id: MappingId,
        held: &dyn Fn(u64) -> bool,
    ) -> Result<MappingView, ApiError> {
        let (table_id, table, decls, template_id, recognised) = {
            let state = self.state.borrow();
            let h = state
                .as_ref()
                .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
            (
                h.table_id,
                h.table.clone(),
                (*h.decls).clone(),
                h.template_id.clone(),
                h.recognised,
            )
        };
        let recognised = recognised.and_then(|r| {
            self.ids
                .borrow()
                .get(r.index() as usize)
                .map(|e| e.preset.clone())
        });
        let job = Job {
            table_id,
            table,
            decls,
            template_id,
            recognised,
        };
        self.propose(job, Some(id), held).await
    }

    /// Save the mapping now under `name`.
    ///
    /// # Errors
    /// `NotFound` without a mapping, `Refused` with the code `name_refused` for a name that is
    /// not accepted, and the store's error, mapped.
    pub(super) async fn save(&self, name: &str, replace: bool) -> Result<SaveOutcome, ApiError> {
        view::validate_save_name(name).map_err(|_| refused(CODE_NAME_REFUSED))?;
        let store = self
            .store()
            .ok_or_else(|| ApiError::new(ApiErrorKind::Unavailable))?;
        let preset = {
            let state = self.state.borrow();
            let h = state
                .as_ref()
                .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
            let mut preset = MappingPreset::new(id_from_name(name), name.trim());
            let now = now_rfc3339();
            preset.created.clone_from(&now);
            preset.updated = now;
            preset.template = Some(TemplateRef::new(
                h.template_id.clone(),
                Some(variables_digest(&h.decls)),
            ));
            let ex = exposure_of(h);
            let header_mode = h.table.header_mode();
            preset.source.header = header_mode;
            let headers = ex.signature_headers();
            if !headers.is_empty() && header_mode != reyin::data::HeaderMode::Absent {
                preset.signature = Some(Signature::from_headers(&headers));
            }
            // Only what holds no value: no binding of a secret, QR or counter variable, and none
            // that reads a column a secret variable reads (its header may be a value of the file);
            // the "not needed" list loses the headers of such columns too.
            preset.mapping = ColumnMapping::new(
                h.current
                    .mapping
                    .bindings
                    .iter()
                    .filter(|b| {
                        h.decls
                            .iter()
                            .find(|d| d.key == b.key)
                            .is_some_and(|d| saves_binding(&d.kind))
                            && ex.resolve(b).is_none_or(|c| !ex.named_by_position(c))
                    })
                    .cloned()
                    .collect(),
            );
            preset.ignore = ex.without_hidden_names(&h.current.ignore);
            preset
        };
        // A reserved name (a device name such as `con`) is a problem with the name, not the disk.
        let id = PresetId::new(&preset.id).map_err(|_| refused(CODE_NAME_REFUSED))?;
        let preset_id = preset.id.clone();
        // Replacing needs the answer "a mapping with this name exists" for the same name first: a
        // call that skips the question (a script, a bug) is refused.
        if replace && self.asked_replace.borrow().as_deref() != Some(preset_id.as_str()) {
            return Err(refused(CODE_REPLACE_UNASKED));
        }
        let outcome = tokio::task::spawn_blocking(move || {
            if replace {
                // Keep the first save's date when the old file can still be read.
                let mut preset = preset;
                if let Ok(old) = store.load(&id) {
                    preset.created = old.created;
                }
                store.save(&preset).map(|()| SaveOutcome::Saved)
            } else {
                match store.create(&preset) {
                    Ok(()) => Ok(SaveOutcome::Saved),
                    Err(e) if e.code() == reyin::data::codes::PRESET_EXISTS => {
                        let existing = store.load(&id).map_or_else(
                            |_| "a saved mapping that could not be read".to_owned(),
                            |p| p.name,
                        );
                        Ok(SaveOutcome::WouldReplace(
                            reyin_editor_core::screens::display_text(
                                &existing,
                                view::MAX_NAME_CHARS,
                            ),
                        ))
                    }
                    Err(e) => Err(e),
                }
            }
        })
        .await
        .map_err(|_| tokio_failed())?
        .map_err(|e| {
            if e.code() == reyin::data::codes::PRESET_TEXT
                || e.code() == reyin::data::codes::PRESET_ID
            {
                refused(CODE_NAME_REFUSED)
            } else {
                map_preset_error(&e)
            }
        })?;
        *self.asked_replace.borrow_mut() = match &outcome {
            SaveOutcome::WouldReplace(_) => Some(preset_id),
            SaveOutcome::Saved => None,
        };
        Ok(outcome)
    }
}

/// The mask the data store puts in a secret column's cells. Equal to the engine's.
pub const MASK: &str = SAMPLE_MASK;
