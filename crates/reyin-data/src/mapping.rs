//! Mapping types, column resolution, manual overrides and the template digest
//! (spec C1 section 2.5 and requirements C1-043 to C1-049, F2-007, F2-052).
//!
//! The preset **file** (`parse`, `to_bytes`, migration) is in `preset.rs` and
//! the stores in `store.rs`; [`MappingPreset`] here is the in-memory document
//! that [`propose`](crate::propose) consumes.

use std::collections::HashMap;

use reyin_model::label::{VariableDecl, VariableKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::budget::Budget;
use crate::error::{DataError, MappingError};
use crate::fit::Conformer;
use crate::locale::LocaleTag;
use crate::normalize::{Normalized, hex};
use crate::preset::SourceOptions;
use crate::profile::{InferOptions, InferredType};
use crate::table::{HeaderMode, Table};

/// How a binding names its column (F2-013). Serde names are those of today's
/// `ColumnRef`.
///
/// ```
/// use reyin_data::ColumnRef;
/// let r: ColumnRef = serde_json::from_str(r#"{"by-header":"SKU"}"#)?;
/// assert_eq!(r, ColumnRef::ByHeader("SKU".into()));
/// assert_eq!(serde_json::to_string(&ColumnRef::Index(2))?, r#"{"index":2}"#);
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum ColumnRef {
    /// By header text.
    ByHeader(String),
    /// By position, counted from the first column.
    Index(usize),
}

/// The coercion kind of a binding (C1-044).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum CellKind {
    /// Text.
    Text,
    /// Number.
    Number,
    /// Boolean.
    Boolean,
    /// Date.
    Date,
}

impl CellKind {
    /// The kind derived from a declaration (C1-044); `None` for `Counter` and
    /// `Qr`, which are not coercion targets.
    ///
    /// ```
    /// use reyin_data::CellKind;
    /// use reyin_model::label::VariableKind;
    /// assert_eq!(CellKind::for_variable(&VariableKind::Secret { multiline: false }), Some(CellKind::Text));
    /// assert_eq!(CellKind::for_variable(&VariableKind::Qr), None);
    /// ```
    #[must_use]
    pub fn for_variable(kind: &VariableKind) -> Option<Self> {
        match kind {
            VariableKind::Text { .. }
            | VariableKind::Multiline { .. }
            | VariableKind::Choice { .. }
            | VariableKind::Image
            | VariableKind::Secret { .. } => Some(Self::Text),
            VariableKind::Number { .. } => Some(Self::Number),
            VariableKind::Boolean => Some(Self::Boolean),
            VariableKind::Date { .. } => Some(Self::Date),
            _ => None,
        }
    }
}

/// The character class a column is expected to stay in (F2-017). Stored and
/// returned unchanged; enforcement for untrusted sources is C1-124.
///
/// ```
/// use reyin_data::Charset;
/// assert_eq!(Charset::parse("latin"), Some(Charset::Latin));
/// assert_eq!(Charset::AsciiPrintable.as_str(), "ascii_printable");
/// assert_eq!(Charset::parse("Latin"), None);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Charset {
    /// Every character that F2-015 and C1-124 do not reject (the default when absent).
    AnyPrintable,
    /// Printable ASCII, Latin-1 Supplement, Latin Extended-A and B, general punctuation U+2010..U+2027, the euro sign.
    Latin,
    /// Printable ASCII, U+0020 to U+007E.
    AsciiPrintable,
    /// Unicode letters, decimal digits and U+0020.
    LettersDigitsSpace,
}

impl Charset {
    /// The class named by `s` (exact spelling), if any.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "any_printable" => Some(Self::AnyPrintable),
            "latin" => Some(Self::Latin),
            "ascii_printable" => Some(Self::AsciiPrintable),
            "letters_digits_space" => Some(Self::LettersDigitsSpace),
            _ => None,
        }
    }

    /// The file spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AnyPrintable => "any_printable",
            Self::Latin => "latin",
            Self::AsciiPrintable => "ascii_printable",
            Self::LettersDigitsSpace => "letters_digits_space",
        }
    }
}

/// One binding of a variable key to a column (F2 section 2.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ColumnBinding {
    /// The variable key.
    pub key: String,
    /// The column.
    pub column: ColumnRef,
    /// Override of the kind derived from the declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<CellKind>,
    /// Locale of this column; overrides the file default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<LocaleTag>,
    /// Trim whitespace around text cells.
    #[serde(default)]
    pub trim: bool,
    /// Expected character class; absent means `any_printable` (F2-017).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charset: Option<Charset>,
    /// Other headers that mean this column in future files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

