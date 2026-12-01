//! Validation, the per-record report and conversion to records (spec C1
//! sections 7 and 8; C1-070 to C1-084, C1-122 to C1-124).
//!
//! [`validate`] and [`map`] are one engine: `map` is `validate` plus the
//! records, so a row is in [`MappedRecords::records`] exactly when its report
//! status is not `Error` (C1 property test (c)). Both are pure functions of
//! their arguments (C1-083), check the [`Budget`](crate::Budget) every 4,096
//! cells and return no partial output when cancelled (C1-092).
//!
//! Values from an external data source are untrusted (MD-16): the default of
//! [`ValidateOptions::untrusted`] is `true`, and then text values obey the
//! rejecting policy of C1-123 and C1-124, image cells must name an asset the
//! caller knows (C1-122), and the output is marked
//! [`MappedRecords::untrusted_values`]. This crate only validates and
//! converts: it never neutralises printer-language characters (the driver
//! crates do) and never changes a value except by an explicit `trim`, the
//! case of a matched `Choice` option and the lower-casing of an image hash.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use reyin_model::label::{VariableDecl, VariableKind};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::budget::{Budget, BudgetClock};
use crate::charpolicy::scan;
use crate::convert::{ChoiceIndex, ChoiceMatch, image_reference, number_value};
use crate::error::{DataError, MappingError, codes};
use crate::locale::LocaleTag;
use crate::mapping::{CellKind, Charset, ColumnMapping, ColumnResolver};
use crate::normalize::{Normalized, hex};
use crate::preset::mapping_canonical_bytes;
use crate::profile::{InferOptions, sample_indices};
use crate::propose::MAX_VARIABLES;
use crate::report::{ColumnFinding, DataReport, Issue, RecordReport, RecordStatus, UnboundColumn};
use crate::table::{
    Diagnostic, HeaderDecision, LimitKind, Row, RowOrigin, Severity, SourceInfo, SourceKind, Table,
};
use crate::typing::{TypeTarget, Typed, TypingError, TypingOptions, parse_cell};

/// One converted row, identical to `reyin_templates::Record`.
pub type Record = serde_json::Map<String, Value>;

/// Default effective `max_len` of a text value of an untrusted source (C1-123).
pub const DEFAULT_UNTRUSTED_MAX_LEN: u32 = 256;
/// Ceiling of the effective `max_len` of a text value of an untrusted source (C1-123).
pub const UNTRUSTED_MAX_LEN_CEILING: u32 = 1_024;
/// Ceiling of `max_issues_per_record` (C1-093).
pub const MAX_ISSUES_PER_RECORD_CEILING: usize = 100;
/// Ceiling of `max_issues_total` (C1-093).
pub const MAX_ISSUES_TOTAL_CEILING: usize = 100_000;
/// Above this many rows the duplicate check is skipped with a diagnostic (C1-076).
pub const DUPLICATE_CHECK_MAX_ROWS: usize = 1_000_000;
/// Values longer than this many characters can be flagged as outliers (C1-074).
pub const OUTLIER_MIN_CHARS: u64 = 64;
/// Rows sampled for the column median of `W-REC-OUTLIER-LENGTH`.
const MEDIAN_SAMPLE: usize = 10_000;

/// The assets the caller already holds, for `Image` variables (C1-122).
///
/// A reference is the full text `sha256:` plus 64 lower-case hex digits.
pub trait AssetIndex: fmt::Debug + Send + Sync {
    /// Whether the asset exists in the local asset store.
    fn contains(&self, reference: &str) -> bool;
}

impl AssetIndex for BTreeSet<String> {
    fn contains(&self, reference: &str) -> bool {
        BTreeSet::contains(self, reference)
    }
}

impl AssetIndex for HashSet<String> {
    fn contains(&self, reference: &str) -> bool {
        HashSet::contains(self, reference)
    }
}

/// The layout hint the batch layer supplies for one variable (C1-074).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FitHint {
    /// Characters that fit the element without shrinking.
    pub max_chars: u32,
}

impl FitHint {
    /// A hint of `max_chars` characters.
    #[must_use]
    pub const fn new(max_chars: u32) -> Self {
        Self { max_chars }
    }
}

