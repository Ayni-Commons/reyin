//! The input of a batch: [`BatchSpec`], [`RowRange`] and row selection.

use std::collections::BTreeMap;

use reyin_data::MappedRecords;
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use reyin_model::options::PrintOptions;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::BatchError;
use crate::limits::{DEFAULT_CHUNK_SIZE, MAX_COPIES, MAX_ROWS};
use crate::planner::{Chunk, PlannedRow, check_counts, plan_chunks, record_bytes, rows_per_chunk};

/// The template of a batch.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum TemplateRef {
    /// A built-in or stored template, by id.
    Id(String),
    /// A document carried by the request.
    Document(Box<LabelDocument>),
}

/// Rows to print: 1-based inclusive `row_no` values, the same numbers reports use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RowRange {
    /// First row, at least 1.
    pub first: u32,
    /// Last row; `None` means to the end of the table.
    pub last: Option<u32>,
}

impl RowRange {
    /// A range; checked by [`RowRange::validate`] when used.
    pub fn new(first: u32, last: Option<u32>) -> Self {
        Self { first, last }
    }

    /// Whether `row_no` lies in the range.
    pub fn contains(&self, row_no: u64) -> bool {
        row_no >= u64::from(self.first) && self.last.is_none_or(|l| row_no <= u64::from(l))
    }

    /// Check the range against the last row number of the table.
    ///
    /// # Errors
    /// `InvalidSpec` naming `range.first` (zero, or beyond the table) or `range.last`
    /// (before `first`, or beyond the table).
    pub fn validate(&self, table_rows: u64) -> Result<(), BatchError> {
        if self.first == 0 || u64::from(self.first) > table_rows {
            return Err(BatchError::InvalidSpec {
                field: "range.first",
            });
        }
        if let Some(last) = self.last
            && (last < self.first || u64::from(last) > table_rows)
        {
            return Err(BatchError::InvalidSpec {
                field: "range.last",
            });
        }
        Ok(())
    }
}

/// Labels per row taken from a mapped quantity column (order quantities).
///
/// `reyin-data` has no quantity concept yet, so the caller that reads the column fills
/// this in by row number. A row with no entry prints [`BatchSpec::copies`] labels. An
/// entry above the ceiling is a per-row error and is never clamped.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowQuantities {
    by_row: BTreeMap<u32, u64>,
    ceiling: u32,
}

impl RowQuantities {
    /// An empty set with a per-row ceiling in `1..=1000`.
    ///
    /// # Errors
    /// `InvalidSpec` naming `quantities.ceiling`.
    pub fn new(ceiling: u32) -> Result<Self, BatchError> {
        if !(1..=MAX_COPIES).contains(&ceiling) {
            return Err(BatchError::InvalidSpec {
                field: "quantities.ceiling",
            });
        }
        Ok(Self {
            by_row: BTreeMap::new(),
            ceiling,
        })
    }

    /// Set the quantity of a row (a `row_no`). Any `u64` is accepted here so that an
    /// absurd value is reported as over the ceiling, not wrapped.
    ///
    /// # Errors
    /// `InvalidSpec` naming `quantities.row` for row 0 or a row beyond 100,000.
    pub fn set(&mut self, row_no: u32, quantity: u64) -> Result<(), BatchError> {
        if row_no == 0 || row_no > MAX_ROWS {
            return Err(BatchError::InvalidSpec {
                field: "quantities.row",
            });
        }
        self.by_row.insert(row_no, quantity);
        Ok(())
    }

    /// The per-row ceiling.
    pub fn ceiling(&self) -> u32 {
        self.ceiling
    }

    pub(crate) fn get(&self, row_no: u32) -> Option<u64> {
        self.by_row.get(&row_no).copied()
    }
}

/// A valid row that is part of the batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadyRow {
    /// Position in `MappedRecords::records`.
    pub index: usize,
    /// The row's number.
    pub row_no: u32,
}

/// The rows a spec selects.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Selection {
    /// Rows of the batch: valid rows and rows already invalid in the data, in range.
    pub selected: u32,
    /// The valid ones, in input order.
    pub ready: Vec<ReadyRow>,
    /// Rows of the batch that the data layer already marked invalid.
    pub invalid: u32,
}

/// Everything needed to plan a batch. No time zone and no locale: plan and print use
/// the shared context (process-local zone, `en`) with one pinned render time.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BatchSpec {
    /// The template.
    pub template: TemplateRef,
    /// Mapped records with their origins.
    pub records: MappedRecords,
    /// The printer.
    pub printer: PrinterId,
    /// Print options. `options.copies`, if set, must equal `copies`.
    pub options: PrintOptions,
    /// Copies of every row, `1..=1000` (default 1).
    pub copies: u32,
    /// Optional row range.
    pub range: Option<RowRange>,
    /// Rows per chunk, `1..=1000` (default 500); the label cap can lower it.
    pub chunk_size: u32,
    /// Pinned render time; `None` pins "now" at plan time.
    pub render_time: Option<OffsetDateTime>,
    /// A title shown in lists.
    pub title: String,
    /// The caller accepts a reprint after an interruption.
    pub reprint_safe: bool,
    /// The caller confirmed the header decision.
    pub header_confirmed: bool,
    /// Key making a start idempotent.
    pub idempotency_key: Option<String>,
    /// Values come from an external source (default true). It can only strengthen the
    /// gate: a batch is trusted only with an [`EditorTypedProof`](crate::EditorTypedProof)
    /// given to the plan, and this field must then also be false.
    pub untrusted_values: bool,
    /// Per-row quantities (order quantities); `None` means `copies` for every row.
    pub quantities: Option<RowQuantities>,
}