impl ColumnBinding {
    /// A binding with every option at its default.
    #[must_use]
    pub fn new(key: impl Into<String>, column: ColumnRef) -> Self {
        Self {
            key: key.into(),
            column,
            kind: None,
            locale: None,
            trim: false,
            charset: None,
            aliases: Vec::new(),
        }
    }
}

/// The bindings of a mapping; serialises as the F2 `columns` array.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
#[non_exhaustive]
pub struct ColumnMapping {
    /// The bindings.
    pub bindings: Vec<ColumnBinding>,
}

impl ColumnMapping {
    /// A mapping of the given bindings.
    #[must_use]
    pub fn new(bindings: Vec<ColumnBinding>) -> Self {
        Self { bindings }
    }
}

/// The template a preset was saved for (F2-007).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TemplateRef {
    /// Opaque template id.
    pub id: String,
    /// `sha256:` digest of the mappable variables ([`variables_digest`]).
    pub variables_digest: Option<String>,
}

impl TemplateRef {
    /// A reference.
    #[must_use]
    pub fn new(id: impl Into<String>, variables_digest: Option<String>) -> Self {
        Self {
            id: id.into(),
            variables_digest,
        }
    }
}

/// The header signature of a preset (F2-010).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Signature {
    /// Number of columns.
    pub columns: usize,
    /// Normalised headers in column order.
    pub headers: Vec<String>,
    /// Fingerprint of `headers` (F2-030).
    pub fingerprint: String,
}

impl Signature {
    /// The signature of a header list (normalised, fingerprinted).
    ///
    /// ```
    /// use reyin_data::Signature;
    /// let s = Signature::from_headers(["SKU", "Name"]);
    /// assert_eq!(s.headers, ["sku", "name"]);
    /// assert_eq!(s.columns, 2);
    /// ```
    #[must_use]
    pub fn from_headers<I, S>(headers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        // Normalise each header exactly once: the fingerprint is computed from
        // the raw text, like the table's (F2-030).
        let raw: Vec<S> = headers.into_iter().collect();
        Self {
            columns: raw.len(),
            fingerprint: crate::normalize::fingerprint(&raw),
            headers: raw
                .iter()
                .map(|h| crate::normalize::spaced_form(h.as_ref()))
                .collect(),
        }
    }
}

/// A saved mapping preset, in memory (F2 section 2). `parse`, `to_bytes` and
/// `migrate` are in the preset module; a preset holds no row data, secrets,
/// paths or URLs of its own and nothing in it is executed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MappingPreset {
    /// Id (`[a-z0-9][a-z0-9-]{0,62}`); names the file in a store.
    pub id: String,
    /// Display name (1 to 120 characters).
    pub name: String,
    /// Optional description (at most 500 characters).
    pub description: Option<String>,
    /// RFC 3339 UTC timestamp (`Z`, whole seconds) of creation.
    pub created: String,
    /// RFC 3339 UTC timestamp of the last update; orders equal scores.
    pub updated: String,
    /// The template it was saved for.
    pub template: Option<TemplateRef>,
    /// How to read this kind of file.
    pub source: SourceOptions,
    /// The header signature.
    pub signature: Option<Signature>,
    /// The bindings.
    pub mapping: ColumnMapping,
    /// Headers the user marked "not needed".
    pub ignore: Vec<String>,
}

/// The timestamp a new in-memory preset starts with; callers set real ones.
pub(crate) const EPOCH: &str = "1970-01-01T00:00:00Z";

impl MappingPreset {
    /// An empty preset (timestamps at the epoch; set `created` and `updated`).
    #[must_use]
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            description: None,
            created: EPOCH.to_owned(),
            updated: EPOCH.to_owned(),
            template: None,
            source: SourceOptions::default(),
            signature: None,
            mapping: ColumnMapping::default(),
            ignore: Vec::new(),
        }
    }
}

pub(crate) fn kind_tag(kind: &VariableKind) -> &'static str {
    match kind {
        VariableKind::Text { .. } => "text",
        VariableKind::Multiline { .. } => "multiline",
        VariableKind::Number { .. } => "number",
        VariableKind::Date { .. } => "date",
        VariableKind::Counter { .. } => "counter",
        VariableKind::Choice { .. } => "choice",
        VariableKind::Boolean => "boolean",
        VariableKind::Image => "image",
        VariableKind::Secret { .. } => "secret",
        VariableKind::Qr => "qr",
        _ => "unknown",
    }
}