/// Options of [`validate`] and [`map`] (C1 section 2.6).
///
/// The default is the safe one: an **untrusted** source. Set `untrusted` to
/// false only for values a person typed in the editor (BAT-62); a data file is
/// never such a source.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ValidateOptions {
    /// The file's default locale; `None` means none declared (RR-08).
    pub locale: Option<LocaleTag>,
    /// Two-digit years up to this value mean 20yy, above it 19yy; `None` makes
    /// a two-digit year `E-DATE-YEAR2` (F1-072).
    pub year_pivot: Option<u8>,
    /// Variable keys whose values must be unique (`W-REC-DUPLICATE`, C1-076).
    pub unique_keys: Vec<String>,
    /// Layout hints by variable key (C1-074).
    pub fit_hints: BTreeMap<String, FitHint>,
    /// Issues listed per record (default 20, ceiling 100, at least 1).
    pub max_issues_per_record: usize,
    /// Issues listed in all (default 10,000, ceiling 100,000). Counting never stops.
    pub max_issues_total: usize,
    /// The target language is ZPL: `^` and `~` are flagged (F1-086).
    pub target_zpl: bool,
    /// The values come from an external source (default true, MD-16): C1-122
    /// to C1-124 are enforced and the output is marked untrusted.
    pub untrusted: bool,
    /// Effective `max_len` of a text variable that declares none, for an
    /// untrusted source (default 256, clamped to 1,024; C1-123).
    pub default_max_len: u32,
    /// Assets an `Image` cell may name (C1-122). With `None`, an untrusted
    /// source has no known asset, so every non-empty image cell is `E-REC-IMAGE`.
    pub known_images: Option<Arc<dyn AssetIndex>>,
    /// Headers the caller marked "not needed": not reported as unmapped.
    pub ignore: Vec<String>,
    /// Cancellation and wall time (C1-092).
    pub budget: Budget,
}

impl Default for ValidateOptions {
    fn default() -> Self {
        Self {
            locale: None,
            year_pivot: None,
            unique_keys: Vec::new(),
            fit_hints: BTreeMap::new(),
            max_issues_per_record: 20,
            max_issues_total: 10_000,
            target_zpl: false,
            untrusted: true,
            default_max_len: DEFAULT_UNTRUSTED_MAX_LEN,
            known_images: None,
            ignore: Vec::new(),
            budget: Budget::default(),
        }
    }
}

/// The records of a table and everything the batch layer needs about them
/// (C1 section 2.6, C1-080 to C1-084).
///
/// Every row of the table is in exactly one of `records` or `skipped`. `Debug`
/// prints counts only: the records may hold `Secret` values.
#[derive(Clone)]
#[non_exhaustive]
pub struct MappedRecords {
    /// The rows without an error, in input order.
    pub records: Vec<Record>,
    /// The origin of each record: `rows[i]` belongs to `records[i]`.
    pub rows: Vec<RowOrigin>,
    /// The rows with an error, in input order, with their issues.
    pub skipped: Vec<RecordReport>,
    /// The full report (also what [`validate`] returns).
    pub report: DataReport,
    /// Some row holds a non-empty value for a `Secret` variable (C1-082):
    /// the batch is not resumable.
    pub contains_secrets: bool,
    /// The values came from an external source (MD-16): the batch sets
    /// `untrusted_values` for every chunk (BAT-62).
    pub untrusted_values: bool,
    /// The table's header decision (feeds BAT-36).
    pub header_decision: HeaderDecision,
    /// The table's source description, with `sha256` (feeds `source_sha256`).
    pub source: SourceInfo,
    /// Lower hex SHA-256 of the canonical mapping JSON (bindings in key order).
    pub mapping_sha256: String,
}

impl fmt::Debug for MappedRecords {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedRecords")
            .field(
                "records",
                &format_args!("{} (values redacted)", self.records.len()),
            )
            .field("skipped", &self.skipped.len())
            .field("contains_secrets", &self.contains_secrets)
            .field("untrusted_values", &self.untrusted_values)
            .field("mapping_sha256", &self.mapping_sha256)
            .finish_non_exhaustive()
    }
}

impl MappedRecords {
    /// The valid records with their origins, in input order.
    pub fn valid_records(&self) -> impl Iterator<Item = (&RowOrigin, &Record)> {
        self.rows.iter().zip(self.records.iter())
    }
}

