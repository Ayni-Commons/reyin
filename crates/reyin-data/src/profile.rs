//! Table profile and type inference (spec C1 section 4, C1-010 to C1-016).
//!
//! [`Table::profile`] never modifies a cell, never guesses a locale and never
//! panics on hostile text. Work is bounded by the table limits: one pass over
//! the cells for the statistics, one pass over a deterministic sample for the
//! type conformance, both honouring the [`Budget`](crate::Budget) every 4,096
//! cells.
//!
//! The header-group rule of C1-011 (a header that normalises into the synonym
//! groups `sku`, `barcode`, `order_number` or `phone` makes the column an
//! `Identifier`, never an `Integer`) and the F2-030 `fingerprint` of the final
//! headers (C1-017) use the F2 name normalisation.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::budget::Budget;
use crate::charclass::{is_bidi, is_control, is_printer, is_zero_width};
use crate::error::DataError;
use crate::locale::{DEFAULT_LOCALES, LocaleTag};
use crate::table::{HeaderDecision, SourceKind, Table, clip_text};
use crate::temporal::Temporal;
use crate::typing::{number_shape, parse_bool, temporal_class};

/// Threshold (milli) at which a type wins (C1-010).
pub const TYPE_THRESHOLD: u16 = 950;
/// Hard cap on `sample_values`.
const MAX_SAMPLE_VALUES: usize = 64;
/// The text that replaces a sample once its column is bound to a Secret.
pub const SAMPLE_MASK: &str = "\u{2022}\u{2022}\u{2022}";

/// Options of [`Table::profile`] (C1 section 2.4).
///
/// ```
/// use reyin_data::InferOptions;
/// let o = InferOptions::default();
/// assert_eq!((o.sample_rows, o.max_distinct, o.sample_values), (10_000, 1_000, 8));
/// assert_eq!(o.locales.len(), 5);
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct InferOptions {
    /// Candidate locales for the numeric and date fit; the default is the five
    /// of F1 section 7.1. An empty list fits no locale: only locale-independent
    /// text conforms. `auto` may be listed; it is never suggested.
    pub locales: Vec<LocaleTag>,
    /// Rows sampled for type conformance (default 10,000; at least 1).
    pub sample_rows: usize,
    /// Distinct values counted exactly up to this many (default 1,000).
    pub max_distinct: usize,
    /// Sample values kept per column (default 8, at most 64).
    pub sample_values: usize,
    /// Fill `samples`; RPC and CLI callers keep this false unless asked (C1-015).
    pub include_samples: bool,
    /// Cancellation and wall-time allowance (C1-092).
    pub budget: Budget,
}

impl Default for InferOptions {
    fn default() -> Self {
        Self {
            locales: DEFAULT_LOCALES.to_vec(),
            sample_rows: 10_000,
            max_distinct: 1_000,
            sample_values: 8,
            include_samples: true,
            budget: Budget::default(),
        }
    }
}

/// The inferred type of a column (C1-010).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum InferredType {
    /// No non-empty cell.
    Empty,
    /// Boolean words.
    Boolean,
    /// Whole numbers.
    Integer,
    /// Numbers, some with a decimal part.
    Decimal,
    /// Dates.
    Date,
    /// Dates with a time.
    DateTime,
    /// Times of day.
    Time,
    /// Digit strings that must stay text: a leading zero or twelve or more digits.
    Identifier,
    /// Text with line breaks.
    Multiline,
    /// Anything else.
    Text,
}

/// How well a column fits one candidate locale (milli).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct LocaleFit {
    /// The candidate.
    pub locale: LocaleTag,
    /// Conformance of the chosen type, 0 to 1000.
    pub conformance: u16,
}

/// Counts of cells with notable characters, over all rows (C1-016). Cells are
/// never modified.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ColumnFlags {
    /// Cells with a control character (F1-085).
    pub control: u64,
    /// Cells with a bidirectional control or U+2028 or U+2029.
    pub bidi: u64,
    /// Cells with a zero-width character.
    pub zero_width: u64,
    /// Cells with ESC, GS, FS, DLE or CAN (F1-086).
    pub printer: u64,
    /// Cells that are digits with a leading zero.
    pub leading_zero: u64,
    /// Cells with leading or trailing whitespace.
    pub whitespace: u64,
}

