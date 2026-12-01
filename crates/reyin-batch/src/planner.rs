//! The pure chunk planner. It never calls core.

use std::io;

use reyin_data::Record;

use crate::BatchError;
use crate::limits::{
    MAX_CHUNK_RECORD_BYTES, MAX_COPIES, MAX_LABELS, MAX_LABELS_PER_CHUNK, MAX_RECORD_BYTES,
    MAX_ROWS,
};

/// One ready row as the planner sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlannedRow {
    /// The row's number (1-based, counted before any filtering).
    pub row_no: u32,
    /// Serialized size of its record in bytes (see [`record_bytes`]).
    pub record_bytes: usize,
    /// Copies of this row when they differ from the batch's (a quantity column).
    pub copies: Option<u32>,
}

impl PlannedRow {
    /// A row with its record size and the batch's copies.
    pub fn new(row_no: u32, record_bytes: usize) -> Self {
        Self {
            row_no,
            record_bytes,
            copies: None,
        }
    }

    /// The same row with its own copies (`1..=1000`).
    #[must_use]
    pub fn with_copies(mut self, copies: u32) -> Self {
        self.copies = Some(copies);
        self
    }
}

/// One planned core job.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Chunk {
    /// 1-based, in input order.
    pub chunk_no: u32,
    /// The `row_no` of each row, ascending. Row `k` owns the labels
    /// `[k * copies, (k + 1) * copies)` of the job.
    pub rows: Vec<u32>,
    /// Physical labels of the job (the sum of `row_copies`, at most 1000).
    pub labels: u32,
    /// Labels each row of `rows` owns, in order: the row's copies. Row `k` owns the
    /// labels after the sum of the first `k` entries.
    pub row_copies: Vec<u32>,
    /// Serialized records of the job (at most 4 MiB).
    pub record_bytes: usize,
}

/// The number of rows in a full chunk: `min(chunk_size, floor(1000 / copies))`.
///
/// # Errors
/// `InvalidSpec` for `copies` outside `1..=1000` or `chunk_size` outside `1..=1000`.
pub fn rows_per_chunk(chunk_size: u32, copies: u32) -> Result<u32, BatchError> {
    if !(1..=MAX_COPIES).contains(&copies) {
        return Err(BatchError::InvalidSpec { field: "copies" });
    }
    if !(1..=MAX_LABELS_PER_CHUNK).contains(&chunk_size) {
        return Err(BatchError::InvalidSpec {
            field: "chunk_size",
        });
    }
    Ok(chunk_size.min(MAX_LABELS_PER_CHUNK / copies))
}

/// The serialized size of a record in bytes, counted without building the bytes.
pub fn record_bytes(record: &Record) -> usize {
    struct Count(usize);
    impl io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    // A map of JSON values always serializes; the counter never fails.
    let _ = serde_json::to_writer(&mut c, record);
    c.0
}

/// Check the limits of a batch on counts alone. Call before allocating.
///
/// # Errors
/// `TooLarge` with `what` = `rows` (more than 100,000) or `physical_labels` (`rows x copies`
/// above 1,000,000); `InvalidSpec` for a bad `copies`.
pub fn check_counts(rows: u64, copies: u32) -> Result<(), BatchError> {
    if !(1..=MAX_COPIES).contains(&copies) {
        return Err(BatchError::InvalidSpec { field: "copies" });
    }
    if rows > u64::from(MAX_ROWS) {
        return Err(BatchError::TooLarge {
            what: "rows",
            limit: u64::from(MAX_ROWS),
        });
    }
    if rows.saturating_mul(u64::from(copies)) > MAX_LABELS {
        return Err(BatchError::TooLarge {
            what: "physical_labels",
            limit: MAX_LABELS,
        });
    }
    Ok(())
}

