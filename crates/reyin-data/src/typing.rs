//! Typed values: locale-aware number, date, time and boolean parsing with
//! canonical output, and per-cell issues (spec F1 section 7, C1-071).
//!
//! The reader keeps text; typing happens here, when a column's target type is
//! known. A column's locale is declared by the caller: an absent locale means
//! "none declared" (RR-08). Without one, only locale-independent text is typed
//! (plain digits, ISO 8601 dates, 24-hour times, the base boolean words); text
//! whose reading depends on the locale fails the **column** once with
//! `E-LOCALE-REQUIRED`, never once per row. The explicit `auto` locale guesses
//! numbers (ambiguous ones warn `W-NUM-AMBIGUOUS`) and never guesses an
//! ambiguous date.

use serde::{Deserialize, Serialize};

use crate::budget::Budget;
use crate::error::{DataError, codes};
use crate::locale::{LocaleTag, all_locale_words};
use crate::number::{self, PLAIN, Shape};
use crate::table::{Cell, Severity, SourceKind, Table, clip_text};
use crate::temporal::{self, Ctx, Fail, Temporal};

/// What a column is typed as.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum TypeTarget {
    /// `true` or `false` (F1-075).
    Boolean,
    /// A whole number within `i64` (F1-071).
    Integer,
    /// An integer or a decimal.
    Number,
    /// A date or a datetime (the `Date` variable kind).
    Date,
    /// A datetime only.
    DateTime,
    /// A time of day.
    Time,
}

/// A typed cell value in its canonical form (C1-081).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
#[non_exhaustive]
pub enum Typed {
    /// A boolean.
    Boolean(bool),
    /// An exact integer.
    Integer(i64),
    /// A decimal: the exact canonical text (`-`, digits, `.`, digits, optional
    /// `e` exponent) and its `f64` rendering, converted only at the end with the
    /// documented precision note (F1-071).
    #[serde(rename_all = "camelCase")]
    Decimal {
        /// Exact canonical text.
        canonical: String,
        /// The nearest finite `f64`.
        value: f64,
    },
    /// `YYYY-MM-DD`.
    Date(String),
    /// `YYYY-MM-DDTHH:MM:SS[.mmm][offset]`.
    DateTime(String),
    /// `HH:MM:SS[.mmm]`.
    Time(String),
}

/// Why one cell could not be typed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TypingError {
    /// `E-NUM-FORMAT`, `E-DATE-FORMAT`, `E-DATE-YEAR2` or `E-BOOL-FORMAT`.
    Cell(&'static str),
    /// `E-LOCALE-REQUIRED`: valid in some locale, and none is declared.
    LocaleRequired,
}

impl TypingError {
    /// The stable code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Cell(c) => c,
            Self::LocaleRequired => codes::LOCALE_REQUIRED,
        }
    }
}

impl std::fmt::Display for TypingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code())
    }
}

impl std::error::Error for TypingError {}

/// A typed cell and its optional warning code (`W-NUM-AMBIGUOUS`).
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    /// The canonical value.
    pub value: Typed,
    /// A warning code, when the value was typed under a caveat.
    pub warning: Option<&'static str>,
}

/// Options of [`parse_cell`] and [`type_column`].
///
/// ```
/// use reyin_data::{LocaleTag, TypingOptions};
/// let mut o = TypingOptions::default();
/// assert_eq!(o.locale, None); // none declared (RR-08)
/// o.locale = Some(LocaleTag::PtBr);
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TypingOptions {
    /// The column locale; `None` means none declared.
    pub locale: Option<LocaleTag>,
    /// Two-digit years up to this value mean 20yy and above it 19yy; `None`
    /// makes a two-digit year `E-DATE-YEAR2` (F1-072).
    pub year_pivot: Option<u8>,
    /// How many per-cell issues are kept (the count stays exact).
    pub max_issues: usize,
    /// Wall-time allowance and cancellation, checked every 4,096 cells.
    pub budget: Budget,
}

impl Default for TypingOptions {
    fn default() -> Self {
        Self {
            locale: None,
            year_pivot: None,
            max_issues: 10_000,
            budget: Budget::default(),
        }
    }
}

fn number_error() -> TypingError {
    TypingError::Cell(codes::NUM_FORMAT)
}

