//! Type conformance of a column against a variable kind (spec C1 section 5.1).
//!
//! The share of non-empty sampled cells that convert to the variable's kind,
//! in milli. Work is bounded: the sample is the deterministic sample of
//! C1-014, each (column, class, locale) is computed once, and the
//! [`Budget`](crate::Budget) is checked every 4,096 cells.
//!
//! With no locale declared, a cell that is valid in some concrete locale
//! counts as conforming and the fit says `locale_required`; the locale is
//! never chosen here (F2-014). Text that no locale reads does not conform.

use std::collections::{HashMap, HashSet};

use reyin_model::label::VariableKind;

use crate::budget::BudgetClock;
use crate::error::DataError;
use crate::locale::{DEFAULT_LOCALES, LocaleTag};
use crate::profile::{InferredType, sample_indices};
use crate::table::{SourceKind, Table};
use crate::typing::{TypeTarget, TypingError, TypingOptions, parse_bool, parse_cell};

/// The result of one fit computation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Fit {
    /// Milli, 0 to 1000; 500 for an all-empty column.
    pub conformance: u16,
    pub empty: bool,
    pub locale_required: bool,
    pub identifier_as_number: bool,
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
enum Class {
    Number,
    Date,
    Boolean,
    Image,
}

#[derive(Copy, Clone)]
struct Counts {
    ok: u64,
    loc: u64,
}

/// Distinct cell texts with their counts, sorted.
type Histogram = Vec<(String, u64)>;

struct TextStats {
    /// Sorted cell lengths in characters.
    lens: Vec<u32>,
}

pub(crate) struct Conformer<'a> {
    table: &'a Table,
    clock: BudgetClock,
    sample: Vec<usize>,
    sample_rows: usize,
    /// Inferred type per column, from the profile.
    types: Vec<InferredType>,
    cells: HashMap<usize, Vec<usize>>,
    counts: HashMap<(usize, Option<LocaleTag>, Class), Counts>,
    text: HashMap<usize, TextStats>,
    hist: HashMap<usize, Histogram>,
    visited: u64,
}

fn milli(ok: u64, n: u64) -> u16 {
    if n == 0 {
        return 0;
    }
    u16::try_from(ok.saturating_mul(1000) / n).unwrap_or(1000)
}