/// Validate every row against the mapping and the declarations, without
/// stopping at the first bad row (C1-070). Row problems are in the report; the
/// error value is for problems of the call itself (a mapping that does not
/// fit the table or the declarations, cancellation, a timeout).
///
/// ```
/// use reyin_data::{ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, SourceInfo,
///     TableBuilder, ValidateOptions, validate};
/// use reyin_model::label::{VariableDecl, VariableKind};
///
/// let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
/// b.headers(["name", "qty"])?;
/// b.push_text_row(2, ["Widget", "4"])?;
/// b.push_text_row(3, ["Gadget", "four"])?;
/// let table = b.finish();
/// let decl = |k: &str, kind| VariableDecl { key: k.into(), kind, label: k.into(), required: false, default: None };
/// let decls = [
///     decl("name", VariableKind::Text { max_len: None }),
///     decl("qty", VariableKind::Number { pattern: None }),
/// ];
/// let mapping = ColumnMapping::new(vec![
///     ColumnBinding::new("name", ColumnRef::ByHeader("name".into())),
///     ColumnBinding::new("qty", ColumnRef::ByHeader("qty".into())),
/// ]);
/// let report = validate(&table, &mapping, &decls, &ValidateOptions::default())?;
/// assert_eq!((report.valid, report.with_errors), (1, 1));
/// assert_eq!(report.records[0].row_no, 2);
/// assert_eq!(report.records[0].issues[0].code, "E-NUM-FORMAT");
/// # Ok::<(), reyin_data::DataError>(())
/// ```
///
/// # Errors
/// `E-MAP-UNKNOWN-KEY`, `E-MAP-DUPLICATE-KEY`, `E-MAP-COLUMN`,
/// `E-MAP-KIND-CONFLICT` and `E-MAP-UNMAPPABLE` for a mapping that cannot be
/// applied (C1-044, C1-047, section 5.1), `TooLarge` for more than 512
/// variables or bindings, `Cancelled` or `Timeout` from the budget.
pub fn validate(
    table: &Table,
    mapping: &ColumnMapping,
    decls: &[VariableDecl],
    opts: &ValidateOptions,
) -> Result<DataReport, DataError> {
    Ok(run(table, mapping, decls, opts, false)?.report)
}

/// Convert the rows without an error to records (C1-080 to C1-084); the rows
/// with an error go to `skipped`. The same engine and the same report as
/// [`validate`]. Empty optional cells become JSON `null` so that declaration
/// defaults apply at resolve; a column with no binding contributes no key.
///
/// ```
/// use reyin_data::{ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, SourceInfo,
///     TableBuilder, ValidateOptions, map};
/// use reyin_model::label::{VariableDecl, VariableKind};
///
/// let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
/// b.headers(["qty"])?;
/// b.push_text_row(2, ["4"])?;
/// b.push_text_row(3, ["x"])?;
/// let table = b.finish();
/// let decls = [VariableDecl { key: "qty".into(), kind: VariableKind::Number { pattern: None },
///     label: "Qty".into(), required: false, default: None }];
/// let mapping = ColumnMapping::new(vec![ColumnBinding::new("qty", ColumnRef::ByHeader("qty".into()))]);
/// let out = map(&table, &mapping, &decls, &ValidateOptions::default())?;
/// assert_eq!(out.records.len(), 1);
/// assert_eq!(out.records[0]["qty"], 4);
/// assert_eq!(out.rows[0].row_no(), 1);
/// assert_eq!(out.skipped[0].row_no, 2);
/// assert!(out.untrusted_values); // the safe default (MD-16)
/// # Ok::<(), reyin_data::DataError>(())
/// ```
///
/// # Errors
/// As [`validate`].
pub fn map(
    table: &Table,
    mapping: &ColumnMapping,
    decls: &[VariableDecl],
    opts: &ValidateOptions,
) -> Result<MappedRecords, DataError> {
    let r = run(table, mapping, decls, opts, true)?;
    let digest = Sha256::digest(mapping_canonical_bytes(mapping));
    Ok(MappedRecords {
        records: r.records,
        rows: r.rows,
        skipped: r.skipped,
        report: r.report,
        contains_secrets: r.contains_secrets,
        untrusted_values: opts.untrusted,
        header_decision: table.header_decision,
        source: table.source.clone(),
        mapping_sha256: hex(&digest),
    })
}

// ---- the engine -----------------------------------------------------------

struct Run {
    report: DataReport,
    records: Vec<Record>,
    rows: Vec<RowOrigin>,
    skipped: Vec<RecordReport>,
    contains_secrets: bool,
}

/// How a binding converts its cell.
enum Conv<'a> {
    Text {
        multiline: bool,
    },
    Secret,
    Number,
    Boolean,
    Date,
    Choice {
        options: &'a [String],
        index: ChoiceIndex<'a>,
    },
    Image,
}

struct Binding<'a> {
    key: &'a str,
    column: usize,
    conv: Conv<'a>,
    typing: TypingOptions,
    trim: bool,
    /// Required, with no usable default: an empty cell is an error.
    required: bool,
    /// The allow list to enforce (untrusted sources only).
    charset: Option<Charset>,
    /// The effective `max_len` of a text value.
    max_len: Option<u32>,
    /// The declaration has its own `max_len`.
    own_max: bool,
    fit: Option<u32>,
    median: Option<u64>,
    unique: bool,
    secret: bool,
}