/// Scan one number cell for its shape (and canonical text, with `out`).
pub(crate) fn number_shape(
    text: &str,
    kind: SourceKind,
    locale: Option<LocaleTag>,
    out: Option<&mut String>,
) -> Result<(Shape, Option<&'static str>), TypingError> {
    let scan = |spec: &number::NumSpec<'_>, w, out| {
        number::scan_number(text, spec, out)
            .map(|s| (s, w))
            .map_err(|_| number_error())
    };
    // JSON and workbook numbers always use `.` and no grouping (F1-074).
    if kind == SourceKind::Number {
        return scan(&PLAIN, None, out);
    }
    if !number::has_number_alphabet(text) {
        return Err(number_error());
    }
    match locale {
        None => {
            if text.chars().any(number::is_separator) {
                // A locale is requested only when some concrete locale reads
                // the text; otherwise it is simply not a number (RR-08).
                let readable = crate::locale::DEFAULT_LOCALES.iter().any(|l| {
                    number::locale_spec(*l)
                        .is_some_and(|spec| number::scan_number(text, &spec, None).is_ok())
                });
                return Err(if readable {
                    TypingError::LocaleRequired
                } else {
                    number_error()
                });
            }
            scan(&PLAIN, None, out)
        }
        Some(LocaleTag::Auto) => {
            let (spec, ambiguous) = number::auto_spec(text);
            scan(&spec, ambiguous.then_some(codes::W_NUM_AMBIGUOUS), out)
        }
        Some(l) => match number::locale_spec(l) {
            Some(spec) => scan(&spec, None, out),
            None => Err(number_error()),
        },
    }
}

fn parse_number(
    text: &str,
    kind: SourceKind,
    locale: Option<LocaleTag>,
    target: TypeTarget,
) -> Result<Parsed, TypingError> {
    let mut canon = String::new();
    let (shape, warning) = number_shape(text, kind, locale, Some(&mut canon))?;
    let value = if let (true, Some(v)) = (shape.integral, shape.int_value) {
        Typed::Integer(v)
    } else if target == TypeTarget::Integer {
        return Err(number_error());
    } else {
        let value: f64 = canon.parse().map_err(|_| number_error())?;
        if !value.is_finite() {
            return Err(number_error());
        }
        Typed::Decimal {
            canonical: canon,
            value,
        }
    };
    Ok(Parsed { value, warning })
}

/// Base boolean words, then the locale words of a declared locale (F1-075).
pub(crate) fn parse_bool(text: &str, locale: Option<LocaleTag>) -> Option<bool> {
    if text.len() > 16 {
        return None;
    }
    for (w, v) in [
        ("true", true),
        ("false", false),
        ("1", true),
        ("0", false),
        ("yes", true),
        ("no", false),
        ("on", true),
        ("off", false),
    ] {
        if text.eq_ignore_ascii_case(w) {
            return Some(v);
        }
    }
    let l = locale?;
    let matches = |w: &str| {
        if w.is_ascii() {
            text.eq_ignore_ascii_case(w)
        } else {
            !text.is_ascii() && text.to_lowercase() == w
        }
    };
    if l == LocaleTag::Auto {
        return all_locale_words().find(|(w, _)| matches(w)).map(|(_, v)| v);
    }
    let r = l.rules()?;
    if r.true_words.iter().any(|w| matches(w)) {
        Some(true)
    } else if r.false_words.iter().any(|w| matches(w)) {
        Some(false)
    } else {
        None
    }
}

/// Parse a temporal cell (the cell kind decides whether the locale applies).
pub(crate) fn temporal_class(
    text: &str,
    kind: SourceKind,
    locale: Option<LocaleTag>,
    pivot: Option<u8>,
    out: Option<&mut String>,
) -> Result<Temporal, TypingError> {
    // Workbook date cells bypass the locale: their text is ISO (F1-073).
    let typed_by_reader = matches!(
        kind,
        SourceKind::Date | SourceKind::DateTime | SourceKind::Time
    );
    let ctx = Ctx {
        locale: if typed_by_reader { None } else { locale },
        pivot: if typed_by_reader { None } else { pivot },
    };
    temporal::parse_temporal(text, ctx, out).map_err(|f| match f {
        // Such a cell holds ISO text; a numeric date there is malformed.
        Fail::NeedsLocale if typed_by_reader => TypingError::Cell(codes::DATE_FORMAT),
        Fail::Code(c) => TypingError::Cell(c),
        Fail::NeedsLocale => TypingError::LocaleRequired,
    })
}

