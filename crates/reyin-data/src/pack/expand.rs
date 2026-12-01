//! Expanding a pack over grouped rows into plan instances (LP1 sections 4 and 5).
//!
//! [`expand`] implements LP-102 to LP-106, LP-201 and LP-202 on the C1
//! [`map`](crate::map) engine, and is the only place that counts entries,
//! prints and bytes. The order of the checks for one instance is the order of
//! LP-200: `include`, the group-conflict check of the surviving instances,
//! copies, then mapping; limits are checked as running totals after every
//! instance, before the next instance is built.
//!
//! Safety properties: no record is built until the totals of the whole member
//! have passed their limits; the mini table that feeds `map` is built in
//! windows of 1,000 instances from the bound columns only; no message holds a
//! cell value (issues carry a variable key and row numbers).

use std::collections::{HashMap, HashSet};
use std::fmt;

use reyin_model::label::{VariableDecl, VariableKind};

use crate::budget::Budget;
use crate::error::{DataError, MappingError};
use crate::locale::LocaleTag;
use crate::mapping::{CellKind, ColumnBinding, ColumnMapping, ColumnRef, ColumnResolver};
use crate::pack::cond::{CondValue, ConditionContext, IncludeError};
use crate::pack::error::{PackError, codes};
use crate::pack::group::Grouping;
use crate::pack::model::*;
use crate::report::Issue;
use crate::table::{Cell, HeaderDecision, HeaderMode, Row, RowOrigin, Severity, SourceKind, Table};
use crate::typing::{TypeTarget, Typed, TypingOptions, parse_cell};
use crate::validate::{Record, ValidateOptions, map};

/// Most entries (label instances) in one run (LP-105, `entries`).
pub const MAX_ENTRIES: u64 = 50_000;
/// Most prints (entries times copies) in one run (`prints`).
pub const MAX_PRINTS: u64 = 100_000;
/// Stored record bytes of one run (`plan-bytes`).
pub const MAX_PLAN_BYTES: u64 = 64 * 1024 * 1024;
/// Largest serialized size of one entry's record repeated `copies` times (LP-106).
pub const MAX_ENTRY_BYTES: u64 = 4 * 1024 * 1024;
/// Instances mapped per call of the C1 engine.
const WINDOW: usize = 1_000;
/// Source row numbers listed on one instance (LP-203).
pub const MAX_ROW_REFS: usize = 16;
/// Slack added per bound cell to the byte estimate (record keys and structure).
const CELL_OVERHEAD: u64 = 48;

/// What an issue is about (extends the C2 issue kinds, LP-203).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IssueKind {
    /// A problem found by the C1 engine (code `E-REC-*` or `W-*`).
    Data,
    /// A group-scope column that disagrees inside a group (`pack-group-conflict`).
    Group,
    /// A bad copies cell (`pack-copies-invalid`).
    Copies,
    /// An include condition that cannot be evaluated (`pack-include-error`).
    Include,
    /// A record too large for one chunk (`pack-entry-too-large`).
    TooLarge,
}

/// One problem of one instance. Never holds a cell value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackIssue {
    /// The kind.
    pub kind: IssueKind,
    /// The stable code: `pack-group-conflict`, `pack-include-error`, `pack-copies-invalid`, `pack-entry-too-large` or a C1 code.
    pub code: String,
    /// Error or warning.
    pub severity: Severity,
    /// The variable key it concerns.
    pub key: Option<String>,
    /// `row_no` values: the two rows of a conflict, or the row of the instance.
    pub rows: Vec<u64>,
    /// A fixed detail from the C1 engine (a count or a code point list), never a value.
    pub detail: Option<String>,
}

impl PackIssue {
    fn new(kind: IssueKind, code: &str, key: Option<&str>, rows: Vec<u64>) -> Self {
        Self {
            kind,
            code: code.to_owned(),
            severity: Severity::Error,
            key: key.map(str::to_owned),
            rows,
            detail: None,
        }
    }
}

/// Why an instance is skipped (LP-203).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkipReason {
    /// The include condition is false.
    ConditionFalse,
    /// The copies value is 0.
    CopiesZero,
}

/// The state of an instance after expansion.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum InstanceState {
    /// A valid record with copies of at least 1.
    Ready,
    /// A problem, listed in `issues`.
    Invalid,
    /// Not printed, with a reason and no issue.
    Skipped(SkipReason),
}

/// The source rows of an instance (LP-203): at most 16 listed, with the true count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowRefs {
    /// The first rows, as `row_no`.
    pub rows: Vec<u64>,
    /// How many rows the instance read.
    pub count: u64,
}