/// Checks the budget every 4,096 units of work (a cell is one unit, plus one
/// per KiB of its text), so that huge cells cannot stretch the interval.
struct Ticker {
    clock: BudgetClock,
    units: u64,
    next: u64,
}

impl Ticker {
    fn new(budget: &Budget) -> Result<Self, DataError> {
        let clock = budget.start();
        clock.check()?;
        Ok(Self {
            clock,
            units: 0,
            next: 4096,
        })
    }

    fn add(&mut self, n: u64) -> Result<(), DataError> {
        self.units = self.units.saturating_add(n);
        if self.units >= self.next {
            self.clock.check()?;
            self.next = self.units.saturating_add(4096);
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), DataError> {
        self.clock.check()
    }
}

/// The issues of the row being processed.
struct RowAcc<'r> {
    issues: Vec<Issue>,
    cap: usize,
    has_error: bool,
    has_warning: bool,
    listed_error: bool,
    by_code: &'r mut BTreeMap<String, u64>,
}

impl RowAcc<'_> {
    fn push(&mut self, issue: Issue) {
        let error = issue.severity == Severity::Error;
        if error {
            self.has_error = true;
        } else {
            self.has_warning = true;
        }
        match self.by_code.get_mut(issue.code.as_str()) {
            Some(n) => *n = n.saturating_add(1),
            None => {
                self.by_code.insert(issue.code.clone(), 1);
            }
        }
        if self.issues.len() < self.cap {
            self.listed_error |= error;
            self.issues.push(issue);
        } else if error && !self.listed_error {
            // The listing is full of warnings: an error row always lists an error.
            if let Some(last) = self.issues.last_mut() {
                *last = issue;
            }
            self.listed_error = true;
        }
    }
}

fn clip_code(code: &str) -> String {
    code.chars().take(40).collect()
}

fn effective_options(opts: &ValidateOptions) -> (usize, usize, u32) {
    (
        opts.max_issues_per_record
            .clamp(1, MAX_ISSUES_PER_RECORD_CEILING),
        opts.max_issues_total.min(MAX_ISSUES_TOTAL_CEILING),
        opts.default_max_len.clamp(1, UNTRUSTED_MAX_LEN_CEILING),
    )
}

fn too_large(limit: usize) -> DataError {
    DataError::TooLarge {
        what: LimitKind::Columns,
        limit: limit as u64,
        format: None,
        row_no: None,
    }
}

fn has_no_default(decl: &VariableDecl) -> bool {
    matches!(decl.default, None | Some(Value::Null))
}

/// Resolve the mapping against the table and the declarations (C1-044,
/// C1-047): everything that makes the whole call meaningless fails here.
fn bind<'a>(
    table: &Table,
    mapping: &'a ColumnMapping,
    decls: &'a [VariableDecl],
    opts: &ValidateOptions,
    default_max_len: u32,
) -> Result<Vec<Binding<'a>>, DataError> {
    if decls.len() > MAX_VARIABLES {
        return Err(too_large(MAX_VARIABLES));
    }
    if mapping.bindings.len() > MAX_VARIABLES {
        return Err(too_large(MAX_VARIABLES));
    }
    // The first declaration of a key wins, as in `propose`.
    let mut by_key: HashMap<&str, &VariableDecl> = HashMap::with_capacity(decls.len());
    for d in decls {
        by_key.entry(d.key.as_str()).or_insert(d);
    }
    let resolver = ColumnResolver::new(table);
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::with_capacity(mapping.bindings.len());
    for b in &mapping.bindings {
        if !seen.insert(b.key.as_str()) {
            return Err(MappingError::DuplicateKey.into());
        }
        let decl = by_key
            .get(b.key.as_str())
            .copied()
            .ok_or(MappingError::UnknownKey)?;
        // `Counter` and `Qr` are not fed from a text column (section 5.1).
        let derived = CellKind::for_variable(&decl.kind).ok_or(MappingError::Unmappable)?;
        if b.kind.is_some_and(|k| k != derived) {
            return Err(MappingError::KindConflict.into());
        }
        let column = resolver.resolve(b)?.column;
        let locale = b.locale.or(opts.locale);
        let typing = TypingOptions {
            locale,
            year_pivot: opts.year_pivot,
            max_issues: 0,
            ..TypingOptions::default()
        };
        let (conv, own_max, max_len) = match &decl.kind {
            VariableKind::Text { max_len } => (Conv::Text { multiline: false }, *max_len, *max_len),
            VariableKind::Multiline { max_len } => {
                (Conv::Text { multiline: true }, *max_len, *max_len)
            }
            VariableKind::Number { .. } => (Conv::Number, None, None),
            VariableKind::Date { .. } => (Conv::Date, None, None),
            VariableKind::Boolean => (Conv::Boolean, None, None),
            VariableKind::Choice { options } => (
                Conv::Choice {
                    options,
                    index: ChoiceIndex::new(options),
                },
                None,
                None,
            ),
            VariableKind::Image => (Conv::Image, None, None),
            VariableKind::Secret { .. } => (Conv::Secret, None, None),
            _ => return Err(MappingError::Unmappable.into()),
        };
        let is_text = matches!(conv, Conv::Text { .. });
        // C1-123: an untrusted text value always has a bound, never above the ceiling.
        let max_len = if opts.untrusted && is_text {
            Some(
                max_len
                    .unwrap_or(default_max_len)
                    .min(UNTRUSTED_MAX_LEN_CEILING),
            )
        } else {
            max_len
        };
        let enforce_charset = opts.untrusted && matches!(conv, Conv::Text { .. } | Conv::Secret);
        out.push(Binding {
            key: b.key.as_str(),
            column,
            typing,
            trim: b.trim,
            required: decl.required && has_no_default(decl),
            charset: enforce_charset.then(|| b.charset.unwrap_or(Charset::AnyPrintable)),
            max_len,
            own_max: own_max.is_some(),
            fit: opts.fit_hints.get(&b.key).map(|h| h.max_chars),
            median: None,
            unique: false,
            secret: matches!(conv, Conv::Secret),
            conv,
        });
    }
    for k in &opts.unique_keys {
        let Some(b) = out.iter_mut().find(|b| b.key == k.as_str()) else {
            return Err(MappingError::UnknownKey.into());
        };
        b.unique = true;
    }
    Ok(out)
}