fn parse_temporal_cell(
    text: &str,
    kind: SourceKind,
    target: TypeTarget,
    locale: Option<LocaleTag>,
    pivot: Option<u8>,
) -> Result<Parsed, TypingError> {
    let mut canon = String::new();
    let found = temporal_class(text, kind, locale, pivot, Some(&mut canon))?;
    let value = match (found, target) {
        (Temporal::Date, TypeTarget::Date) => Typed::Date(canon),
        (Temporal::DateTime, TypeTarget::Date | TypeTarget::DateTime) => Typed::DateTime(canon),
        (Temporal::Time, TypeTarget::Time) => Typed::Time(canon),
        _ => return Err(TypingError::Cell(codes::DATE_FORMAT)),
    };
    Ok(Parsed {
        value,
        warning: None,
    })
}

/// Type one **non-empty** cell for `target`.
///
/// `kind` is the cell's source kind: `Number` cells use `.` and no grouping
/// whatever the locale (F1-074), `Date`, `DateTime` and `Time` cells bypass the
/// locale (F1-073). Cell text is never trimmed (F1-002).
///
/// ```
/// use reyin_data::{LocaleTag, SourceKind, Typed, TypeTarget, TypingError, TypingOptions, parse_cell};
/// let mut o = TypingOptions::default();
/// // No locale declared: a decimal comma is not guessed.
/// assert_eq!(
///     parse_cell("1,234", SourceKind::Text, TypeTarget::Number, &o),
///     Err(TypingError::LocaleRequired)
/// );
/// o.locale = Some(LocaleTag::PtBr);
/// let p = parse_cell("1.234,5", SourceKind::Text, TypeTarget::Number, &o)?;
/// assert!(matches!(p.value, Typed::Decimal { ref canonical, .. } if canonical == "1234.5"));
/// let d = parse_cell("05/01/2026", SourceKind::Text, TypeTarget::Date, &o)?;
/// assert_eq!(d.value, Typed::Date("2026-01-05".into()));
/// # Ok::<(), TypingError>(())
/// ```
///
/// # Errors
/// [`TypingError`] with the F1 code of the failure.
pub fn parse_cell(
    text: &str,
    kind: SourceKind,
    target: TypeTarget,
    opts: &TypingOptions,
) -> Result<Parsed, TypingError> {
    match target {
        TypeTarget::Integer | TypeTarget::Number => parse_number(text, kind, opts.locale, target),
        TypeTarget::Date | TypeTarget::DateTime | TypeTarget::Time => {
            parse_temporal_cell(text, kind, target, opts.locale, opts.year_pivot)
        }
        TypeTarget::Boolean => parse_bool(text, opts.locale)
            .map(|b| Parsed {
                value: Typed::Boolean(b),
                warning: None,
            })
            .ok_or(TypingError::Cell(codes::BOOL_FORMAT)),
    }
}

/// The cell for a JSON string fed to a variable, as a flow does.
///
/// A string that is a plain dot decimal (`9.90`, `-1.5`, `10`; the rule JSON numbers and
/// `reyin --data` use, no grouping, no locale) is a `number` cell when the variable is a number,
/// so a shop API that sends prices as text can fill one. Any other text stays a text cell, which
/// a number variable refuses (`9,90` and `1,234.50` need a locale a flow cannot give).
#[must_use]
pub fn json_text_cell(text: &str, number_variable: bool) -> Cell {
    let plain = number_variable
        && parse_cell(
            text,
            SourceKind::Number,
            TypeTarget::Number,
            &TypingOptions::default(),
        )
        .is_ok();
    if plain {
        Cell::typed(text, SourceKind::Number)
    } else {
        Cell::text(text)
    }
}

/// One cell problem, identified by the persisted row number (F1-076).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CellIssue {
    /// `RowOrigin::row_no`: 1-based, counted before any filtering.
    pub row_no: u64,
    /// The physical line or sheet row, for display only.
    pub source_line: u64,
    /// The column index.
    pub column: usize,
    /// The stable code.
    pub code: String,
    /// Error or warning.
    pub severity: Severity,
    /// At most 40 characters of the cell.
    pub text: String,
}