/// The `variablesDigest` of a template (F2-007): SHA-256 over, for each
/// mappable variable (kind other than `Counter`) in ascending key byte order,
/// the key, byte 0x1F, the kind tag and byte 0x1E. Options, labels and
/// defaults are not part of it.
///
/// ```
/// use reyin_data::variables_digest;
/// use reyin_model::label::{VariableDecl, VariableKind};
/// let d = |k: &str| VariableDecl { key: k.into(), kind: VariableKind::Boolean, label: k.into(), required: false, default: None };
/// // Order of declaration does not matter.
/// assert_eq!(variables_digest(&[d("a"), d("b")]), variables_digest(&[d("b"), d("a")]));
/// assert!(variables_digest(&[]).starts_with("sha256:"));
/// ```
#[must_use]
pub fn variables_digest(decls: &[VariableDecl]) -> String {
    let mut v: Vec<&VariableDecl> = decls
        .iter()
        .filter(|d| !matches!(d.kind, VariableKind::Counter { .. }))
        .collect();
    v.sort_by(|a, b| a.key.as_bytes().cmp(b.key.as_bytes()));
    // The first declaration of a key wins, as in `propose`.
    v.dedup_by(|b, a| a.key == b.key);
    let mut h = Sha256::new();
    for d in v {
        h.update(d.key.as_bytes());
        h.update([0x1F]);
        h.update(kind_tag(&d.kind).as_bytes());
        h.update([0x1E]);
    }
    format!("sha256:{}", hex(&h.finalize()))
}

/// How a `ByHeader` or `Index` reference was resolved (C1-048).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResolveStage {
    /// The header text equals the final header byte for byte.
    Exact,
    /// The spaced forms are equal (F2-020).
    Normalized,
    /// The spaced form equals that of one of the binding's aliases.
    Alias,
    /// By position.
    Index,
}

/// Why a reference did not resolve.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unresolved {
    Missing,
    Ambiguous,
}

/// Resolves bindings against the final headers of one table (C1-048, C1-049).
///
/// ```
/// use reyin_data::{ColumnBinding, ColumnRef, ColumnResolver, Format, Limits, ResolveStage, SourceInfo, TableBuilder};
/// let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
/// b.headers(["SKU", "Price"])?;
/// let t = b.finish();
/// let r = ColumnResolver::new(&t);
/// let mut bind = ColumnBinding::new("price", ColumnRef::ByHeader("price".into()));
/// let found = r.resolve(&bind)?;
/// assert_eq!((found.column, found.stage), (1, ResolveStage::Normalized));
/// bind.column = ColumnRef::ByHeader("Cost".into());
/// assert!(r.resolve(&bind).is_err());
/// bind.aliases.push("cost".into());
/// bind.aliases.push("Price ".into());
/// assert_eq!(r.resolve(&bind)?.stage, ResolveStage::Alias);
/// # Ok::<(), reyin_data::DataError>(())
/// ```
pub struct ColumnResolver {
    headers: Vec<String>,
    spaced: HashMap<String, Vec<usize>>,
    width: usize,
}

/// The column a binding resolved to.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Resolved {
    /// Column index.
    pub column: usize,
    /// The stage that found it.
    pub stage: ResolveStage,
}

pub(crate) fn final_headers(table: &Table, width: usize) -> Vec<String> {
    (0..width)
        .map(|i| match table.headers.get(i) {
            Some(h) if !h.is_empty() => h.clone(),
            _ => format!("column_{}", i + 1),
        })
        .collect()
}

impl ColumnResolver {
    /// Index the final headers of `table`.
    #[must_use]
    pub fn new(table: &Table) -> Self {
        let width = table.width();
        Self::with_width(table, width)
    }