fn cell_of(row: &Row, column: usize) -> (&str, SourceKind) {
    row.cells
        .get(column)
        .map_or(("", SourceKind::Empty), |c| (c.text.as_str(), c.kind))
}

fn mapped_text<'t>(b: &Binding<'_>, row: &'t Row) -> &'t str {
    let text = cell_of(row, b.column).0;
    if b.trim { text.trim() } else { text }
}

/// The median character length of a column over the deterministic sample of
/// its non-empty cells (the lower median; C1-074).
fn column_median(
    table: &Table,
    b: &Binding<'_>,
    ticker: &mut Ticker,
) -> Result<Option<u64>, DataError> {
    let mut lens: Vec<u64> = Vec::new();
    for r in sample_indices(table.rows.len(), MEDIAN_SAMPLE) {
        let text = mapped_text(b, &table.rows[r]);
        ticker.add(1 + text.len() as u64 / 1024)?;
        if !text.is_empty() {
            lens.push(text.chars().count() as u64);
        }
    }
    if lens.is_empty() {
        return Ok(None);
    }
    let mid = (lens.len() - 1) / 2;
    let (_, m, _) = lens.select_nth_unstable(mid);
    Ok(Some(*m))
}

struct Ctx<'o> {
    untrusted: bool,
    zpl: bool,
    known_images: Option<&'o dyn AssetIndex>,
}

fn issue_for(b: &Binding<'_>, code: &str, severity: Severity) -> Issue {
    let mut i = Issue::new(code, severity);
    i.key = Some(b.key.to_owned());
    i.column = Some(b.column);
    i
}

/// A value-free detail; never set for a `Secret` key (C1-077).
fn with_detail(b: &Binding<'_>, mut i: Issue, detail: String) -> Issue {
    if !b.secret {
        i.detail = Some(detail);
    }
    i
}