/// A column that needs a locale and has none declared (reported once).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct LocaleRequired {
    /// How many cells depend on the locale.
    pub cells: u64,
    /// `row_no` of the first such cell.
    pub first_row_no: u64,
}

/// The result of [`type_column`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct TypedColumn {
    /// The column index.
    pub column: usize,
    /// The target.
    pub target: TypeTarget,
    /// One entry per table row: the value, or `None` for an empty or untyped cell.
    pub values: Vec<Option<Typed>>,
    /// Per-cell issues, at most `max_issues` kept.
    pub issues: Vec<CellIssue>,
    /// The exact number of per-cell issues, kept or not.
    pub issue_count: u64,
    /// `E-LOCALE-REQUIRED`, once, when cells need a locale (RR-08, C1-071).
    pub locale_required: Option<LocaleRequired>,
    /// The cells typed without a problem.
    pub typed: u64,
}

/// Type every cell of one column; empty cells stay `None` without an issue.
///
/// Cells that need a locale none was declared for do not produce per-row
/// issues: the column reports `E-LOCALE-REQUIRED` once (C1-071). The budget is
/// checked every 4,096 cells; a cancelled call returns no partial output.
///
/// # Errors
/// `E-MAP-COLUMN` when `column` is outside the table; `Cancelled` or `Timeout`.
pub fn type_column(
    table: &Table,
    column: usize,
    target: TypeTarget,
    opts: &TypingOptions,
) -> Result<TypedColumn, DataError> {
    if column >= table.width() {
        return Err(crate::error::MappingError::Column.into());
    }
    let clock = opts.budget.start();
    let mut out = TypedColumn {
        column,
        target,
        values: Vec::with_capacity(table.rows.len()),
        issues: Vec::new(),
        issue_count: 0,
        locale_required: None,
        typed: 0,
    };
    for (n, row) in table.rows.iter().enumerate() {
        if n.is_multiple_of(4096) {
            clock.check()?;
        }
        let Some(cell) = row.cells.get(column).filter(|c| !c.text.is_empty()) else {
            out.values.push(None);
            continue;
        };
        match parse_cell(&cell.text, cell.kind, target, opts) {
            Ok(p) => {
                out.typed += 1;
                if let Some(w) = p.warning {
                    push_issue(
                        &mut out,
                        opts,
                        row,
                        column,
                        w,
                        Severity::Warning,
                        &cell.text,
                    );
                }
                out.values.push(Some(p.value));
            }
            Err(TypingError::LocaleRequired) => {
                let r = out.locale_required.get_or_insert(LocaleRequired {
                    cells: 0,
                    first_row_no: row.origin.row_no(),
                });
                r.cells += 1;
                out.values.push(None);
            }
            Err(TypingError::Cell(code)) => {
                push_issue(
                    &mut out,
                    opts,
                    row,
                    column,
                    code,
                    Severity::Error,
                    &cell.text,
                );
                out.values.push(None);
            }
        }
    }
    clock.check()?;
    Ok(out)
}