/// The profile of one column.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ColumnProfile {
    /// Position in the table.
    pub index: usize,
    /// The header, or the generated `column_N`.
    pub header: String,
    /// The inferred type.
    pub inferred: InferredType,
    /// Milli. For a typed column, its conformance over the sampled non-empty
    /// cells; for `Text`, 1000 minus the best conformance of any other type;
    /// for `Empty`, 1000.
    pub confidence: u16,
    /// Non-empty cells, all rows.
    pub non_empty: u64,
    /// Empty cells, all rows.
    pub empty: u64,
    /// Distinct non-empty values, exact up to `max_distinct`, else `None`.
    pub distinct: Option<u64>,
    /// Shortest non-empty cell, in characters.
    pub min_len: u64,
    /// Longest cell, in characters.
    pub max_len: u64,
    /// 95th percentile of the non-empty lengths, in characters.
    pub p95_len: u64,
    /// Any cell has LF or CR.
    pub has_newline: bool,
    /// Conformance per candidate locale for the chosen numeric, date or boolean type.
    pub locale_fit: Vec<LocaleFit>,
    /// Set only when exactly one candidate reaches 950 on any reading of the
    /// numbers or dates and every other is below. Never set when readings
    /// differ by locale (`1,250` is 1250 or 1.25): see `ambiguous_locales`.
    pub suggested_locale: Option<LocaleTag>,
    /// The candidates that each parse the whole column but disagree on at
    /// least one value. A non-empty list means the user must declare a locale.
    pub ambiguous_locales: Vec<LocaleTag>,
    /// Character counts.
    pub flags: ColumnFlags,
    /// Up to `sample_values` distinct non-empty cells, each at most 40
    /// characters, in first-seen order.
    pub samples: Vec<String>,
}

impl ColumnProfile {
    /// Replace every sample by [`SAMPLE_MASK`], for a column bound to a Secret (C1-015).
    pub fn mask_samples(&mut self) {
        for s in &mut self.samples {
            SAMPLE_MASK.clone_into(s);
        }
    }
}

/// The profile of a table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct TableProfile {
    /// One entry per column.
    pub columns: Vec<ColumnProfile>,
    /// Rows of the table.
    pub rows: u64,
    /// Rows sampled for type conformance.
    pub sampled: u64,
    /// The header decision of the reader, with its reason and whether the user
    /// must confirm it (F1-024).
    pub header_decision: HeaderDecision,
    /// `sha256:` fingerprint of the final headers, generated names included
    /// (F2-030, C1-017).
    pub fingerprint: String,
}

impl TableProfile {
    /// The same profile with every sample removed, for RPC and CLI responses (C1-015).
    #[must_use]
    pub fn without_samples(mut self) -> Self {
        for c in &mut self.columns {
            c.samples.clear();
        }
        self
    }
}

/// Deterministic sample of row positions (C1-014): all rows when `n <= s`,
/// else the first 100, the last 100 and a stride sample of the rest, `s` in total.
pub(crate) fn sample_indices(n: usize, s: usize) -> Vec<usize> {
    if n <= s {
        return (0..n).collect();
    }
    let first = 100.min(s / 2);
    let last = 100.min(s - first);
    let cap = s - first - last;
    let mut v = Vec::with_capacity(s);
    v.extend(0..first);
    let stride = n.div_ceil(s).max(1);
    let mut i = first;
    let end = n - last;
    let mut mid = 0;
    while i < end && mid < cap {
        v.push(i);
        i += stride;
        mid += 1;
    }
    v.extend(end..n);
    v
}

/// Per-candidate conformance counters of one column.
#[derive(Clone, Copy, Default)]
struct Counts {
    boolean: u64,
    int: u64,
    num: u64,
    date: u64,
    datetime: u64,
    time: u64,
    /// Digit-only cells that are not numbers under this candidate.
    digit_extra: u64,
}