    pub(crate) fn with_width(table: &Table, width: usize) -> Self {
        let headers = final_headers(table, width);
        let mut spaced: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, h) in headers.iter().enumerate() {
            let s = Normalized::new(h).spaced;
            if !s.is_empty() {
                spaced.entry(s).or_default().push(i);
            }
        }
        Self {
            headers,
            spaced,
            width,
        }
    }

    pub(crate) fn headers(&self) -> &[String] {
        &self.headers
    }

    pub(crate) fn width(&self) -> usize {
        self.width
    }

    pub(crate) fn find(&self, b: &ColumnBinding) -> Result<Resolved, Unresolved> {
        match &b.column {
            ColumnRef::Index(i) if *i < self.width => Ok(Resolved {
                column: *i,
                stage: ResolveStage::Index,
            }),
            ColumnRef::Index(_) => Err(Unresolved::Missing),
            ColumnRef::ByHeader(h) => {
                let exact: Vec<usize> =
                    (0..self.width).filter(|&i| self.headers[i] == *h).collect();
                let pick = |v: &[usize], stage| match v {
                    [] => None,
                    [c] => Some(Ok(Resolved { column: *c, stage })),
                    _ => Some(Err(Unresolved::Ambiguous)),
                };
                if let Some(r) = pick(&exact, ResolveStage::Exact) {
                    return r;
                }
                let n = Normalized::new(h).spaced;
                if let Some(v) = self.spaced.get(&n)
                    && let Some(r) = pick(v, ResolveStage::Normalized)
                {
                    return r;
                }
                let mut cols: Vec<usize> = Vec::new();
                for a in b.aliases.iter().take(64) {
                    let s = Normalized::new(a).spaced;
                    if let Some(v) = self.spaced.get(&s) {
                        cols.extend(v);
                    }
                }
                cols.sort_unstable();
                cols.dedup();
                pick(&cols, ResolveStage::Alias).unwrap_or(Err(Unresolved::Missing))
            }
        }
    }

    /// Resolve a binding: the exact final header first, then the unique
    /// normalised match, then the unique alias match; an index must be inside
    /// the table (C1-047, C1-048).
    ///
    /// # Errors
    /// `E-MAP-COLUMN` when no column or several columns match at the first
    /// stage that finds any.
    pub fn resolve(&self, binding: &ColumnBinding) -> Result<Resolved, DataError> {
        self.find(binding)
            .map_err(|_| DataError::Mapping(MappingError::Column))
    }

    /// `binding` rewritten to the resolved column of this table (C1-049):
    /// `ByHeader` with the actual final header, or `Index` when the table has
    /// no header row.
    pub(crate) fn rewrite(
        &self,
        binding: &ColumnBinding,
        column: usize,
        has_header: bool,
    ) -> ColumnBinding {
        let mut b = binding.clone();
        b.column = if has_header {
            ColumnRef::ByHeader(self.headers[column].clone())
        } else {
            ColumnRef::Index(column)
        };
        b
    }
}

pub(crate) fn has_header(table: &Table) -> bool {
    table.header_decision.value != HeaderMode::Absent && !table.headers.is_empty()
}

/// An edit of a mapping (C1-043, C1-045).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MappingEdit {
    /// Bind a variable to a column of the table; replaces a binding of the key.
    Bind {
        /// Variable key.
        key: String,
        /// Column index in the table.
        column: usize,
        /// Keep a binding that is type-incompatible, with `W-MAP-FORCED`.
        force: bool,
    },
    /// Remove the binding of a key.
    Unbind {
        /// Variable key.
        key: String,
    },
    /// Set or clear the locale of a binding.
    SetLocale {
        /// Variable key.
        key: String,
        /// The locale; `None` clears it.
        locale: Option<LocaleTag>,
    },
    /// Set or clear the kind override of a binding.
    SetKind {
        /// Variable key.
        key: String,
        /// The override; `None` clears it.
        kind: Option<CellKind>,
    },
    /// Set the trim flag of a binding.
    SetTrim {
        /// Variable key.
        key: String,
        /// Trim.
        trim: bool,
    },
    /// Mark a column "not needed": it is not reported as unmapped.
    Ignore {
        /// Column index in the table.
        column: usize,
    },
}

/// A warning of an override (`W-MAP-FORCED`, `W-MAP-SECRET`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct MapWarning {
    /// Stable code.
    pub code: &'static str,
    /// The variable key.
    pub key: String,
}

/// The result of [`apply_overrides`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Overridden {
    /// The edited mapping.
    pub mapping: ColumnMapping,
    /// Headers marked "not needed" by `Ignore` edits, in edit order.
    pub ignore: Vec<String>,
    /// Warnings.
    pub warnings: Vec<MapWarning>,
}

/// Most edits accepted in one call.
pub const MAX_EDITS: usize = 1024;