/// One planned label instance (an entry before ordering and numbering).
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct PlanInstance {
    /// The group number (1-based).
    pub group_no: u32,
    /// The 1-based position of the instance's row inside its group (0 when it reads no row).
    pub line: u32,
    /// The state.
    pub state: InstanceState,
    /// The validated record, for a `Ready` instance.
    pub record: Option<Record>,
    /// Prints of this entry (0 unless the copies were evaluated).
    pub copies: u32,
    /// The rows it read.
    pub sources: RowRefs,
    /// The record holds a non-empty value for a Secret variable bound to a data column (LP-829).
    pub contains_secrets: bool,
    /// Problems and warnings; value-free.
    pub issues: Vec<PackIssue>,
}

impl fmt::Debug for PlanInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The record may hold a Secret value: print its size only (LP-824).
        f.debug_struct("PlanInstance")
            .field("group_no", &self.group_no)
            .field("line", &self.line)
            .field("state", &self.state)
            .field(
                "record",
                &self
                    .record
                    .as_ref()
                    .map(|r| format!("{} values (redacted)", r.len())),
            )
            .field("copies", &self.copies)
            .field("sources", &self.sources)
            .field("contains_secrets", &self.contains_secrets)
            .field("issues", &self.issues)
            .finish()
    }
}

/// The instances of one member, in group and line order.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct MemberExpansion {
    /// The member id.
    pub member_id: String,
    /// The instances.
    pub instances: Vec<PlanInstance>,
    /// Required variables with no binding, constant or prompt (reported, not an error here).
    pub missing_required: Vec<String>,
    /// The keys of the member's prompts, to be supplied by a person at print time.
    pub prompt_keys: Vec<String>,
}

/// The result of [`expand`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Expansion {
    /// One entry per pack member, in member order.
    pub members: Vec<MemberExpansion>,
    /// Instances counted against `entries`.
    pub entries: u64,
    /// Prints counted against `prints`.
    pub prints: u64,
    /// Estimated stored record bytes counted against `plan-bytes`.
    pub plan_bytes: u64,
}

/// What `expand` needs to know about a member's template and mapping.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct MemberInput<'a> {
    /// The member id.
    pub member_id: &'a str,
    /// The variable declarations of the member's template.
    pub decls: &'a [VariableDecl],
    /// The member's column mapping: the pack's `columns`, or a user-edited copy.
    pub mapping: ColumnMapping,
}

impl<'a> MemberInput<'a> {
    /// An input.
    #[must_use]
    pub fn new(member_id: &'a str, decls: &'a [VariableDecl], mapping: ColumnMapping) -> Self {
        Self {
            member_id,
            decls,
            mapping,
        }
    }

    /// The input of `member` with the mapping of its own `columns`.
    #[must_use]
    pub fn from_member(member: &'a PackMember, decls: &'a [VariableDecl]) -> Self {
        let bindings = member.columns.iter().map(|c| c.binding.clone()).collect();
        Self {
            member_id: &member.id,
            decls,
            mapping: ColumnMapping::new(bindings),
        }
    }
}

// ---- preparation ------------------------------------------------------------

struct Bound<'a> {
    binding: &'a ColumnBinding,
    col: usize,
    scope: Scope,
    kind: Option<CellKind>,
}

struct ConstCell<'a> {
    key: &'a str,
    text: String,
    kind: Option<CellKind>,
}

#[derive(Copy, Clone)]
enum Slot {
    Bound(usize),
    Const(usize),
}

struct Prep<'a> {
    member: &'a PackMember,
    decls_for_map: Vec<VariableDecl>,
    bound: Vec<Bound<'a>>,
    consts: Vec<ConstCell<'a>>,
    refs: Vec<(ColumnRef, usize)>,
    group_cols: HashSet<usize>,
    /// Columns a once member reads from the first row outside its bindings (copies, include leaves).
    extra_conflict_cols: Vec<usize>,
    mini_mapping: ColumnMapping,
    mini_headers: Vec<String>,
    secret_keys: HashSet<&'a str>,
    /// Variable key to its slot, so a condition looks a key up in constant time.
    slots: HashMap<&'a str, Slot>,
    prompt_keys: Vec<String>,
    missing_required: Vec<String>,
    locale: Option<LocaleTag>,
}

fn data_err(e: MappingError) -> PackError {
    DataError::Mapping(e).into()
}