fn milli(count: u64, of: u64) -> u16 {
    if of == 0 {
        return 0;
    }
    u16::try_from(count.saturating_mul(1000) / of).unwrap_or(1000)
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Identifier-like text that numeric parsing would rewrite: E.164
/// phone numbers with a leading `+`, plain-space grouped digits (`555 123 456`)
/// and digit strings of twelve or more digits split by spaces.
fn identifier_like(text: &str) -> bool {
    let digits = text.bytes().filter(u8::is_ascii_digit).count();
    let spaced = |c: char| matches!(c, ' ' | '\u{00A0}' | '\u{202F}');
    let only_digits_spaces = text.chars().all(|c| c.is_ascii_digit() || spaced(c));
    if only_digits_spaces && text.contains(' ') {
        return true;
    }
    if only_digits_spaces && digits >= 12 {
        return true;
    }
    text.starts_with('+')
        && digits >= 8
        && text[1..]
            .chars()
            .all(|c| c.is_ascii_digit() || spaced(c) || matches!(c, '-' | '.'))
}

/// The canonical reading of `text` under one candidate, for disagreement
/// checks: a number, else a date or time.
fn reading(text: &str, loc: Option<LocaleTag>) -> Option<String> {
    let mut s = String::new();
    if number_shape(text, SourceKind::Text, loc, Some(&mut s)).is_ok() {
        return Some(s);
    }
    temporal_class(text, SourceKind::Text, loc, None, Some(&mut s))
        .ok()
        .map(|_| s)
}

fn classify(c: &mut Counts, text: &str, kind: SourceKind, loc: Option<LocaleTag>) {
    if kind == SourceKind::Bool || parse_bool(text, loc).is_some() {
        c.boolean += 1;
    }
    let num_ok = match number_shape(text, kind, loc, None) {
        Ok((shape, _)) => {
            c.num += 1;
            if shape.integral {
                c.int += 1;
            }
            true
        }
        Err(_) => false,
    };
    if !num_ok && (all_digits(text) || identifier_like(text)) {
        c.digit_extra += 1;
    }
    match temporal_class(text, kind, loc, None, None) {
        Ok(Temporal::Date) => c.date += 1,
        Ok(Temporal::DateTime) => c.datetime += 1,
        Ok(Temporal::Time) => c.time += 1,
        Err(_) => {}
    }
}

fn tick(visited: &mut u64, clock: &crate::budget::BudgetClock) -> Result<(), DataError> {
    *visited += 1;
    if visited.is_multiple_of(4096) {
        clock.check()?;
    }
    Ok(())
}

impl Table {
    /// Profile every column: statistics, inferred type with confidence, locale
    /// fit, flags and samples. The header decision of the reader is carried in
    /// the result.
    ///
    /// Locale fit is reported for every candidate and a locale is suggested
    /// only when exactly one candidate fits (C1-013); the profile never decides
    /// one for the caller.
    ///
    /// ```
    /// # #[cfg(feature = "csv")]
    /// # {
    /// use reyin_data::{Format, InferOptions, InferredType, LocaleTag, ReadOptions, Source, read};
    ///
    /// let csv = b"sku,price,day\n001,\"12,50\",05/01/2026\n002,\"3,25\",13/01/2026\n";
    /// let table = read(Source::Bytes(csv), &ReadOptions::for_format(Format::Csv))?;
    /// let profile = table.profile(&InferOptions::default())?;
    /// assert_eq!(profile.columns[0].inferred, InferredType::Identifier);
    /// // Both decimal-comma locales fit; the profile does not pick one.
    /// assert_eq!(profile.columns[1].inferred, InferredType::Decimal);
    /// assert_eq!(profile.columns[1].suggested_locale, None);
    /// // Only day-first locales read 13/01/2026.
    /// assert_eq!(profile.columns[2].inferred, InferredType::Date);
    /// assert!(profile.columns[2].locale_fit.iter().any(|f| f.locale == LocaleTag::En && f.conformance < 950));
    /// # }
    /// # Ok::<(), reyin_data::DataError>(())
    /// ```
    ///
    /// # Errors
    /// `Cancelled` or `Timeout` from the budget; no partial profile is returned.
    pub fn profile(&self, opts: &InferOptions) -> Result<TableProfile, DataError> {
        let clock = opts.budget.start();
        let mut visited = 0u64;
        let width = self.width();
        let sample_rows = opts.sample_rows.max(1);
        let sample_values = opts.sample_values.min(MAX_SAMPLE_VALUES);
        let sample = sample_indices(self.rows.len(), sample_rows);

        let mut candidates: Vec<Option<LocaleTag>> = Vec::new();
        for l in &opts.locales {
            if !candidates.contains(&Some(*l)) {
                candidates.push(Some(*l));
            }
        }
        if candidates.is_empty() {
            candidates.push(None);
        }

        let mut lens: Vec<u32> = Vec::new();
        let mut columns = Vec::with_capacity(width);
        for index in 0..width {
            let header = match self.headers.get(index) {
                Some(h) if !h.is_empty() => h.clone(),
                _ => format!("column_{}", index + 1),
            };
            // Pass 1: statistics over every row.
            lens.clear();
            let mut flags = ColumnFlags::default();
            let mut has_newline = false;
            let mut long_digits = false;
            let mut empty = 0u64;
            let mut distinct: HashSet<&str> = HashSet::new();
            let mut distinct_over = false;
            let mut samples: Vec<&str> = Vec::new();
            for row in &self.rows {
                tick(&mut visited, &clock)?;
                let text = row.cells.get(index).map_or("", |c| c.text.as_str());
                if text.is_empty() {
                    empty += 1;
                    continue;
                }
                let is_number_kind = row.cells[index].kind == SourceKind::Number;
                lens.push(u32::try_from(text.chars().count()).unwrap_or(u32::MAX));
                let (mut ctl, mut bidi, mut zw, mut pr) = (false, false, false, false);
                for ch in text.chars() {
                    ctl |= is_control(ch);
                    bidi |= is_bidi(ch);
                    zw |= is_zero_width(ch);
                    pr |= is_printer(ch);
                    has_newline |= ch == '\n' || ch == '\r';
                }
                flags.control += u64::from(ctl);
                flags.bidi += u64::from(bidi);
                flags.zero_width += u64::from(zw);
                flags.printer += u64::from(pr);
                let digits = all_digits(text);
                if digits && !is_number_kind && text.len() > 1 && text.starts_with('0') {
                    flags.leading_zero += 1;
                }
                long_digits |= (digits && text.len() >= 12) || identifier_like(text);
                if text.starts_with(char::is_whitespace) || text.ends_with(char::is_whitespace) {
                    flags.whitespace += 1;
                }
                if !distinct_over {
                    distinct.insert(text);
                    if distinct.len() > opts.max_distinct {
                        distinct_over = true;
                        distinct = HashSet::new();
                    }
                }
                if samples.len() < sample_values && !samples.contains(&text) {
                    samples.push(text);
                }
            }
            let non_empty = lens.len() as u64;
            lens.sort_unstable();
            let min_len = lens.first().copied().map_or(0, u64::from);
            let max_len = lens.last().copied().map_or(0, u64::from);
            let p95_len = if lens.is_empty() {
                0
            } else {
                u64::from(lens[(lens.len() * 95).div_ceil(100).saturating_sub(1)])
            };

            // Pass 2: conformance over the deterministic sample. A sparse column
            // that the row sample misses falls back to a sample of its non-empty rows.
            let filled = |r: usize| {
                self.rows[r]
                    .cells
                    .get(index)
                    .is_some_and(|c| !c.text.is_empty())
            };
            let mut pass2: &[usize] = &sample;
            let fallback: Vec<usize>;
            if non_empty > 0 && !sample.iter().any(|&r| filled(r)) {
                let mut ne = Vec::new();
                for r in 0..self.rows.len() {
                    tick(&mut visited, &clock)?;
                    if filled(r) {
                        ne.push(r);
                    }
                }
                fallback = sample_indices(ne.len(), sample_rows)
                    .into_iter()
                    .map(|i| ne[i])
                    .collect();
                pass2 = &fallback;
            }
            let n = candidates.len();
            let mut counts = vec![Counts::default(); n];
            let mut differ = vec![false; n * n];
            let mut sampled_non_empty = 0u64;
            for &r in pass2 {
                tick(&mut visited, &clock)?;
                let Some(cell) = self.rows[r].cells.get(index) else {
                    continue;
                };
                if cell.text.is_empty() {
                    continue;
                }
                sampled_non_empty += 1;
                for (c, loc) in counts.iter_mut().zip(&candidates) {
                    classify(c, &cell.text, cell.kind, *loc);
                }
                // Do the candidates read this text differently? Plain digits and
                // typed cells read the same everywhere.
                if n > 1
                    && cell.kind == SourceKind::Text
                    && !cell.text.bytes().all(|b| b.is_ascii_digit())
                {
                    let reads: Vec<Option<String>> =
                        candidates.iter().map(|l| reading(&cell.text, *l)).collect();
                    for i in 0..n {
                        for j in i + 1..n {
                            if let (Some(a), Some(b)) = (&reads[i], &reads[j])
                                && a != b
                            {
                                differ[i * n + j] = true;
                            }
                        }
                    }
                }
            }

            let identifier_flag = flags.leading_zero > 0
                || long_digits
                || crate::synonyms::is_identifier_header(&crate::normalize::spaced_form(&header));
            let (inferred, confidence, fit_of) = decide(
                non_empty,
                sampled_non_empty,
                identifier_flag,
                has_newline,
                &counts,
            );
            let mut locale_fit = Vec::new();
            let mut suggested_locale = None;
            let mut ambiguous_locales = Vec::new();
            if let Some(pick) = fit_of {
                let mut hits: Vec<usize> = Vec::new();
                for (i, (c, loc)) in counts.iter().zip(&candidates).enumerate() {
                    if let Some(l) = loc {
                        let conformance = milli(pick(c), sampled_non_empty);
                        locale_fit.push(LocaleFit {
                            locale: *l,
                            conformance,
                        });
                        if conformance >= TYPE_THRESHOLD && *l != LocaleTag::Auto {
                            hits.push(i);
                        }
                    }
                }
                if let [only] = hits[..] {
                    // Exactly one candidate reads the column at all.
                    suggested_locale = candidates[only];
                } else if hits
                    .iter()
                    .enumerate()
                    .any(|(k, &i)| hits[k + 1..].iter().any(|&j| differ[i * n + j]))
                {
                    ambiguous_locales = hits.iter().filter_map(|&i| candidates[i]).collect();
                }
            }
            columns.push(ColumnProfile {
                index,
                header,
                inferred,
                confidence,
                non_empty,
                empty,
                distinct: (!distinct_over).then_some(distinct.len() as u64),
                min_len,
                max_len,
                p95_len,
                has_newline,
                locale_fit,
                suggested_locale,
                ambiguous_locales,
                flags,
                samples: if opts.include_samples {
                    samples.iter().map(|s| clip_text(s)).collect()
                } else {
                    Vec::new()
                },
            });
        }
        clock.check()?;
        let fingerprint = crate::normalize::fingerprint(columns.iter().map(|c| c.header.as_str()));
        Ok(TableProfile {
            fingerprint,
            columns,
            rows: self.rows.len() as u64,
            sampled: sample.len() as u64,
            header_decision: self.header_decision,
        })
    }
}

type FitPicker = fn(&Counts) -> u64;

/// Choose the type (C1-010, C1-011, C1-012) and say which counter holds the
/// per-locale fit.
fn decide(
    non_empty: u64,
    sampled: u64,
    identifier_flag: bool,
    has_newline: bool,
    counts: &[Counts],
) -> (InferredType, u16, Option<FitPicker>) {
    if non_empty == 0 {
        return (InferredType::Empty, 1000, None);
    }
    if sampled == 0 {
        // Non-empty cells exist but none was sampled: nothing to conform to.
        return (InferredType::Text, 0, None);
    }
    let best = |f: FitPicker| {
        counts
            .iter()
            .map(|c| milli(f(c), sampled))
            .max()
            .unwrap_or(0)
    };
    let boolean: FitPicker = |c| c.boolean;
    let int: FitPicker = |c| c.int;
    let num: FitPicker = |c| c.num;
    let date: FitPicker = |c| c.date;
    let datetime: FitPicker = |c| c.datetime;
    let time: FitPicker = |c| c.time;
    let ident: FitPicker = |c| c.num + c.digit_extra;

    if best(boolean) >= TYPE_THRESHOLD {
        return (InferredType::Boolean, best(boolean), Some(boolean));
    }
    if identifier_flag {
        // A leading zero or a long digit string is an identifier, never an
        // integer (C1-011).
        if best(ident) >= TYPE_THRESHOLD {
            return (InferredType::Identifier, best(ident), None);
        }
    } else {
        if best(int) >= TYPE_THRESHOLD {
            return (InferredType::Integer, best(int), Some(num));
        }
        if best(num) >= TYPE_THRESHOLD {
            return (InferredType::Decimal, best(num), Some(num));
        }
    }
    for (t, f) in [
        (InferredType::Date, date),
        (InferredType::DateTime, datetime),
        (InferredType::Time, time),
    ] {
        if best(f) >= TYPE_THRESHOLD {
            return (t, best(f), Some(f));
        }
    }
    if has_newline {
        return (InferredType::Multiline, 1000, None);
    }
    let other = [boolean, int, num, date, datetime, time]
        .into_iter()
        .map(best)
        .max()
        .unwrap_or(0);
    (InferredType::Text, 1000 - other.min(1000), None)
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::limits::Limits;
    use crate::table::{Format, SourceInfo, TableBuilder};

    fn table(cols: usize, rows: &[Vec<&str>]) -> Table {
        let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
        b.headers((0..cols).map(|i| format!("c{i}"))).unwrap();
        for (i, r) in rows.iter().enumerate() {
            b.push_text_row(i as u64 + 2, r.iter().copied()).unwrap();
        }
        b.finish()
    }

    fn one(cells: &[&str]) -> ColumnProfile {
        let rows: Vec<Vec<&str>> = cells.iter().map(|c| vec![*c]).collect();
        table(1, &rows)
            .profile(&InferOptions::default())
            .unwrap()
            .columns
            .remove(0)
    }

    #[test]
    fn sampling_is_deterministic_and_bounded() {
        assert_eq!(sample_indices(5, 10), [0, 1, 2, 3, 4]);
        let v = sample_indices(100_000, 10_000);
        assert_eq!(v.len(), 10_000);
        assert_eq!(&v[..3], &[0, 1, 2]);
        assert_eq!(v[99], 99);
        assert_eq!(v[100], 100);
        assert_eq!(*v.last().unwrap(), 99_999);
        assert_eq!(v[v.len() - 100], 99_900);
        assert!(v.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(v, sample_indices(100_000, 10_000));
        let tiny = sample_indices(1_000, 7);
        assert!(tiny.len() <= 7);
        assert!(sample_indices(1_000, 1).len() <= 1);
    }

    #[test]
    fn threshold_950_over_non_empty_cells() {
        let mut cells = vec!["1"; 0];
        cells.extend(std::iter::repeat_n("12", 19));
        cells.push("x");
        let p = one(&cells);
        assert_eq!((p.inferred, p.confidence), (InferredType::Integer, 950));
        cells.push("y");
        let p = one(&cells);
        assert_eq!(p.inferred, InferredType::Text);
        assert!(p.confidence < 200);
    }

    #[test]
    fn text_fallback_is_fully_confident_for_prose() {
        let p = one(&["Widget", "Gadget", "Thing"]);
        assert_eq!((p.inferred, p.confidence), (InferredType::Text, 1000));
    }

    #[test]
    fn empty_and_counts() {
        let p = one(&["", "", ""]);
        assert_eq!(
            (p.inferred, p.confidence, p.empty, p.non_empty),
            (InferredType::Empty, 1000, 3, 0)
        );
        let p = one(&["a", "", "b", "a"]);
        assert_eq!((p.non_empty, p.empty, p.distinct), (3, 1, Some(2)));
        assert_eq!((p.min_len, p.max_len), (1, 1));
        assert_eq!(p.samples, ["a", "b"]);
    }

    #[test]
    fn identifiers_are_never_integers() {
        assert_eq!(one(&["01234", "02345"]).inferred, InferredType::Identifier);
        assert_eq!(one(&["0", "1", "007"]).inferred, InferredType::Identifier);
        assert_eq!(
            one(&["5901234123457", "4006381333931"]).inferred,
            InferredType::Identifier
        );
        assert_eq!(one(&["12", "345"]).inferred, InferredType::Integer);
        assert_eq!(one(&["01234"]).flags.leading_zero, 1);
    }

    #[test]
    fn booleans_precede_integers() {
        assert_eq!(one(&["0", "1", "1"]).inferred, InferredType::Boolean);
        assert_eq!(one(&["TRUE", "false"]).inferred, InferredType::Boolean);
        assert_eq!(one(&["0", "1", "2"]).inferred, InferredType::Integer);
    }

    #[test]
    fn decimal_comma_suggests_nothing_when_several_locales_fit() {
        let p = one(&["12,50", "3,25", "1.234,5"]);
        assert_eq!(p.inferred, InferredType::Decimal);
        let fit = |l| {
            p.locale_fit
                .iter()
                .find(|f| f.locale == l)
                .unwrap()
                .conformance
        };
        assert_eq!(fit(LocaleTag::En), 0);
        assert_eq!(fit(LocaleTag::PtBr), 1000);
        assert_eq!(fit(LocaleTag::De), 1000);
        assert_eq!(fit(LocaleTag::Es), 1000);
        assert_eq!(p.suggested_locale, None);
    }

    #[test]
    fn unique_decimal_point_suggests_en() {
        let p = one(&["12.50", "3.25", "1,234.5"]);
        assert_eq!(p.inferred, InferredType::Decimal);
        assert_eq!(p.suggested_locale, Some(LocaleTag::En));
    }

    #[test]
    fn unique_fr_grouping() {
        let p = one(&["1\u{202F}234,5", "2\u{202F}000,5"]);
        assert_eq!(p.suggested_locale, Some(LocaleTag::Fr));
    }

    #[test]
    fn plain_integers_and_iso_dates_never_narrow_the_locale() {
        let p = one(&["1", "22", "333"]);
        assert_eq!(p.inferred, InferredType::Integer);
        assert_eq!(p.suggested_locale, None);
        assert!(p.locale_fit.iter().all(|f| f.conformance == 1000));
        let p = one(&["2026-01-05", "2026-02-06"]);
        assert_eq!(p.inferred, InferredType::Date);
        assert_eq!(p.suggested_locale, None);
    }

    #[test]
    fn ambiguous_dates_ask_the_user() {
        let p = one(&["05/01/2026", "06/02/2026"]);
        assert_eq!(p.inferred, InferredType::Date);
        assert_eq!(p.suggested_locale, None);
        let fit = |l| {
            p.locale_fit
                .iter()
                .find(|f| f.locale == l)
                .unwrap()
                .conformance
        };
        assert_eq!(fit(LocaleTag::En), 1000);
        assert_eq!(fit(LocaleTag::PtBr), 1000);
        assert_eq!(fit(LocaleTag::De), 0);
        // One value above 12 breaks the tie for day-first locales only.
        let p = one(&["05/01/2026", "13/02/2026"]);
        assert_eq!(p.suggested_locale, None);
        let en = p
            .locale_fit
            .iter()
            .find(|f| f.locale == LocaleTag::En)
            .unwrap();
        assert_eq!(en.conformance, 500);
        let p = one(&["05.01.2026", "13.02.2026"]);
        assert_eq!(p.suggested_locale, Some(LocaleTag::De));
    }

    #[test]
    fn datetimes_times_and_two_digit_years() {
        assert_eq!(
            one(&["2026-01-05T10:00:00"]).inferred,
            InferredType::DateTime
        );
        assert_eq!(one(&["10:00", "23:59:59"]).inferred, InferredType::Time);
        assert_eq!(one(&["05/01/26", "06/01/26"]).inferred, InferredType::Text);
    }

    #[test]
    fn source_kinds_decide_without_locale() {
        use crate::table::Cell;
        let mut b = TableBuilder::new(SourceInfo::new(Format::Xlsx), Limits::default());
        b.headers(["d", "n"]).unwrap();
        b.push_row(
            2,
            vec![
                Cell::typed("2026-01-05", SourceKind::Date),
                Cell::typed("1234.5", SourceKind::Number),
            ],
        )
        .unwrap();
        let p = b.finish().profile(&InferOptions::default()).unwrap();
        assert_eq!(p.columns[0].inferred, InferredType::Date);
        assert_eq!(p.columns[1].inferred, InferredType::Decimal);
        assert_eq!(p.columns[1].suggested_locale, None);
    }

    #[test]
    fn multiline_and_flags() {
        let p = one(&["a\nb", "c"]);
        assert_eq!(p.inferred, InferredType::Multiline);
        assert!(p.has_newline);
        let p = one(&[" a", "b\u{1B}", "c\u{202E}", "d\u{200B}"]);
        assert_eq!(
            (
                p.flags.whitespace,
                p.flags.control,
                p.flags.printer,
                p.flags.bidi,
                p.flags.zero_width
            ),
            (1, 1, 1, 1, 1)
        );
        // Cells are not modified.
        assert_eq!(p.samples[1], "b\u{1B}");
    }

    #[test]
    fn samples_are_bounded_distinct_and_maskable() {
        let long = "x".repeat(100);
        let cells: Vec<&str> = vec![
            long.as_str(),
            "a",
            "a",
            "b",
            "c",
            "d",
            "e",
            "f",
            "g",
            "h",
            "i",
        ];
        let mut p = one(&cells);
        assert_eq!(p.samples.len(), 8);
        assert_eq!(p.samples[0].chars().count(), 40);
        p.mask_samples();
        assert!(p.samples.iter().all(|s| s == SAMPLE_MASK));
        let t = table(1, &[vec!["a"]]);
        let mut o = InferOptions::default();
        o.include_samples = false;
        assert!(t.profile(&o).unwrap().columns[0].samples.is_empty());
        let t = t
            .profile(&InferOptions::default())
            .unwrap()
            .without_samples();
        assert!(t.columns[0].samples.is_empty());
    }

    #[test]
    fn distinct_is_exact_then_none() {
        let cells: Vec<String> = (0..20).map(|i| format!("v{i}")).collect();
        let rows: Vec<Vec<&str>> = cells.iter().map(|c| vec![c.as_str()]).collect();
        let t = table(1, &rows);
        let mut o = InferOptions::default();
        o.max_distinct = 20;
        assert_eq!(t.profile(&o).unwrap().columns[0].distinct, Some(20));
        o.max_distinct = 19;
        assert_eq!(t.profile(&o).unwrap().columns[0].distinct, None);
    }

    #[test]
    fn generated_headers_and_ragged_width() {
        let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
        b.push_text_row(1, ["1", "x"]).unwrap();
        let p = b.finish().profile(&InferOptions::default()).unwrap();
        assert_eq!(p.columns[0].header, "column_1");
        assert_eq!(p.columns[1].header, "column_2");
    }

    #[test]
    fn profile_is_deterministic_and_serialises() {
        let t = table(2, &[vec!["1", "a"], vec!["2", "b"]]);
        let a = t.profile(&InferOptions::default()).unwrap();
        let b = t.profile(&InferOptions::default()).unwrap();
        assert_eq!(
            serde_json::to_string(&a).unwrap(),
            serde_json::to_string(&b).unwrap()
        );
    }

    #[test]
    fn cancel_and_timeout() {
        let rows: Vec<Vec<&str>> = (0..10).map(|_| vec!["1"]).collect();
        let t = table(1, &rows);
        let tok = crate::CancelToken::new();
        tok.cancel();
        let mut o = InferOptions::default();
        o.budget.cancel = Some(tok);
        // One cell block is checked at the end at the latest.
        assert!(matches!(t.profile(&o), Err(DataError::Cancelled)));
        let mut o = InferOptions::default();
        o.budget.wall_time = std::time::Duration::ZERO;
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(matches!(t.profile(&o), Err(DataError::Timeout)));
    }

    #[test]
    fn q01_locale_dependent_readings_are_never_suggested() {
        // 1,250 is 1250 in en and 1.25 elsewhere: an error by a factor of 1000 if guessed.
        let p = one(&["1,250", "2,500", "3,750"]);
        assert_eq!(p.inferred, InferredType::Integer);
        assert_eq!(p.suggested_locale, None);
        assert!(p.ambiguous_locales.contains(&LocaleTag::En));
        assert!(p.ambiguous_locales.contains(&LocaleTag::PtBr));
        // Still unique and unambiguous.
        let p = one(&["12.50", "3.25"]);
        assert_eq!(p.suggested_locale, Some(LocaleTag::En));
        assert!(p.ambiguous_locales.is_empty());
        // pt-BR, de and es agree on every value: nothing is guessed, nothing differs.
        let p = one(&["1.234,5", "2.000,5"]);
        assert_eq!(p.suggested_locale, None);
        assert!(p.ambiguous_locales.is_empty());
        // Ambiguous dates list their candidates too.
        let p = one(&["05/01/2026", "06/02/2026"]);
        assert!(p.ambiguous_locales.contains(&LocaleTag::En));
        assert!(p.ambiguous_locales.contains(&LocaleTag::PtBr));
    }

    #[test]
    fn q04_phone_and_space_grouped_columns_are_identifiers() {
        for cells in [
            vec!["+5511999999999"],
            vec!["+49 30 12345678", "+49 30 87654321"],
            vec!["555 123 456", "100 200 300"],
            vec!["1234 5678 9012"],
        ] {
            let p = one(&cells);
            assert_eq!(p.inferred, InferredType::Identifier, "{cells:?}");
            assert_eq!(p.suggested_locale, None, "{cells:?}");
        }
        assert_eq!(one(&["+5", "+7"]).inferred, InferredType::Integer);
    }

    #[test]
    fn q08_sparse_column_missed_by_the_row_sample_is_still_typed() {
        let rows: Vec<Vec<&str>> = (0..100)
            .map(|i| {
                if i == 50 || i == 51 {
                    vec!["7"]
                } else {
                    vec![""]
                }
            })
            .collect();
        let mut o = InferOptions::default();
        o.sample_rows = 10;
        let p = table(1, &rows).profile(&o).unwrap();
        assert_eq!(p.columns[0].inferred, InferredType::Integer);
        assert_eq!(p.columns[0].non_empty, 2);
    }

    #[test]
    fn empty_locale_list_fits_nothing() {
        let t = table(1, &[vec!["12"], vec!["13,5"]]);
        let mut o = InferOptions::default();
        o.locales.clear();
        let p = t.profile(&o).unwrap();
        assert!(p.columns[0].locale_fit.is_empty());
        assert_eq!(p.columns[0].inferred, InferredType::Text);
    }
}