/// Apply manual edits to a mapping; manual edits always win over proposals
/// (C1-043).
///
/// An edit that binds a pair that cannot work is rejected: an unknown key
/// (`E-MAP-UNKNOWN-KEY`), a `Counter` or `Qr` variable (`E-MAP-UNMAPPABLE`), a
/// column outside the table (`E-MAP-COLUMN`) or an incompatible type, meaning
/// fewer than half of the sampled cells convert (`E-MAP-INCOMPATIBLE`). Only
/// the last is overridden by `force`, which keeps the binding with
/// `W-MAP-FORCED`. Binding a `Secret` variable is allowed and warns
/// `W-MAP-SECRET` (C1-045). No edit sets the locale to `auto` unless the caller
/// passes it.
///
/// # Errors
/// The `E-MAP-*` errors above, `Cancelled` or `Timeout` from `budget`, and
/// `E-MAP-COLUMN` when `edits` holds more than [`MAX_EDITS`] edits.
pub fn apply_overrides(
    table: &Table,
    base: &ColumnMapping,
    edits: &[MappingEdit],
    decls: &[VariableDecl],
    locale: Option<LocaleTag>,
    budget: &Budget,
) -> Result<Overridden, DataError> {
    if edits.len() > MAX_EDITS {
        return Err(MappingError::Column.into());
    }
    let width = table.width();
    let resolver = ColumnResolver::with_width(table, width);
    let header = has_header(table);
    let mut out = Overridden {
        mapping: base.clone(),
        ignore: Vec::new(),
        warnings: Vec::new(),
    };
    let mut conformer: Option<Conformer<'_>> = None;
    for edit in edits {
        match edit {
            MappingEdit::Bind { key, column, force } => {
                let decl = decls
                    .iter()
                    .find(|d| d.key == *key)
                    .ok_or(MappingError::UnknownKey)?;
                if CellKind::for_variable(&decl.kind).is_none() {
                    return Err(MappingError::Unmappable.into());
                }
                if *column >= width {
                    return Err(MappingError::Column.into());
                }
                if conformer.is_none() {
                    let infer = InferOptions {
                        budget: budget.clone(),
                        include_samples: false,
                        ..InferOptions::default()
                    };
                    let types: Vec<InferredType> = table
                        .profile(&infer)?
                        .columns
                        .iter()
                        .map(|c| c.inferred)
                        .collect();
                    conformer = Some(Conformer::new(
                        table,
                        infer.sample_rows,
                        types,
                        budget.start(),
                    ));
                }
                let Some(conf) = conformer.as_mut() else {
                    continue;
                };
                let bound_locale = out
                    .mapping
                    .bindings
                    .iter()
                    .find(|b| b.key == *key)
                    .and_then(|b| b.locale)
                    .or(locale);
                let fit = conf.fit(*column, &decl.kind, bound_locale)?;
                if fit.is_some_and(|f| f.conformance < 500) {
                    if !force {
                        return Err(MappingError::Incompatible.into());
                    }
                    out.warnings.push(MapWarning {
                        code: "W-MAP-FORCED",
                        key: key.clone(),
                    });
                }
                if matches!(decl.kind, VariableKind::Secret { .. }) {
                    out.warnings.push(MapWarning {
                        code: "W-MAP-SECRET",
                        key: key.clone(),
                    });
                }
                let col_ref = if header {
                    ColumnRef::ByHeader(resolver.headers()[*column].clone())
                } else {
                    ColumnRef::Index(*column)
                };
                let binding = ColumnBinding::new(key.clone(), col_ref);
                match out.mapping.bindings.iter_mut().find(|b| b.key == *key) {
                    Some(b) => *b = binding,
                    None => out.mapping.bindings.push(binding),
                }
            }
            MappingEdit::Unbind { key } => {
                if !decls.iter().any(|d| d.key == *key) {
                    return Err(MappingError::UnknownKey.into());
                }
                out.mapping.bindings.retain(|b| b.key != *key);
            }
            MappingEdit::SetLocale { key, locale } => {
                binding_mut(&mut out.mapping, key)?.locale = *locale;
            }
            MappingEdit::SetKind { key, kind } => {
                binding_mut(&mut out.mapping, key)?.kind = *kind;
            }
            MappingEdit::SetTrim { key, trim } => {
                binding_mut(&mut out.mapping, key)?.trim = *trim;
            }
            MappingEdit::Ignore { column } => {
                let h = resolver
                    .headers()
                    .get(*column)
                    .ok_or(MappingError::Column)?;
                if !out.ignore.contains(h) {
                    out.ignore.push(h.clone());
                }
            }
        }
    }
    Ok(out)
}

fn binding_mut<'a>(
    m: &'a mut ColumnMapping,
    key: &str,
) -> Result<&'a mut ColumnBinding, DataError> {
    m.bindings
        .iter_mut()
        .find(|b| b.key == key)
        .ok_or_else(|| MappingError::UnknownKey.into())
}