fn collect_refs(c: &PackCondition, out: &mut Vec<ColumnRef>) {
    match c {
        PackCondition::All(v) | PackCondition::Any(v) => {
            v.iter().for_each(|x| collect_refs(x, out))
        }
        PackCondition::Not(x) => collect_refs(x, out),
        PackCondition::NonEmpty(r) | PackCondition::Empty(r) => out.push(r.clone()),
        _ => {}
    }
}

fn collect_keys<'c>(c: &'c PackCondition, out: &mut Vec<&'c str>) {
    match c {
        PackCondition::All(v) | PackCondition::Any(v) => {
            v.iter().for_each(|x| collect_keys(x, out))
        }
        PackCondition::Not(x) => collect_keys(x, out),
        PackCondition::Exists { key } | PackCondition::Compare { key, .. } => out.push(key),
        _ => {}
    }
}

fn const_text(v: &ConstValue) -> String {
    match v {
        ConstValue::Text(t) => t.clone(),
        ConstValue::Int(n) => n.to_string(),
        ConstValue::Bool(b) => b.to_string(),
    }
}

impl<'a> Prep<'a> {
    fn new(
        member: &'a PackMember,
        input: &'a MemberInput<'a>,
        resolver: &ColumnResolver,
        locale: Option<LocaleTag>,
        shape: Shape,
        group_by: &[ColumnRef],
    ) -> Result<Self, PackError> {
        let mut by_key: HashMap<&str, &VariableDecl> = HashMap::new();
        for d in input.decls {
            by_key.entry(d.key.as_str()).or_insert(d);
        }
        let default_scope = if shape == Shape::Grouped && member.repeat == Repeat::Once {
            Scope::Group
        } else {
            Scope::Line
        };
        let scope_of = |key: &str| {
            member
                .columns
                .iter()
                .find(|c| c.binding.key == key)
                .map_or(default_scope, |c| c.scope)
        };
        let mut seen: HashSet<&str> = HashSet::new();
        let mut bound = Vec::with_capacity(input.mapping.bindings.len());
        for b in &input.mapping.bindings {
            if !seen.insert(b.key.as_str()) {
                return Err(data_err(MappingError::DuplicateKey));
            }
            let decl = by_key
                .get(b.key.as_str())
                .copied()
                .ok_or_else(|| data_err(MappingError::UnknownKey))?;
            let derived = CellKind::for_variable(&decl.kind);
            let col = resolver.resolve(b).map_err(PackError::from)?.column;
            bound.push(Bound {
                binding: b,
                col,
                scope: scope_of(&b.key),
                kind: b.kind.or(derived),
            });
        }
        let mut consts = Vec::with_capacity(member.constants.len());
        for (k, v) in &member.constants {
            let decl = by_key
                .get(k.as_str())
                .copied()
                .ok_or_else(|| data_err(MappingError::UnknownKey))?;
            if matches!(decl.kind, VariableKind::Secret { .. }) {
                return Err(PackError::new(
                    codes::CONST_SECRET,
                    format!("/constants/{}", crate::preset::segment(k)),
                    "a constant cannot fill a Secret variable",
                ));
            }
            if !seen.insert(k.as_str()) {
                return Err(data_err(MappingError::DuplicateKey));
            }
            consts.push(ConstCell {
                key: k,
                text: const_text(v),
                kind: CellKind::for_variable(&decl.kind),
            });
        }
        let mut prompt_keys = Vec::new();
        for p in &member.prompts {
            let decl = by_key.get(p.key.as_str()).copied();
            if !decl.is_some_and(|d| matches!(d.kind, VariableKind::Secret { .. })) {
                return Err(PackError::new(
                    codes::PROMPT_KIND,
                    "/prompts",
                    "a prompt names a variable that is not a Secret of the template",
                ));
            }
            if !seen.insert(p.key.as_str()) {
                return Err(data_err(MappingError::DuplicateKey));
            }
            prompt_keys.push(p.key.clone());
        }
        let decls_for_map: Vec<VariableDecl> = input
            .decls
            .iter()
            .filter(|d| !prompt_keys.contains(&d.key))
            .cloned()
            .collect();
        let mut wanted = Vec::new();
        if let Some(c) = &member.include {
            collect_refs(c, &mut wanted);
        }
        if let CopiesRule::Column { column, .. } = &member.copies {
            wanted.push(column.clone());
        }
        let mut refs: Vec<(ColumnRef, usize)> = Vec::new();
        for r in wanted {
            if refs.iter().any(|(x, _)| *x == r) {
                continue;
            }
            let col = resolver
                .resolve(&ColumnBinding::new("column", r.clone()))
                .map_err(PackError::from)?
                .column;
            refs.push((r, col));
        }
        // An include must not depend on a secret: the skipped or invalid state of an
        // entry is plan data, so a condition may not read a Secret key or its column.
        if let Some(c) = &member.include {
            let mut keys = Vec::new();
            collect_keys(c, &mut keys);
            let secret_col = |col: usize| {
                bound.iter().any(|b| {
                    b.col == col
                        && by_key
                            .get(b.binding.key.as_str())
                            .is_some_and(|d| matches!(d.kind, VariableKind::Secret { .. }))
                })
            };
            let key_on_secret_col = keys.iter().any(|k| {
                bound
                    .iter()
                    .any(|b| b.binding.key == *k && secret_col(b.col))
            });
            let reads_secret = key_on_secret_col
                || keys.iter().any(|k| {
                    by_key
                        .get(*k)
                        .is_some_and(|d| matches!(d.kind, VariableKind::Secret { .. }))
                })
                || {
                    let mut leaf = Vec::new();
                    collect_refs(c, &mut leaf);
                    leaf.iter()
                        .any(|r| refs.iter().any(|(x, col)| x == r && secret_col(*col)))
                };
            if reads_secret {
                return Err(PackError::new(
                    codes::INCLUDE_SECRET,
                    "/include",
                    "an include condition cannot read a Secret variable or its column",
                ));
            }
        }
        // The copy count, the copies state and the group structure are plan data too:
        // none may be derived from a Secret column (a PIN is digits only).
        {
            let secret_cols: Vec<usize> = bound
                .iter()
                .filter(|b| {
                    by_key
                        .get(b.binding.key.as_str())
                        .is_some_and(|d| matches!(d.kind, VariableKind::Secret { .. }))
                })
                .map(|b| b.col)
                .collect();
            let mut derived = false;
            if let CopiesRule::Column { column, .. } = &member.copies
                && let Some((_, col)) = refs.iter().find(|(x, _)| x == column)
            {
                derived |= secret_cols.contains(col);
            }
            for g in group_by {
                let col = resolver
                    .resolve(&ColumnBinding::new("group", g.clone()))
                    .map_err(PackError::from)?
                    .column;
                derived |= secret_cols.contains(&col);
            }
            if derived {
                return Err(PackError::new(
                    codes::SECRET_DERIVED,
                    "",
                    "the copies rule and the group key cannot read a Secret column",
                ));
            }
        }
        let extra_conflict_cols: Vec<usize> =
            if shape == Shape::Grouped && member.repeat == Repeat::Once {
                let mut v: Vec<usize> = refs
                    .iter()
                    .map(|(_, c)| *c)
                    .filter(|c| !bound.iter().any(|b| b.col == *c && b.scope == Scope::Group))
                    .collect();
                v.sort_unstable();
                v.dedup();
                v
            } else {
                Vec::new()
            };
        let group_cols: HashSet<usize> = bound
            .iter()
            .filter(|b| b.scope == Scope::Group)
            .map(|b| b.col)
            .collect();
        // The mini table holds the bound cells first, then the constants.
        let mut mini_bindings = Vec::with_capacity(bound.len() + consts.len());
        let mut mini_headers = Vec::with_capacity(bound.len() + consts.len());
        for (i, b) in bound.iter().enumerate() {
            let mut nb = b.binding.clone();
            nb.column = ColumnRef::Index(i);
            mini_headers.push(b.binding.key.clone());
            mini_bindings.push(nb);
        }
        for (j, c) in consts.iter().enumerate() {
            mini_bindings.push(ColumnBinding::new(c.key, ColumnRef::Index(bound.len() + j)));
            mini_headers.push(c.key.to_owned());
        }
        let mut slots: HashMap<&str, Slot> = HashMap::new();
        for (i, b) in bound.iter().enumerate() {
            slots.insert(b.binding.key.as_str(), Slot::Bound(i));
        }
        for (j, c) in consts.iter().enumerate() {
            slots.insert(c.key, Slot::Const(j));
        }
        let secret_keys: HashSet<&str> = input
            .decls
            .iter()
            .filter(|d| matches!(d.kind, VariableKind::Secret { .. }))
            .map(|d| d.key.as_str())
            .collect();
        let missing_required = input
            .decls
            .iter()
            .filter(|d| {
                d.required
                    && matches!(d.default, None | Some(serde_json::Value::Null))
                    && !matches!(d.kind, VariableKind::Counter { .. } | VariableKind::Qr)
                    && !seen.contains(d.key.as_str())
            })
            .map(|d| d.key.clone())
            .collect();
        Ok(Self {
            member,
            decls_for_map,
            bound,
            consts,
            refs,
            group_cols,
            extra_conflict_cols,
            mini_mapping: ColumnMapping::new(mini_bindings),
            mini_headers,
            secret_keys,
            slots,
            prompt_keys,
            missing_required,
            locale,
        })
    }