fn is_image_ref(s: &str) -> bool {
    s.strip_prefix("sha256:")
        .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl<'a> Conformer<'a> {
    pub fn new(
        table: &'a Table,
        sample_rows: usize,
        types: Vec<InferredType>,
        clock: BudgetClock,
    ) -> Self {
        let sample_rows = sample_rows.max(1);
        Self {
            table,
            clock,
            sample: sample_indices(table.rows.len(), sample_rows),
            sample_rows,
            types,
            cells: HashMap::new(),
            counts: HashMap::new(),
            text: HashMap::new(),
            hist: HashMap::new(),
            visited: 0,
        }
    }

    fn tick(&mut self) -> Result<(), DataError> {
        self.visited += 1;
        if self.visited.is_multiple_of(4096) {
            self.clock.check()?;
        }
        Ok(())
    }

    /// Rows of the sample with a non-empty cell in `col`. A sparse column that
    /// the sample misses falls back to a sample of its non-empty rows.
    fn cells_of(&mut self, col: usize) -> Result<&Vec<usize>, DataError> {
        if !self.cells.contains_key(&col) {
            let filled =
                |t: &Table, r: usize| t.rows[r].cells.get(col).is_some_and(|c| !c.text.is_empty());
            let mut rows = Vec::new();
            for i in 0..self.sample.len() {
                self.tick()?;
                let r = self.sample[i];
                if filled(self.table, r) {
                    rows.push(r);
                }
            }
            if rows.is_empty() {
                let mut all = Vec::new();
                for r in 0..self.table.rows.len() {
                    self.tick()?;
                    if filled(self.table, r) {
                        all.push(r);
                    }
                }
                rows = sample_indices(all.len(), self.sample_rows)
                    .into_iter()
                    .map(|i| all[i])
                    .collect();
            }
            self.cells.insert(col, rows);
        }
        Ok(&self.cells[&col])
    }

    fn class_counts(
        &mut self,
        col: usize,
        locale: Option<LocaleTag>,
        class: Class,
    ) -> Result<(u64, Counts), DataError> {
        let rows = self.cells_of(col)?.clone();
        let n = rows.len() as u64;
        if let Some(c) = self.counts.get(&(col, locale, class)) {
            return Ok((n, *c));
        }
        let opts = TypingOptions {
            locale,
            ..TypingOptions::default()
        };
        let mut c = Counts { ok: 0, loc: 0 };
        for r in rows {
            self.tick()?;
            let Some(cell) = self.table.rows[r].cells.get(col) else {
                continue;
            };
            let (text, kind) = (cell.text.as_str(), cell.kind);
            let target = match class {
                Class::Number => Some(TypeTarget::Number),
                Class::Date => Some(TypeTarget::Date),
                Class::Boolean => Some(TypeTarget::Boolean),
                Class::Image => None,
            };
            match target {
                None => c.ok += u64::from(is_image_ref(text)),
                Some(t) => match parse_cell(text, kind, t, &opts) {
                    Ok(_) => c.ok += 1,
                    Err(TypingError::LocaleRequired) => c.loc += 1,
                    Err(TypingError::Cell(_)) => {
                        // A boolean word of a locale that is not declared.
                        if class == Class::Boolean
                            && locale.is_none()
                            && kind == SourceKind::Text
                            && DEFAULT_LOCALES
                                .iter()
                                .any(|l| parse_bool(text, Some(*l)).is_some())
                        {
                            c.loc += 1;
                        }
                    }
                },
            }
        }
        self.counts.insert((col, locale, class), c);
        Ok((n, c))
    }

    fn text_stats(&mut self, col: usize) -> Result<(u64, &TextStats), DataError> {
        let rows = self.cells_of(col)?.clone();
        let n = rows.len() as u64;
        if !self.text.contains_key(&col) {
            let mut lens = Vec::with_capacity(rows.len());
            for r in rows {
                self.tick()?;
                if let Some(c) = self.table.rows[r].cells.get(col) {
                    lens.push(u32::try_from(c.text.chars().count()).unwrap_or(u32::MAX));
                }
            }
            lens.sort_unstable();
            self.text.insert(col, TextStats { lens });
        }
        Ok((n, &self.text[&col]))
    }

    fn histogram(&mut self, col: usize) -> Result<(u64, &Histogram), DataError> {
        let rows = self.cells_of(col)?.clone();
        let n = rows.len() as u64;
        if !self.hist.contains_key(&col) {
            let mut map: HashMap<&str, u64> = HashMap::new();
            for r in rows {
                self.tick()?;
                if let Some(c) = self.table.rows[r].cells.get(col) {
                    *map.entry(c.text.as_str()).or_insert(0) += 1;
                }
            }
            let mut v: Vec<(String, u64)> =
                map.into_iter().map(|(k, c)| (k.to_owned(), c)).collect();
            v.sort();
            self.hist.insert(col, v);
        }
        Ok((n, &self.hist[&col]))
    }

    /// The fit of `col` to `kind`; `None` when the kind is never mapped from a
    /// column (`Counter`, `Qr`).
    pub fn fit(
        &mut self,
        col: usize,
        kind: &VariableKind,
        locale: Option<LocaleTag>,
    ) -> Result<Option<Fit>, DataError> {
        let done = |conformance: u16, locale_required: bool| {
            Some(Fit {
                conformance,
                empty: false,
                locale_required,
                identifier_as_number: false,
            })
        };
        let empty = Some(Fit {
            conformance: 500,
            empty: true,
            locale_required: false,
            identifier_as_number: false,
        });
        Ok(match kind {
            VariableKind::Text { max_len } | VariableKind::Multiline { max_len } => {
                let (n, stats) = self.text_stats(col)?;
                if n == 0 {
                    return Ok(empty);
                }
                let ok = match max_len {
                    None => n,
                    Some(m) => stats.lens.partition_point(|&l| l <= *m) as u64,
                };
                done(milli(ok, n), false)
            }
            VariableKind::Secret { .. } => {
                let (n, _) = self.text_stats(col)?;
                if n == 0 { empty } else { done(1000, false) }
            }
            VariableKind::Number { .. } => {
                if self.types.get(col) == Some(&InferredType::Identifier) {
                    return Ok(Some(Fit {
                        conformance: 0,
                        empty: false,
                        locale_required: false,
                        identifier_as_number: true,
                    }));
                }
                self.class_fit(col, locale, Class::Number)?
            }
            VariableKind::Date { .. } => self.class_fit(col, locale, Class::Date)?,
            VariableKind::Boolean => self.class_fit(col, locale, Class::Boolean)?,
            VariableKind::Image => self.class_fit(col, locale, Class::Image)?,
            VariableKind::Choice { options } => {
                let exact: HashSet<&str> = options.iter().map(String::as_str).collect();
                let folded: HashSet<String> =
                    options.iter().map(|o| o.trim().to_lowercase()).collect();
                let (n, hist) = self.histogram(col)?;
                if n == 0 {
                    return Ok(empty);
                }
                let mut points = 0u64;
                for (text, count) in hist {
                    if exact.contains(text.as_str()) {
                        points += count * 1000;
                    } else if folded.contains(&text.trim().to_lowercase()) {
                        points += count * 800;
                    }
                }
                done(milli(points, n), false)
            }
            _ => None,
        })
    }

    fn class_fit(
        &mut self,
        col: usize,
        locale: Option<LocaleTag>,
        class: Class,
    ) -> Result<Option<Fit>, DataError> {
        let (n, c) = self.class_counts(col, locale, class)?;
        if n == 0 {
            return Ok(Some(Fit {
                conformance: 500,
                empty: true,
                locale_required: false,
                identifier_as_number: false,
            }));
        }
        Ok(Some(Fit {
            conformance: milli(c.ok + c.loc, n),
            empty: false,
            locale_required: c.loc > 0,
            identifier_as_number: false,
        }))
    }
}