fn push_issue(
    out: &mut TypedColumn,
    opts: &TypingOptions,
    row: &crate::table::Row,
    column: usize,
    code: &'static str,
    severity: Severity,
    text: &str,
) {
    out.issue_count += 1;
    if out.issues.len() < opts.max_issues {
        out.issues.push(CellIssue {
            row_no: row.origin.row_no(),
            source_line: row.origin.line,
            column,
            code: code.to_owned(),
            severity,
            text: clip_text(text),
        });
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::limits::Limits;
    use crate::table::{Format, SourceInfo, TableBuilder};

    fn table(cells: &[&str]) -> Table {
        let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
        b.headers(["v"]).unwrap();
        for (i, c) in cells.iter().enumerate() {
            b.push_text_row(i as u64 + 10, [*c]).unwrap();
        }
        b.finish()
    }

    fn with(l: Option<LocaleTag>) -> TypingOptions {
        TypingOptions {
            locale: l,
            ..TypingOptions::default()
        }
    }

    #[test]
    fn same_numbers_in_every_locale() {
        let cases = [
            (LocaleTag::En, ["1,234.5", "-0.5", "1,234,567.89", "0"]),
            (LocaleTag::PtBr, ["1.234,5", "-0,5", "1.234.567,89", "0"]),
            (LocaleTag::De, ["1.234,5", "-0,5", "1.234.567,89", "0"]),
            (
                LocaleTag::Fr,
                ["1\u{202F}234,5", "-0,5", "1\u{00A0}234\u{202F}567,89", "0"],
            ),
            (LocaleTag::Es, ["1.234,5", "-0,5", "1.234.567,89", "0"]),
        ];
        for (l, vals) in cases {
            let t = table(&vals);
            let c = type_column(&t, 0, TypeTarget::Number, &with(Some(l))).unwrap();
            assert_eq!(c.issue_count, 0, "{l}");
            let canon: Vec<String> = c
                .values
                .iter()
                .map(|v| match v.as_ref().unwrap() {
                    Typed::Decimal { canonical, .. } => canonical.clone(),
                    Typed::Integer(i) => i.to_string(),
                    other => panic!("{other:?}"),
                })
                .collect();
            assert_eq!(canon, ["1234.5", "-0.5", "1234567.89", "0"], "{l}");
        }
    }

    #[test]
    fn no_locale_fails_the_column_once() {
        let t = table(&["12,50", "3,5", "7", "1.234"]);
        let c = type_column(&t, 0, TypeTarget::Number, &with(None)).unwrap();
        assert_eq!(c.issue_count, 0);
        let r = c.locale_required.unwrap();
        assert_eq!((r.cells, r.first_row_no), (3, 1));
        assert_eq!(c.values[2], Some(Typed::Integer(7)));
        assert_eq!(c.values[0], None);
    }

    #[test]
    fn plain_integers_need_no_locale() {
        let t = table(&["1", "-5", "+7", "123456789012", "1e3"]);
        let c = type_column(&t, 0, TypeTarget::Number, &with(None)).unwrap();
        assert!(c.locale_required.is_none());
        assert_eq!(c.typed, 5);
    }

    #[test]
    fn ambiguity_is_deterministic_per_locale_and_warned_in_auto() {
        let t = table(&["1,234", "1.234"]);
        let get = |l| {
            type_column(&t, 0, TypeTarget::Number, &with(Some(l)))
                .unwrap()
                .values
        };
        assert_eq!(get(LocaleTag::En)[0], Some(Typed::Integer(1234)));
        assert!(
            matches!(&get(LocaleTag::En)[1], Some(Typed::Decimal{canonical, ..}) if canonical == "1.234")
        );
        assert!(
            matches!(&get(LocaleTag::De)[0], Some(Typed::Decimal{canonical, ..}) if canonical == "1.234")
        );
        assert_eq!(get(LocaleTag::De)[1], Some(Typed::Integer(1234)));
        let c = type_column(&t, 0, TypeTarget::Number, &with(Some(LocaleTag::Auto))).unwrap();
        assert_eq!(c.typed, 2);
        assert_eq!(c.issue_count, 2);
        assert!(
            c.issues
                .iter()
                .all(|i| i.code == "W-NUM-AMBIGUOUS" && i.severity == Severity::Warning)
        );
    }

    #[test]
    fn issues_carry_row_no_and_line() {
        let t = table(&["", "x", "5"]);
        let c = type_column(&t, 0, TypeTarget::Number, &with(None)).unwrap();
        assert_eq!(c.issues.len(), 1);
        let i = &c.issues[0];
        assert_eq!(
            (i.row_no, i.source_line, i.code.as_str()),
            (2, 11, "E-NUM-FORMAT")
        );
        assert_eq!(i.text, "x");
    }

    #[test]
    fn issue_cap_keeps_the_exact_count() {
        let t = table(&["x"; 50]);
        let mut o = with(None);
        o.max_issues = 3;
        let c = type_column(&t, 0, TypeTarget::Integer, &o).unwrap();
        assert_eq!((c.issues.len(), c.issue_count), (3, 50));
    }

    #[test]
    fn integers_stay_exact_and_overflow_is_an_error() {
        let t = table(&["9223372036854775807", "9223372036854775808", "1.5"]);
        let c = type_column(&t, 0, TypeTarget::Integer, &with(Some(LocaleTag::En))).unwrap();
        assert_eq!(c.values[0], Some(Typed::Integer(i64::MAX)));
        assert_eq!(c.issue_count, 2);
    }

    #[test]
    fn booleans_and_locale_words() {
        let t = table(&["TRUE", "no", "sim", "nao", "ja", "oui", "si", "maybe"]);
        let none = type_column(&t, 0, TypeTarget::Boolean, &with(None)).unwrap();
        assert_eq!(none.typed, 2);
        assert_eq!(none.issue_count, 6);
        let br = type_column(&t, 0, TypeTarget::Boolean, &with(Some(LocaleTag::PtBr))).unwrap();
        assert_eq!(br.values[2], Some(Typed::Boolean(true)));
        assert_eq!(br.values[3], Some(Typed::Boolean(false)));
        assert_eq!(br.values[4], None);
        let auto = type_column(&t, 0, TypeTarget::Boolean, &with(Some(LocaleTag::Auto))).unwrap();
        assert_eq!(auto.typed, 7);
        assert_eq!(auto.issues[0].code, "E-BOOL-FORMAT");
        let fr = type_column(&t, 0, TypeTarget::Boolean, &with(Some(LocaleTag::Fr))).unwrap();
        assert_eq!(fr.values[5], Some(Typed::Boolean(true)));
    }

    #[test]
    fn dates_need_a_declared_locale_unless_iso() {
        let t = table(&["2026-01-05", "05/01/2026", "05/01/26"]);
        let none = type_column(&t, 0, TypeTarget::Date, &with(None)).unwrap();
        assert_eq!(none.values[0], Some(Typed::Date("2026-01-05".into())));
        assert_eq!(none.locale_required.as_ref().unwrap().cells, 2);
        assert_eq!(none.issue_count, 0);
        let en = type_column(&t, 0, TypeTarget::Date, &with(Some(LocaleTag::En))).unwrap();
        assert_eq!(en.values[1], Some(Typed::Date("2026-05-01".into())));
        assert_eq!(en.issues[0].code, "E-DATE-YEAR2");
        let pt = type_column(&t, 0, TypeTarget::Date, &with(Some(LocaleTag::PtBr))).unwrap();
        assert_eq!(pt.values[1], Some(Typed::Date("2026-01-05".into())));
    }

    #[test]
    fn workbook_kinds_bypass_the_locale() {
        let o = with(Some(LocaleTag::De));
        let p = parse_cell("2026-01-05", SourceKind::Date, TypeTarget::Date, &o).unwrap();
        assert_eq!(p.value, Typed::Date("2026-01-05".into()));
        let p = parse_cell("1234.5", SourceKind::Number, TypeTarget::Number, &o).unwrap();
        assert!(matches!(p.value, Typed::Decimal { value, .. } if (value - 1234.5).abs() < 1e-9));
        // The same text read as de text is a grouped integer pair, not a decimal.
        assert!(parse_cell("1234.5", SourceKind::Text, TypeTarget::Number, &o).is_err());
    }

    #[test]
    fn date_target_accepts_datetime_but_datetime_target_not_date() {
        let o = with(None);
        assert!(
            parse_cell(
                "2026-01-05T10:00:00",
                SourceKind::Text,
                TypeTarget::Date,
                &o
            )
            .is_ok()
        );
        assert!(parse_cell("2026-01-05", SourceKind::Text, TypeTarget::DateTime, &o).is_err());
        assert!(parse_cell("10:00", SourceKind::Text, TypeTarget::Time, &o).is_ok());
    }

    #[test]
    fn bad_column_and_cancellation() {
        let t = table(&["1"]);
        assert!(type_column(&t, 5, TypeTarget::Number, &with(None)).is_err());
        let tok = crate::CancelToken::new();
        tok.cancel();
        let mut o = with(None);
        o.budget.cancel = Some(tok);
        assert!(matches!(
            type_column(&t, 0, TypeTarget::Number, &o),
            Err(DataError::Cancelled)
        ));
    }

    #[test]
    fn q02_locale_required_only_when_some_locale_reads_the_text() {
        let o = with(None);
        for bad in ["12 ", " ", "10 - 20", "1 2", "...", "1,2,3,4"] {
            assert_eq!(
                parse_cell(bad, SourceKind::Text, TypeTarget::Number, &o),
                Err(TypingError::Cell("E-NUM-FORMAT")),
                "{bad:?}"
            );
        }
        for ok in ["1,5", "1.5", "1.234"] {
            assert_eq!(
                parse_cell(ok, SourceKind::Text, TypeTarget::Number, &o),
                Err(TypingError::LocaleRequired),
                "{ok}"
            );
        }
        for bad in ["31/02/2026", "99/99/2026", "not a date"] {
            assert_eq!(
                parse_cell(bad, SourceKind::Text, TypeTarget::Date, &o),
                Err(TypingError::Cell("E-DATE-FORMAT")),
                "{bad}"
            );
        }
        assert_eq!(
            parse_cell("05/01/2026", SourceKind::Text, TypeTarget::Date, &o),
            Err(TypingError::LocaleRequired)
        );
        // One bad cell does not turn the column into a locale request.
        let t = table(&["12 ", "7"]);
        let c = type_column(&t, 0, TypeTarget::Number, &o).unwrap();
        assert!(c.locale_required.is_none());
        assert_eq!(c.issue_count, 1);
    }

    #[test]
    fn q07_reader_typed_date_cells_must_be_iso() {
        let o = with(Some(LocaleTag::En));
        assert!(parse_cell("2026-01-05", SourceKind::Date, TypeTarget::Date, &o).is_ok());
        assert_eq!(
            parse_cell("05/01/2026", SourceKind::Date, TypeTarget::Date, &o),
            Err(TypingError::Cell("E-DATE-FORMAT"))
        );
    }

    #[test]
    fn q10_negative_formats_pivot_hostile_length_and_json_canonical() {
        let o = with(Some(LocaleTag::En));
        for bad in ["(1,5)", "1,5-", "\u{2212}5", "\u{0661}\u{0662}", "\u{FF11}"] {
            assert!(
                parse_cell(bad, SourceKind::Text, TypeTarget::Number, &o).is_err(),
                "{bad}"
            );
        }
        let mut p = with(Some(LocaleTag::PtBr));
        p.year_pivot = Some(49);
        let t = table(&["05/01/26", "05/01/75"]);
        let c = type_column(&t, 0, TypeTarget::Date, &p).unwrap();
        assert_eq!(c.values[0], Some(Typed::Date("2026-01-05".into())));
        assert_eq!(c.values[1], Some(Typed::Date("1975-01-05".into())));
        // 64 KiB cells: bounded, an error and never a panic.
        let long = "9".repeat(65_536);
        assert!(parse_cell(&long, SourceKind::Text, TypeTarget::Number, &o).is_err());
        let long_dec = format!("1.{}", "5".repeat(65_000));
        let _ = parse_cell(&long_dec, SourceKind::Text, TypeTarget::Number, &o);
        let huge_exp = format!("1e{}", "9".repeat(5_000));
        assert!(parse_cell(&huge_exp, SourceKind::Text, TypeTarget::Number, &o).is_err());
        assert!(parse_cell(&"1".repeat(70), SourceKind::Text, TypeTarget::Date, &o).is_err());
        // Canonical decimals are valid JSON numbers.
        for v in ["1,234.5", "-0.5", "1e3", "1.5e-3", "12"] {
            let p = parse_cell(v, SourceKind::Text, TypeTarget::Number, &o).unwrap();
            let text = match p.value {
                Typed::Decimal { canonical, .. } => canonical,
                Typed::Integer(i) => i.to_string(),
                other => panic!("{other:?}"),
            };
            assert!(
                serde_json::from_str::<serde_json::Number>(&text).is_ok(),
                "{text}"
            );
        }
    }

    #[test]
    fn locale_tags_round_trip() {
        for l in crate::locale::DEFAULT_LOCALES {
            assert_eq!(LocaleTag::parse(l.as_str()).unwrap(), l);
            let j = serde_json::to_string(&l).unwrap();
            assert_eq!(serde_json::from_str::<LocaleTag>(&j).unwrap(), l);
        }
        assert!(serde_json::from_str::<LocaleTag>("\"EN\"").is_err());
    }
}