    fn ref_col(&self, r: &ColumnRef) -> Option<usize> {
        self.refs.iter().find(|(x, _)| x == r).map(|(_, c)| *c)
    }
}

// ---- reading cells of one instance --------------------------------------------

struct Spec {
    gi: usize,
    line: u32,
    primary: Option<usize>,
}

struct InstCtx<'a> {
    table: &'a Table,
    prep: &'a Prep<'a>,
    first: Option<usize>,
    primary: Option<usize>,
    year_pivot: Option<u8>,
}

static EMPTY_CELL: Cell = Cell {
    text: String::new(),
    kind: SourceKind::Empty,
};

impl InstCtx<'_> {
    /// The cell of table column `col` on the composed row (LP-103): a column
    /// with group scope is read from the first row of the group.
    fn raw(&self, col: usize) -> &Cell {
        let row = if self.prep.group_cols.contains(&col) {
            self.first
        } else {
            self.primary
        };
        row.and_then(|r| self.table.rows.get(r))
            .and_then(|r| r.cells.get(col))
            .unwrap_or(&EMPTY_CELL)
    }

    fn convert(
        &self,
        text: &str,
        src: SourceKind,
        kind: Option<CellKind>,
        locale: Option<LocaleTag>,
        trim: bool,
    ) -> Result<CondValue, IncludeError> {
        let text = if trim { text.trim() } else { text };
        if text.is_empty() {
            return Ok(CondValue::Empty);
        }
        let opts = TypingOptions {
            locale: locale.or(self.prep.locale),
            year_pivot: self.year_pivot,
            ..TypingOptions::default()
        };
        let typed = |target| parse_cell(text, src, target, &opts).map_err(|_| IncludeError);
        match kind {
            Some(CellKind::Number) => match typed(TypeTarget::Number)?.value {
                Typed::Integer(n) => Ok(CondValue::Number(n.to_string())),
                Typed::Decimal { canonical, .. } => Ok(CondValue::Number(canonical)),
                _ => Err(IncludeError),
            },
            Some(CellKind::Boolean) => match typed(TypeTarget::Boolean)?.value {
                Typed::Boolean(b) => Ok(CondValue::Bool(b)),
                _ => Err(IncludeError),
            },
            Some(CellKind::Date) => match typed(TypeTarget::Date)?.value {
                Typed::Date(s) | Typed::DateTime(s) | Typed::Time(s) => Ok(CondValue::Text(s)),
                _ => Err(IncludeError),
            },
            _ => Ok(CondValue::Text(text.to_owned())),
        }
    }
}