impl BatchSpec {
    /// A spec with the defaults of the specification.
    pub fn new(template: TemplateRef, records: MappedRecords, printer: PrinterId) -> Self {
        Self {
            template,
            records,
            printer,
            options: PrintOptions::default(),
            copies: 1,
            range: None,
            chunk_size: DEFAULT_CHUNK_SIZE,
            render_time: None,
            title: String::new(),
            reprint_safe: false,
            header_confirmed: false,
            idempotency_key: None,
            untrusted_values: true,
            quantities: None,
        }
    }

    /// Check the scalar fields: `copies`, `chunk_size` and `options.copies`.
    ///
    /// # Errors
    /// `InvalidSpec` naming the field.
    pub fn validate(&self) -> Result<(), BatchError> {
        rows_per_chunk(self.chunk_size, self.copies)?;
        if self.options.copies.is_some_and(|c| c != self.copies) {
            return Err(BatchError::InvalidSpec {
                field: "options.copies",
            });
        }
        Ok(())
    }

    /// Apply the range and the batch limits. Rows outside the range
    /// are not rows of the batch. Counts are checked before anything is collected.
    ///
    /// # Errors
    /// `InvalidSpec` (`copies`, `chunk_size`, `range.*`, or `range` / `rows` for an
    /// empty selection), `TooLarge` (`rows`, `labels`).
    pub fn select(&self) -> Result<Selection, BatchError> {
        self.validate()?;
        let recs = &self.records;
        let table_rows = recs
            .rows
            .iter()
            .map(|o| o.row_no())
            .chain(recs.skipped.iter().map(|s| s.row_no))
            .max()
            .unwrap_or(0);
        if let Some(r) = &self.range {
            r.validate(table_rows)?;
        }
        let in_range = |n: u64| self.range.as_ref().is_none_or(|r| r.contains(n));
        let ready = recs.rows.iter().filter(|o| in_range(o.row_no())).count() as u64;
        let invalid = recs.skipped.iter().filter(|s| in_range(s.row_no)).count() as u64;
        let selected = ready + invalid;
        if selected == 0 {
            let field = if self.range.is_some() {
                "range"
            } else {
                "rows"
            };
            return Err(BatchError::InvalidSpec { field });
        }
        check_counts(selected, self.copies)?;
        let row_no = |n: u64| {
            u32::try_from(n)
                .ok()
                .filter(|&n| n <= MAX_ROWS)
                .ok_or(BatchError::TooLarge {
                    what: "rows",
                    limit: u64::from(MAX_ROWS),
                })
        };
        let mut out = Vec::with_capacity(ready as usize);
        for (index, o) in recs.rows.iter().enumerate() {
            if in_range(o.row_no()) {
                out.push(ReadyRow {
                    index,
                    row_no: row_no(o.row_no())?,
                });
            }
        }
        Ok(Selection {
            selected: selected as u32,
            ready: out,
            invalid: invalid as u32,
        })
    }

    /// Select the rows and plan the chunks of the valid ones.
    ///
    /// # Errors
    /// Those of [`BatchSpec::select`] and [`plan_chunks`].
    pub fn chunks(&self) -> Result<Vec<Chunk>, BatchError> {
        let sel = self.select()?;
        let planned: Vec<PlannedRow> = sel
            .ready
            .iter()
            .map(|r| PlannedRow::new(r.row_no, record_bytes(&self.records.records[r.index])))
            .collect();
        plan_chunks(&planned, self.copies, self.chunk_size)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Every field is listed with no rest pattern: adding a field, such as a time
    /// zone or a locale, stops this test compiling until it is reviewed.
    #[test]
    fn batch_spec_fields_are_exactly_the_specified_ones() {
        fn untrusted(s: BatchSpec) -> bool {
            let BatchSpec {
                template: _,
                records: _,
                printer: _,
                options: _,
                copies: _,
                range: _,
                chunk_size: _,
                render_time: _,
                title: _,
                reprint_safe: _,
                header_confirmed: _,
                idempotency_key: _,
                untrusted_values,
                quantities: _,
            } = s;
            untrusted_values
        }
        let _ = untrusted;
    }

    #[test]
    fn row_range_round_trips_through_serde() {
        for r in [RowRange::new(1, None), RowRange::new(2, Some(9))] {
            let back: RowRange = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
            assert_eq!(back, r);
        }
    }
}