/// Convert one non-empty value. `Some` is the JSON value; `None` means an
/// error issue was pushed.
#[allow(clippy::too_many_lines)]
fn convert_cell(
    b: &Binding<'_>,
    text: &str,
    kind: SourceKind,
    ctx: &Ctx<'_>,
    acc: &mut RowAcc<'_>,
    locale_required: &mut Option<(u64, u64)>,
    row_no: u64,
) -> Option<Value> {
    let err = |code: &str| issue_for(b, code, Severity::Error);
    match &b.conv {
        Conv::Text { multiline } => text_value(b, text, *multiline, ctx, acc),
        Conv::Secret => text_value(b, text, false, ctx, acc),
        Conv::Number => match parse_cell(text, kind, TypeTarget::Number, &b.typing) {
            Ok(p) => {
                if let Some(w) = p.warning {
                    acc.push(issue_for(b, w, Severity::Warning));
                }
                let v = number_value(&p.value);
                if v.is_none() {
                    acc.push(err(codes::NUM_FORMAT));
                }
                v
            }
            Err(e) => typing_failure(b, e, acc, locale_required, row_no),
        },
        Conv::Boolean => match parse_cell(text, kind, TypeTarget::Boolean, &b.typing) {
            Ok(p) => match p.value {
                Typed::Boolean(v) => Some(Value::Bool(v)),
                _ => {
                    acc.push(err(codes::BOOL_FORMAT));
                    None
                }
            },
            Err(e) => typing_failure(b, e, acc, locale_required, row_no),
        },
        Conv::Date => match parse_cell(text, kind, TypeTarget::Date, &b.typing) {
            Ok(p) => match p.value {
                Typed::Date(s) | Typed::DateTime(s) => Some(Value::String(s)),
                _ => {
                    acc.push(err(codes::DATE_FORMAT));
                    None
                }
            },
            Err(e) => typing_failure(b, e, acc, locale_required, row_no),
        },
        Conv::Choice { options, index } => match index.lookup(text) {
            ChoiceMatch::Exact(i) => options.get(i).map(|o| Value::String(o.clone())),
            ChoiceMatch::Folded(i) => {
                acc.push(issue_for(b, codes::W_REC_CHOICE_CASE, Severity::Warning));
                options.get(i).map(|o| Value::String(o.clone()))
            }
            ChoiceMatch::None | ChoiceMatch::Ambiguous => {
                acc.push(err(codes::REC_CHOICE));
                None
            }
        },
        Conv::Image => {
            // A path, a URL or any other text is never an image (C1-122).
            let known = image_reference(text).filter(|r| match (ctx.known_images, ctx.untrusted) {
                (Some(index), _) => index.contains(r),
                (None, true) => false,
                (None, false) => true,
            });
            match known {
                Some(r) => Some(Value::String(r)),
                None => {
                    acc.push(err(codes::REC_IMAGE));
                    None
                }
            }
        }
    }
}

fn typing_failure(
    b: &Binding<'_>,
    e: TypingError,
    acc: &mut RowAcc<'_>,
    locale_required: &mut Option<(u64, u64)>,
    row_no: u64,
) -> Option<Value> {
    if matches!(e, TypingError::LocaleRequired) {
        // One finding for the column; the row still cannot be converted (C1-071).
        let (cells, _) = locale_required.get_or_insert((0, row_no));
        *cells = cells.saturating_add(1);
    }
    acc.push(issue_for(b, e.code(), Severity::Error));
    None
}

/// Text and secret values: the character policy, the length rules and the
/// flags of C1-073 and C1-074.
fn text_value(
    b: &Binding<'_>,
    text: &str,
    multiline: bool,
    ctx: &Ctx<'_>,
    acc: &mut RowAcc<'_>,
) -> Option<Value> {
    let sc = scan(text, multiline, ctx.zpl, b.charset);
    let flag = |acc: &mut RowAcc<'_>, code: &str, n: u32| {
        let mut i = issue_for(b, code, Severity::Warning);
        i.count = n;
        acc.push(i);
    };
    if sc.control > 0 {
        flag(acc, codes::W_CHAR_CONTROL, sc.control);
    }
    if sc.bidi > 0 {
        flag(acc, codes::W_CHAR_BIDI, sc.bidi);
    }
    if sc.zero_width > 0 {
        flag(acc, codes::W_CHAR_ZWNBSP, sc.zero_width);
    }
    if sc.printer > 0 {
        let mut i = issue_for(b, codes::W_CHAR_PRINTER, Severity::Warning);
        i.count = sc.printer;
        if let (false, Some(d)) = (b.secret, sc.printer_detail()) {
            i.detail = Some(d);
        }
        acc.push(i);
    }
    let mut ok = true;
    if ctx.untrusted
        && let Some((step, n)) = sc.rejection()
    {
        let mut i = with_detail(
            b,
            issue_for(b, codes::REC_CHARSET, Severity::Error),
            step.to_owned(),
        );
        i.count = n;
        acc.push(i);
        ok = false;
    }
    if !ctx.untrusted && !multiline && !b.secret && sc.line_breaks > 0 {
        acc.push(issue_for(b, codes::W_REC_NEWLINE, Severity::Warning));
    }
    if !b.secret {
        let chars = text.chars().count() as u64;
        if let Some(max) = b.max_len {
            let max = u64::from(max);
            if chars > max {
                acc.push(with_detail(
                    b,
                    issue_for(b, codes::REC_MAXLEN, Severity::Error),
                    format!("{chars}/{max}"),
                ));
                ok = false;
            } else if chars.saturating_mul(100) > max.saturating_mul(80) {
                acc.push(with_detail(
                    b,
                    issue_for(b, codes::W_REC_NEAR_LIMIT, Severity::Warning),
                    format!("{chars}/{max}"),
                ));
            }
        }
        if let Some(fit) = b.fit
            && chars > u64::from(fit)
        {
            acc.push(with_detail(
                b,
                issue_for(b, codes::W_REC_FIT_RISK, Severity::Warning),
                format!("{chars}/{fit}"),
            ));
        }
        if !b.own_max
            && chars > OUTLIER_MIN_CHARS
            && b.median.is_some_and(|m| chars > m.saturating_mul(3))
        {
            acc.push(with_detail(
                b,
                issue_for(b, codes::W_REC_OUTLIER_LENGTH, Severity::Warning),
                format!("{chars}"),
            ));
        }
    }
    ok.then(|| Value::String(text.to_owned()))
}