impl ConditionContext for InstCtx<'_> {
    fn value(&self, key: &str) -> Result<CondValue, IncludeError> {
        match self.prep.slots.get(key) {
            Some(Slot::Bound(i)) => {
                let b = &self.prep.bound[*i];
                let cell = self.raw(b.col);
                self.convert(
                    &cell.text,
                    cell.kind,
                    b.kind,
                    b.binding.locale,
                    b.binding.trim,
                )
            }
            Some(Slot::Const(j)) => {
                let c = &self.prep.consts[*j];
                self.convert(&c.text, SourceKind::Text, c.kind, None, false)
            }
            None => Err(IncludeError),
        }
    }

    fn cell(&self, column: &ColumnRef) -> Result<String, IncludeError> {
        let col = self.prep.ref_col(column).ok_or(IncludeError)?;
        Ok(self.raw(col).text.clone())
    }
}

enum Copies {
    N(u32),
    Zero,
    Invalid,
}

fn eval_copies(rule: &CopiesRule, cx: &InstCtx<'_>) -> Copies {
    match rule {
        CopiesRule::Const(n) => Copies::N(*n),
        CopiesRule::Column {
            column,
            default,
            max,
        } => {
            let Some(col) = cx.prep.ref_col(column) else {
                return Copies::Invalid;
            };
            let text = cx.raw(col).text.trim();
            if text.is_empty() {
                return match default {
                    Some(0) => Copies::Zero,
                    Some(d) => Copies::N(*d),
                    None => Copies::Invalid,
                };
            }
            // A whole number: digits only, no sign and no decimal mark.
            if text.len() > 6 || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Copies::Invalid;
            }
            match text.parse::<u32>() {
                Ok(0) => Copies::Zero,
                Ok(n) if n <= *max => Copies::N(n),
                _ => Copies::Invalid,
            }
        }
    }
}

