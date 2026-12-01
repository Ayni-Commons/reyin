//! The chunk builder of a pack plan (LP-402, LP-403, LP-823).
//!
//! Consecutive ready entries (in plan order) that share a template snapshot, a printer and
//! the secret flag go into one chunk; an entry is never split; a chunk holds at most 1,000
//! prints and 4 MiB of repeated records. A chunk never mixes an entry that holds a secret
//! with one that does not.

use reyin_model::ids::PrinterId;

use crate::BatchError;
use crate::limits::MAX_LABELS_PER_CHUNK;
use crate::planner::{Chunk, PlannedRow, plan_chunks};

/// Most chunks in one run (`chunks` of the pack limits).
pub const MAX_CHUNKS: u32 = 10_000;

/// One ready entry as the chunk builder sees it.
#[derive(Clone, Debug)]
pub(crate) struct ChunkInput {
    pub(crate) entry_no: u32,
    pub(crate) snapshot: usize,
    pub(crate) printer: PrinterId,
    pub(crate) secret: bool,
    pub(crate) copies: u32,
    /// Serialized size of the record repeated `copies` times.
    pub(crate) bytes: usize,
}

/// One planned core job of a pack run.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackChunk {
    chunk: Chunk,
    snapshot: usize,
    printer: PrinterId,
    contains_secrets: bool,
}

impl PackChunk {
    /// The chunk in the shape of a batch chunk: `rows` are `entry_no` values and
    /// `row_copies` their copies, so the batch reconcile rules apply unchanged.
    pub fn chunk(&self) -> &Chunk {
        &self.chunk
    }

    /// Index of the template snapshot the chunk prints.
    pub fn snapshot(&self) -> usize {
        self.snapshot
    }

    /// The printer.
    pub fn printer(&self) -> &PrinterId {
        &self.printer
    }

    /// The chunk holds secret entries (and only those): its job is submitted with
    /// `contains_secrets` and is not resumable.
    pub fn contains_secrets(&self) -> bool {
        self.contains_secrets
    }
}

/// Build the chunks of `inputs`, which are the ready entries in plan order.
///
/// # Errors
/// `TooLarge` with `what = "chunks"` at the first excess (before more are built), or the
/// errors of [`plan_chunks`].
pub(crate) fn build_chunks(inputs: &[ChunkInput]) -> Result<Vec<PackChunk>, BatchError> {
    let mut out: Vec<PackChunk> = Vec::new();
    let mut i = 0;
    while i < inputs.len() {
        let first = &inputs[i];
        let run_end = inputs[i..]
            .iter()
            .position(|e| {
                e.snapshot != first.snapshot
                    || e.printer != first.printer
                    || e.secret != first.secret
            })
            .map_or(inputs.len(), |p| i + p);
        let planned: Vec<PlannedRow> = inputs[i..run_end]
            .iter()
            .map(|e| PlannedRow::new(e.entry_no, e.bytes).with_copies(e.copies))
            .collect();
        for mut c in plan_chunks(&planned, 1, MAX_LABELS_PER_CHUNK)? {
            if out.len() as u64 >= u64::from(MAX_CHUNKS) {
                return Err(BatchError::TooLarge {
                    what: "chunks",
                    limit: u64::from(MAX_CHUNKS),
                });
            }
            c.chunk_no = out.len() as u32 + 1;
            out.push(PackChunk {
                chunk: c,
                snapshot: first.snapshot,
                printer: first.printer.clone(),
                contains_secrets: first.secret,
            });
        }
        i = run_end;
    }
    Ok(out)
}

/// The progress of one entry of a chunk.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EntryProgress {
    /// All its labels are confirmed.
    Printed,
    /// The confirmed count ends inside its labels.
    Printing,
    /// None of its labels is confirmed.
    Queued,
}

/// Map `labels_confirmed` of a chunk's job to its entries with prefix sums of copies
/// (LP-403): entry `k` owns labels `[S_k, S_k + copies_k)`.
pub fn chunk_progress(chunk: &Chunk, labels_confirmed: u32) -> Vec<EntryProgress> {
    let mut sum = 0u32;
    chunk
        .row_copies
        .iter()
        .map(|&c| {
            let start = sum;
            sum = sum.saturating_add(c);
            if sum <= labels_confirmed {
                EntryProgress::Printed
            } else if start < labels_confirmed {
                EntryProgress::Printing
            } else {
                EntryProgress::Queued
            }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn input(no: u32, snapshot: usize, secret: bool) -> ChunkInput {
        ChunkInput {
            entry_no: no,
            snapshot,
            printer: PrinterId("p".into()),
            secret,
            copies: 1,
            bytes: 10,
        }
    }

    #[test]
    fn secret_and_plain_entries_never_share_a_chunk() {
        // Same template snapshot and printer: only the secret flag differs.
        let v = [
            input(1, 0, false),
            input(2, 0, true),
            input(3, 0, true),
            input(4, 0, false),
        ];
        let c = build_chunks(&v).unwrap();
        let shape: Vec<(Vec<u32>, bool)> = c
            .iter()
            .map(|c| (c.chunk().rows.clone(), c.contains_secrets()))
            .collect();
        assert_eq!(
            shape,
            [(vec![1], false), (vec![2, 3], true), (vec![4], false)]
        );
        assert_eq!(c[2].chunk().chunk_no, 3);
    }

    #[test]
    fn a_chunk_never_splits_an_entry_and_respects_the_label_cap() {
        let mut v: Vec<ChunkInput> = (1..=3).map(|n| input(n, 0, false)).collect();
        for e in &mut v {
            e.copies = 600;
        }
        let c = build_chunks(&v).unwrap();
        assert_eq!(c.len(), 3);
        assert!(c.iter().all(|c| c.chunk().labels == 600));
    }
}