#[allow(clippy::too_many_lines)]
fn run(
    table: &Table,
    mapping: &ColumnMapping,
    decls: &[VariableDecl],
    opts: &ValidateOptions,
    want_records: bool,
) -> Result<Run, DataError> {
    let (per_record, total, default_max_len) = effective_options(opts);
    let mut bindings = bind(table, mapping, decls, opts, default_max_len)?;
    let mut ticker = Ticker::new(&opts.budget)?;

    // The column medians of the outlier warning (only where the declaration
    // has no `max_len`).
    for b in &mut bindings {
        if matches!(b.conv, Conv::Text { .. }) && !b.own_max {
            let m = column_median(table, b, &mut ticker)?;
            b.median = m;
        }
    }

    let ctx = Ctx {
        untrusted: opts.untrusted,
        zpl: opts.target_zpl,
        known_images: opts.known_images.as_deref(),
    };
    let mut report = DataReport {
        rows: table.rows.len() as u64,
        ..DataReport::default()
    };
    let mut by_code: BTreeMap<String, u64> = BTreeMap::new();
    let mut records: Vec<Record> = Vec::new();
    let mut rows: Vec<RowOrigin> = Vec::new();
    let mut skipped: Vec<RecordReport> = Vec::new();
    let mut contains_secrets = false;
    let mut locale_required: Vec<Option<(u64, u64)>> = vec![None; bindings.len()];
    let mut listed = 0usize;

    let dup_enabled = table.rows.len() <= DUPLICATE_CHECK_MAX_ROWS;
    if !dup_enabled && bindings.iter().any(|b| b.unique) {
        let mut d = Diagnostic::new(codes::W_REC_DUPLICATE_SKIPPED, Severity::Warning, None);
        d.count = table.rows.len() as u64;
        report.table_diagnostics.push(d);
    }
    // Borrowed from the table: no copy of the text, no hash collisions to verify.
    let mut seen: Vec<HashMap<&str, u64>> = bindings.iter().map(|_| HashMap::new()).collect();
    let mut vals: Vec<(&str, Value)> = Vec::with_capacity(bindings.len());

    for row in &table.rows {
        ticker.add(1)?;
        let row_no = row.origin.row_no();
        let mut acc = RowAcc {
            issues: Vec::new(),
            cap: per_record,
            has_error: false,
            has_warning: false,
            listed_error: false,
            by_code: &mut by_code,
        };
        // Reader-level problems of the row (C1-006): never dropped.
        for d in &row.issues {
            let mut i = Issue::new(&clip_code(&d.code), d.severity);
            i.count = u32::try_from(d.count).unwrap_or(u32::MAX).max(1);
            acc.push(i);
        }
        vals.clear();
        for (bi, b) in bindings.iter().enumerate() {
            let (raw, kind) = cell_of(row, b.column);
            ticker.add(1 + raw.len() as u64 / 1024)?;
            let text = if b.trim { raw.trim() } else { raw };
            let is_text = matches!(b.conv, Conv::Text { .. } | Conv::Secret);
            // A required text cell of whitespace only is empty for the required
            // check (the value is never changed): it must not print blank.
            if is_text && b.required && !text.is_empty() && text.trim().is_empty() {
                acc.push(issue_for(b, codes::REC_REQUIRED_EMPTY, Severity::Error));
                continue;
            }
            if is_text && !b.trim && !text.is_empty() && text.len() != text.trim().len() {
                acc.push(issue_for(b, codes::W_REC_WHITESPACE, Severity::Warning));
            }
            if text.is_empty() {
                if b.required {
                    acc.push(issue_for(b, codes::REC_REQUIRED_EMPTY, Severity::Error));
                } else if want_records {
                    vals.push((b.key, Value::Null));
                }
                continue;
            }
            if b.secret {
                contains_secrets = true;
            }
            if b.unique && dup_enabled {
                match seen[bi].get(text) {
                    Some(first) => {
                        let first = *first;
                        acc.push(with_detail(
                            b,
                            issue_for(b, codes::W_REC_DUPLICATE, Severity::Warning),
                            format!("first at row {first}"),
                        ));
                    }
                    None => {
                        seen[bi].insert(text, row_no);
                    }
                }
            }
            let value = convert_cell(
                b,
                text,
                kind,
                &ctx,
                &mut acc,
                &mut locale_required[bi],
                row_no,
            );
            if let (true, Some(v)) = (want_records, value) {
                vals.push((b.key, v));
            }
        }

        let RowAcc {
            issues,
            has_error,
            has_warning,
            ..
        } = acc;
        if has_error {
            report.with_errors += 1;
        } else if has_warning {
            report.with_warnings += 1;
        } else {
            report.valid += 1;
        }
        if has_error {
            let n = issues.len();
            let kept = if n <= total.saturating_sub(listed) {
                issues
            } else {
                // An error row always lists its first error (C1-078).
                report.truncated = true;
                issues
                    .into_iter()
                    .filter(|i| i.severity == Severity::Error)
                    .take(1)
                    .collect()
            };
            listed = listed.saturating_add(kept.len());
            let rr = RecordReport {
                index: row.origin.index,
                row_no,
                origin: row.origin.clone(),
                status: RecordStatus::Error,
                issues: kept,
            };
            if want_records {
                skipped.push(rr.clone());
            }
            report.records.push(rr);
        } else {
            if has_warning {
                if issues.len() <= total.saturating_sub(listed) {
                    listed = listed.saturating_add(issues.len());
                    report.records.push(RecordReport {
                        index: row.origin.index,
                        row_no,
                        origin: row.origin.clone(),
                        status: RecordStatus::Warning,
                        issues,
                    });
                } else {
                    report.truncated = true;
                }
            }
            if want_records {
                let mut rec = Record::new();
                for (k, v) in vals.drain(..) {
                    rec.insert(k.to_owned(), v);
                }
                records.push(rec);
                rows.push(row.origin.clone());
            }
        }
    }
    ticker.finish()?;

    report.by_code = by_code;
    for (bi, b) in bindings.iter().enumerate() {
        if let Some((cells, first_row_no)) = locale_required[bi] {
            report.columns.push(ColumnFinding {
                key: b.key.to_owned(),
                column: b.column,
                code: codes::LOCALE_REQUIRED.to_owned(),
                severity: Severity::Error,
                cells,
                first_row_no,
            });
        }
    }
    report
        .table_diagnostics
        .extend(table.diagnostics.iter().cloned());
    report.missing_required = missing_required(decls, &bindings);
    report.unmapped_columns = unmapped_columns(table, &bindings, opts, ticker.clock.remaining())?;
    Ok(Run {
        report,
        records,
        rows,
        skipped,
        contains_secrets,
    })
}