struct Totals {
    entries: u64,
    prints: u64,
    bytes: u64,
}

fn limit(what: &'static str, limit: u64) -> PackError {
    PackError::TooLarge { what, limit }
}

fn row_no(table: &Table, ri: usize) -> u64 {
    table.rows.get(ri).map_or(0, |r| r.origin.row_no())
}

/// The first disagreement of every group-scope column of a group (LP-104):
/// the variable key and the `row_no` of the first two rows that differ.
fn group_conflicts(
    table: &Table,
    prep: &Prep<'_>,
    rows: &[usize],
) -> Vec<(Option<String>, u64, u64)> {
    let Some(&first) = rows.first() else {
        return Vec::new();
    };
    let text = |ri: usize, col: usize| {
        table
            .rows
            .get(ri)
            .and_then(|r| r.cells.get(col))
            .map_or("", |c| c.text.trim())
    };
    let mut out = Vec::new();
    for b in prep.bound.iter().filter(|b| b.scope == Scope::Group) {
        let t0 = text(first, b.col);
        if let Some(&other) = rows[1..].iter().find(|&&r| text(r, b.col) != t0) {
            out.push((
                Some(b.binding.key.clone()),
                row_no(table, first),
                row_no(table, other),
            ));
        }
    }
    for &col in &prep.extra_conflict_cols {
        let t0 = text(first, col);
        if let Some(&other) = rows[1..].iter().find(|&&r| text(r, col) != t0) {
            out.push((None, row_no(table, first), row_no(table, other)));
        }
    }
    out
}

fn specs(member: &PackMember, grouping: &Grouping) -> Vec<Spec> {
    let mut out = Vec::new();
    for (gi, g) in grouping.groups.iter().enumerate() {
        match member.repeat {
            Repeat::Once => out.push(Spec {
                gi,
                line: u32::from(!g.rows.is_empty()),
                primary: g.rows.first().copied(),
            }),
            Repeat::PerRow | Repeat::PerLine => {
                for (li, &ri) in g.rows.iter().enumerate() {
                    out.push(Spec {
                        gi,
                        line: u32::try_from(li + 1).unwrap_or(u32::MAX),
                        primary: Some(ri),
                    });
                }
            }
        }
    }
    out
}