/// Group consecutive ready rows into chunks, in input order.
///
/// `rows` must be strictly ascending by `row_no` (gaps are invalid rows and stay
/// gaps). Every limit is checked on the inputs before the output is allocated.
///
/// # Errors
/// `InvalidSpec` for `copies`, `chunk_size` or unordered `rows`; `TooLarge` for more
/// than 100,000 rows, more than 1,000,000 labels, more than 64 MiB of records
/// (`what = "records"`), or one record above 4 MiB (`what = "record"`).
pub fn plan_chunks(
    rows: &[PlannedRow],
    copies: u32,
    chunk_size: u32,
) -> Result<Vec<Chunk>, BatchError> {
    rows_per_chunk(chunk_size, copies)?;
    // Rows first, then the physical label total, both on counts before any allocation.
    check_counts(rows.len() as u64, 1)?;
    let mut total = 0usize;
    let mut labels_total = 0u64;
    let mut prev = 0u32;
    for r in rows {
        if r.row_no == 0 || r.row_no <= prev {
            return Err(BatchError::InvalidSpec { field: "rows" });
        }
        prev = r.row_no;
        let c = r.copies.unwrap_or(copies);
        if !(1..=MAX_COPIES).contains(&c) {
            return Err(BatchError::InvalidSpec { field: "copies" });
        }
        labels_total += u64::from(c);
        if labels_total > MAX_LABELS {
            return Err(BatchError::TooLarge {
                what: "physical_labels",
                limit: MAX_LABELS,
            });
        }
        if r.record_bytes > MAX_CHUNK_RECORD_BYTES {
            return Err(BatchError::TooLarge {
                what: "record",
                limit: MAX_CHUNK_RECORD_BYTES as u64,
            });
        }
        total = total.saturating_add(r.record_bytes);
        if total > MAX_RECORD_BYTES {
            return Err(BatchError::TooLarge {
                what: "records",
                limit: MAX_RECORD_BYTES as u64,
            });
        }
    }
    let mut chunks = Vec::new();
    let mut rest = rows;
    while !rest.is_empty() {
        let mut n = 0usize;
        let mut bytes = 0usize;
        let mut labels = 0u32;
        let mut row_copies = Vec::new();
        while n < rest.len() && n < chunk_size as usize {
            let c = rest[n].copies.unwrap_or(copies);
            let next = bytes + rest[n].record_bytes;
            // The first row always fits: one record is at most 4 MiB and one row at
            // most 1000 labels.
            if n > 0 && (next > MAX_CHUNK_RECORD_BYTES || labels + c > MAX_LABELS_PER_CHUNK) {
                break;
            }
            bytes = next;
            labels += c;
            row_copies.push(c);
            n += 1;
        }
        let (head, tail) = rest.split_at(n);
        chunks.push(Chunk {
            chunk_no: chunks.len() as u32 + 1,
            rows: head.iter().map(|r| r.row_no).collect(),
            labels,
            row_copies,
            record_bytes: bytes,
        });
        rest = tail;
    }
    Ok(chunks)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn rows(nos: impl IntoIterator<Item = u32>, bytes: usize) -> Vec<PlannedRow> {
        nos.into_iter().map(|n| PlannedRow::new(n, bytes)).collect()
    }

    #[test]
    fn rows_per_chunk_is_min_of_chunk_size_and_label_cap() {
        assert_eq!(rows_per_chunk(500, 1).unwrap(), 500);
        assert_eq!(rows_per_chunk(500, 2).unwrap(), 500);
        assert_eq!(rows_per_chunk(500, 3).unwrap(), 333);
        assert_eq!(rows_per_chunk(1000, 7).unwrap(), 142);
        assert_eq!(rows_per_chunk(1000, 1000).unwrap(), 1);
        assert_eq!(rows_per_chunk(1, 1).unwrap(), 1);
        assert!(rows_per_chunk(500, 0).is_err());
        assert!(rows_per_chunk(500, 1001).is_err());
        assert!(rows_per_chunk(0, 1).is_err());
        assert!(rows_per_chunk(1001, 1).is_err());
    }

    #[test]
    fn record_bytes_matches_serialization() {
        let r: Record = serde_json::from_str(r#"{"a":"é","b":[1,2],"c":null}"#).unwrap();
        assert_eq!(record_bytes(&r), serde_json::to_vec(&r).unwrap().len());
    }

    #[test]
    fn four_mib_bound_shrinks_a_chunk() {
        let big = MAX_CHUNK_RECORD_BYTES / 2 + 1;
        let chunks = plan_chunks(&rows(1..=3, big), 1, 500).unwrap();
        assert_eq!(
            chunks.iter().map(|c| c.rows.len()).collect::<Vec<_>>(),
            [1, 1, 1]
        );
        let half = MAX_CHUNK_RECORD_BYTES / 2;
        let chunks = plan_chunks(&rows(1..=5, half), 1, 500).unwrap();
        assert_eq!(
            chunks.iter().map(|c| c.rows.len()).collect::<Vec<_>>(),
            [2, 2, 1]
        );
        assert!(
            chunks
                .iter()
                .all(|c| c.record_bytes <= MAX_CHUNK_RECORD_BYTES)
        );
    }

    #[test]
    fn empty_input_plans_nothing() {
        assert!(plan_chunks(&[], 1, 500).unwrap().is_empty());
    }

    #[test]
    fn unordered_or_zero_rows_are_refused() {
        assert!(plan_chunks(&rows([2, 1], 1), 1, 10).is_err());
        assert!(plan_chunks(&rows([1, 1], 1), 1, 10).is_err());
        assert!(plan_chunks(&rows([0], 1), 1, 10).is_err());
    }
}