/// Required variables nothing feeds and that have no default (C1-046), in
/// declaration order. A `Counter` is assigned by the engine and never listed;
/// a required `Qr` can never be fed from a column and is listed.
fn missing_required(decls: &[VariableDecl], bindings: &[Binding<'_>]) -> Vec<String> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for d in decls {
        if !seen.insert(d.key.as_str()) {
            continue;
        }
        if d.required
            && has_no_default(d)
            && !matches!(d.kind, VariableKind::Counter { .. })
            && !bindings.iter().any(|b| b.key == d.key)
        {
            out.push(d.key.clone());
        }
    }
    out
}

/// Columns no binding reads and the caller did not ignore (C1-046).
fn unmapped_columns(
    table: &Table,
    bindings: &[Binding<'_>],
    opts: &ValidateOptions,
    budget: Budget,
) -> Result<Vec<UnboundColumn>, DataError> {
    let width = table.width();
    let bound: HashSet<usize> = bindings.iter().map(|b| b.column).collect();
    if (0..width).all(|c| bound.contains(&c)) {
        return Ok(Vec::new());
    }
    let ignore: HashSet<String> = opts
        .ignore
        .iter()
        .map(|h| Normalized::new(h).spaced)
        .filter(|s| !s.is_empty())
        .collect();
    let infer = InferOptions {
        include_samples: false,
        budget,
        ..InferOptions::default()
    };
    let profile = table.profile(&infer)?;
    Ok(profile
        .columns
        .into_iter()
        .filter(|c| !bound.contains(&c.index))
        .filter(|c| !ignore.contains(&Normalized::new(&c.header).spaced))
        .map(|c| UnboundColumn {
            column: c.index,
            header: c.header,
            inferred: c.inferred,
        })
        .collect())
}