/// Expand `pack` over `table` and its `grouping` (LP-102 to LP-106, LP-201, LP-202).
///
/// `inputs` holds one [`MemberInput`] per pack member. `opts` is the C1
/// validation options for the member mappings (`untrusted` is true by
/// default); `unique_keys` is ignored because instances are mapped in windows.
/// A prompt key is removed from the declarations given to the C1 engine and
/// listed in [`MemberExpansion::prompt_keys`]; the planner supplies the value.
///
/// # Errors
/// `TooLarge` for `entries`, `prints` or `plan-bytes` at the first excess;
/// `E-PACK-CONST-SECRET` and `E-PACK-PROMPT-KIND`; a data error for a mapping
/// that cannot be applied; `InvalidSpec` when `inputs` does not match the
/// members; cancellation or timeout.
pub fn expand(
    table: &Table,
    grouping: &Grouping,
    pack: &LabelPack,
    inputs: &[MemberInput<'_>],
    opts: &ValidateOptions,
    budget: &Budget,
) -> Result<Expansion, PackError> {
    let clock = budget.start();
    if inputs.len() != pack.members.len()
        || pack
            .members
            .iter()
            .any(|m| !inputs.iter().any(|i| i.member_id == m.id))
    {
        return Err(PackError::InvalidSpec {
            field: "members",
            detail: "inputs must hold exactly one entry per pack member",
        });
    }
    let resolver = ColumnResolver::new(table);
    let locale = pack.source.locale.or(opts.locale);
    let mut totals = Totals {
        entries: 0,
        prints: 0,
        bytes: 0,
    };
    let mut members = Vec::with_capacity(pack.members.len());
    for member in &pack.members {
        let input =
            inputs
                .iter()
                .find(|i| i.member_id == member.id)
                .ok_or(PackError::InvalidSpec {
                    field: "members",
                    detail: "a pack member has no input",
                })?;
        let prep = Prep::new(
            member,
            input,
            &resolver,
            locale,
            pack.data.shape,
            &pack.data.group_by,
        )?;
        members.push(expand_member(
            table,
            grouping,
            &prep,
            opts,
            &clock,
            &mut totals,
        )?);
    }
    Ok(Expansion {
        members,
        entries: totals.entries,
        prints: totals.prints,
        plan_bytes: totals.bytes,
    })
}

fn expand_member(
    table: &Table,
    grouping: &Grouping,
    prep: &Prep<'_>,
    opts: &ValidateOptions,
    clock: &crate::budget::BudgetClock,
    totals: &mut Totals,
) -> Result<MemberExpansion, PackError> {
    let member = prep.member;
    let mut instances: Vec<PlanInstance> = Vec::new();
    // Instances that still need the C1 engine: (index into `instances`, spec).
    let mut pending: Vec<(usize, Spec)> = Vec::new();
    let mut conflicts: HashMap<usize, Vec<(Option<String>, u64, u64)>> = HashMap::new();
    for (n, spec) in specs(member, grouping).into_iter().enumerate() {
        if n % 1024 == 0 {
            clock.check()?;
        }
        totals.entries += 1;
        if totals.entries > MAX_ENTRIES {
            return Err(limit("entries", MAX_ENTRIES));
        }
        let group = &grouping.groups[spec.gi];
        let first = group.rows.first().copied();
        let own = spec.primary;
        let cx = InstCtx {
            table,
            prep,
            first,
            primary: own,
            year_pivot: opts.year_pivot,
        };
        let sources = match member.repeat {
            Repeat::Once => RowRefs {
                rows: group
                    .rows
                    .iter()
                    .take(MAX_ROW_REFS)
                    .map(|&r| row_no(table, r))
                    .collect(),
                count: group.rows.len() as u64,
            },
            _ => RowRefs {
                rows: own.map(|r| row_no(table, r)).into_iter().collect(),
                count: u64::from(own.is_some()),
            },
        };
        let mut inst = PlanInstance {
            group_no: group.no,
            line: spec.line,
            state: InstanceState::Invalid,
            record: None,
            copies: 0,
            sources,
            contains_secrets: false,
            issues: Vec::new(),
        };
        let own_rows: Vec<u64> = own.map(|r| row_no(table, r)).into_iter().collect();
        // 1. include (LP-201): a false condition skips without any other issue.
        if let Some(cond) = &member.include {
            match cond.evaluate(&cx) {
                Err(IncludeError) => {
                    inst.issues.push(PackIssue::new(
                        IssueKind::Include,
                        "pack-include-error",
                        None,
                        own_rows,
                    ));
                    instances.push(inst);
                    continue;
                }
                Ok(false) => {
                    inst.state = InstanceState::Skipped(SkipReason::ConditionFalse);
                    instances.push(inst);
                    continue;
                }
                Ok(true) => {}
            }
        }
        // 2. group conflict of the surviving instances only (LP-104).
        let found = conflicts
            .entry(spec.gi)
            .or_insert_with(|| group_conflicts(table, prep, &group.rows));
        if !found.is_empty() {
            for (key, a, b) in found.iter() {
                inst.issues.push(PackIssue::new(
                    IssueKind::Group,
                    "pack-group-conflict",
                    key.as_deref(),
                    vec![*a, *b],
                ));
            }
            instances.push(inst);
            continue;
        }
        // 3. copies (LP-202).
        match eval_copies(&member.copies, &cx) {
            Copies::Zero => {
                inst.state = InstanceState::Skipped(SkipReason::CopiesZero);
                instances.push(inst);
                continue;
            }
            Copies::Invalid => {
                inst.issues.push(PackIssue::new(
                    IssueKind::Copies,
                    "pack-copies-invalid",
                    None,
                    own_rows,
                ));
                instances.push(inst);
                continue;
            }
            Copies::N(c) => inst.copies = c,
        }
        // Running totals, before anything is built for this instance (LP-105).
        totals.prints += u64::from(inst.copies);
        if totals.prints > MAX_PRINTS {
            return Err(limit("prints", MAX_PRINTS));
        }
        let estimate: u64 = prep
            .bound
            .iter()
            .map(|b| cx.raw(b.col).text.len() as u64 + b.binding.key.len() as u64 + CELL_OVERHEAD)
            .chain(
                prep.consts
                    .iter()
                    .map(|c| c.text.len() as u64 + c.key.len() as u64 + CELL_OVERHEAD),
            )
            .sum();
        totals.bytes = totals.bytes.saturating_add(estimate);
        if totals.bytes > MAX_PLAN_BYTES {
            return Err(limit("plan-bytes", MAX_PLAN_BYTES));
        }
        instances.push(inst);
        pending.push((instances.len() - 1, spec));
    }
    // 4. mapping through the C1 engine, in windows.
    let mut map_opts = opts.clone();
    map_opts.unique_keys.clear();
    for window in pending.chunks(WINDOW) {
        clock.check()?;
        map_window(
            table,
            grouping,
            prep,
            &mut map_opts,
            clock,
            window,
            &mut instances,
        )?;
    }
    Ok(MemberExpansion {
        member_id: member.id.clone(),
        instances,
        missing_required: prep.missing_required.clone(),
        prompt_keys: prep.prompt_keys.clone(),
    })
}

fn map_window(
    table: &Table,
    grouping: &Grouping,
    prep: &Prep<'_>,
    opts: &mut ValidateOptions,
    clock: &crate::budget::BudgetClock,
    window: &[(usize, Spec)],
    instances: &mut [PlanInstance],
) -> Result<(), PackError> {
    let mut mini = Table {
        source: table.source.clone(),
        headers: prep.mini_headers.clone(),
        header_decision: HeaderDecision {
            value: HeaderMode::Present,
            ..HeaderDecision::default()
        },
        rows: Vec::with_capacity(window.len()),
        diagnostics: Vec::new(),
    };
    // `RowOrigin::index` identifies the instance inside the window.
    let mut by_index: HashMap<u64, usize> = HashMap::with_capacity(window.len());
    for (k, (ii, spec)) in window.iter().enumerate() {
        let group = &grouping.groups[spec.gi];
        let cx = InstCtx {
            table,
            prep,
            first: group.rows.first().copied(),
            primary: spec.primary,
            year_pivot: None,
        };
        let mut cells: Vec<Cell> = Vec::with_capacity(prep.mini_headers.len());
        for b in &prep.bound {
            cells.push(cx.raw(b.col).clone());
        }
        for c in &prep.consts {
            cells.push(Cell::text(c.text.clone()));
        }
        let origin = spec
            .primary
            .and_then(|r| table.rows.get(r))
            .map_or_else(|| RowOrigin::new(0, 1, None), |r| r.origin.clone());
        let mut origin = origin;
        // Distinct per instance even if two instances read the same row.
        origin.index = k as u64;
        by_index.insert(origin.index, *ii);
        mini.rows.push(Row {
            cells,
            origin,
            hidden: false,
            issues: Vec::new(),
        });
    }
    opts.budget = clock.remaining();
    let mut mapped = map(&mini, &prep.mini_mapping, &prep.decls_for_map, opts)?;
    let mut issues: HashMap<u64, Vec<Issue>> = HashMap::new();
    for rr in mapped.report.records.iter().chain(mapped.skipped.iter()) {
        issues.entry(rr.index).or_insert_with(|| rr.issues.clone());
    }
    let records = std::mem::take(&mut mapped.records);
    let rows = std::mem::take(&mut mapped.rows);
    for (rec, origin) in records.into_iter().zip(rows) {
        let Some(&ii) = by_index.get(&origin.index) else {
            continue;
        };
        let inst = &mut instances[ii];
        let size = serde_json::to_vec(&rec).map_or(u64::MAX, |v| v.len() as u64);
        if size.saturating_mul(u64::from(inst.copies)) > MAX_ENTRY_BYTES {
            inst.issues.push(PackIssue::new(
                IssueKind::TooLarge,
                "pack-entry-too-large",
                None,
                inst.sources.rows.iter().take(1).copied().collect(),
            ));
            continue;
        }
        inst.contains_secrets = rec.iter().any(|(k, v)| {
            prep.secret_keys.contains(k.as_str()) && v.as_str().is_some_and(|s| !s.is_empty())
        });
        inst.state = InstanceState::Ready;
        inst.record = Some(rec);
    }
    for (index, ii) in &by_index {
        let inst = &mut instances[*ii];
        let rno = inst.sources.rows.first().copied().unwrap_or(0);
        if let Some(list) = issues.get(index) {
            for i in list {
                let mut p = PackIssue::new(IssueKind::Data, &i.code, i.key.as_deref(), vec![rno]);
                p.severity = i.severity;
                p.detail = i.detail.clone();
                inst.issues.push(p);
            }
        }
    }
    Ok(())
}
