//! Reconciling the rows of one chunk with the state of its core job.
//!
//! The core job is the source of truth (it confirms labels separately from sending),
//! so the rows of a chunk are derived from what the job reports and never from what
//! was sent. [`reconcile_chunk`] is a pure function: it reads a [`JobSnapshot`] and
//! the rows' current states and returns the new states. It is idempotent, which is
//! what makes recovery after a restart safe: running it again, or after a crash
//! between two writes, gives the same answer.
//!
//! # Row to label mapping
//!
//! Within a chunk the valid rows are ordered by `row_no`; the row at position `k`
//! (0-based) owns labels `k*copies + 1 ..= (k+1)*copies` of the job (1-based, record
//! major, copies adjacent). With `n` labels confirmed, the rows with
//! `(k+1)*copies <= n` are `Printed`. The first row after them, `k = n / copies`, is
//! the one that may be in flight.
//!
//! # Rule of thumb
//!
//! A label may be printed twice only by a person's choice. So whenever the job ends
//! or stops in a way that leaves the in-flight row's outcome unknown, that row becomes
//! `Interrupted` and never `Failed`, `Queued` or `Skipped`.

use reyin_model::ErrorCode;
use reyin_model::event::{JobState, PauseReason};

use crate::{BatchError, RowOp, RowState};

/// What the batch layer reads from a core job (the fields of `JobInfo` it needs).
///
/// Row states count only confirmed labels (BAT-04). `labels_sent` is read for one purpose:
/// to tell a restarted job with nothing in doubt from one that may have printed a label
/// it never confirmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobSnapshot {
    /// The job's state.
    pub state: JobState,
    /// Why it is paused, when it is.
    pub pause_reason: Option<PauseReason>,
    /// Labels confirmed printed.
    pub labels_confirmed: u32,
    /// Labels written to the printer (never fewer than confirmed).
    pub labels_sent: u32,
    /// The job's error code, when it has one.
    pub error: Option<ErrorCode>,
}

impl JobSnapshot {
    /// A snapshot with no pause reason and no error.
    pub fn new(state: JobState, labels_confirmed: u32) -> Self {
        Self {
            state,
            pause_reason: None,
            labels_confirmed,
            labels_sent: labels_confirmed,
            error: None,
        }
    }
}

/// Who canceled a job that core reports `Canceled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CancelOrigin {
    /// `Batch::cancel`: unsent rows are `Skipped(Canceled)`; the possibly-in-flight row
    /// (first row not fully confirmed, if not `Pending`) and any `Printing` row are
    /// `Interrupted`.
    Batch,
    /// Anything else (for example the command line): unsent rows are `Failed` with the
    /// job's error code, or `Interrupted` without one.
    Other,
}

/// The rows of a chunk after the job's state is applied.
///
/// `rows` are the chunk's valid rows in `row_no` order, `copies` is the batch's copies
/// per row. Only rows that are `Pending`, `Queued` or `Printing` change; `Printed`,
/// `Failed`, `Skipped` and `Interrupted` rows are left alone, so a person's choice on a
/// doubtful row is never overwritten. The result has the same length as `rows`.
///
/// # Errors
/// [`BatchError::InvalidSpec`] with field `copies` when `copies` is zero, and
/// [`BatchError::InvalidRowState`] if a computed change is not in the row table
/// (cannot happen for the inputs above; checked rather than assumed).
pub fn reconcile_chunk(
    copies: u32,
    rows: &[RowState],
    job: &JobSnapshot,
    cancel: CancelOrigin,
) -> Result<Vec<RowState>, BatchError> {
    if copies == 0 {
        return Err(BatchError::InvalidSpec { field: "copies" });
    }
    let row_copies = vec![copies; rows.len()];
    reconcile_chunk_rows(&row_copies, rows, job, cancel)
}

/// Like [`reconcile_chunk`], for a chunk whose rows own different numbers of labels
/// (a row with its own quantity). `row_copies[k]` is the number of labels row `k` owns;
/// row `k` owns the labels after the sum of the first `k` entries.
///
/// # Errors
/// [`BatchError::InvalidSpec`] with field `copies` when a row owns no label, and
/// field `rows` when the two slices differ in length.
pub fn reconcile_chunk_rows(
    row_copies: &[u32],
    rows: &[RowState],
    job: &JobSnapshot,
    cancel: CancelOrigin,
) -> Result<Vec<RowState>, BatchError> {
    if row_copies.len() != rows.len() {
        return Err(BatchError::InvalidSpec { field: "rows" });
    }
    if row_copies.contains(&0) {
        return Err(BatchError::InvalidSpec { field: "copies" });
    }
    let confirmed = u64::from(job.labels_confirmed);
    // Labels owned by the rows before position `k` (prefix sums, computed on the fly).
    let mut before = 0u64;
    // Position of the first row that is not fully confirmed.
    let mut first_open = rows.len() as u64;
    {
        let mut sum = 0u64;
        for (k, c) in row_copies.iter().enumerate() {
            sum += u64::from(*c);
            if sum > confirmed {
                first_open = k as u64;
                break;
            }
        }
    }
    let fallback = job.error.unwrap_or(ErrorCode::EInternal);

    rows.iter()
        .zip(row_copies)
        .enumerate()
        .map(|(k, (&row, &copies))| {
            let first = before + 1;
            let last = before + u64::from(copies);
            before = last;
            if !matches!(
                row,
                RowState::Pending | RowState::Queued | RowState::Printing
            ) {
                return Ok(row);
            }
            let k = k as u64;
            let in_flight = k == first_open;
            // A fully confirmed row is printed whatever the job state says: confirmed
            // labels never go back.
            if k < first_open || job.state == JobState::Completed {
                return step(row, RowOp::Confirm);
            }
            match job.state {
                JobState::Failed => failed_or_interrupted(row, in_flight, fallback),
                JobState::Canceled => match cancel {
                    // The possibly-in-flight row is doubtful even when last seen `Queued`
                    // (a missed `Processing` step, or a restart): never `Skipped`.
                    CancelOrigin::Batch if in_flight && row != RowState::Pending => {
                        step(row, RowOp::Interrupt)
                    }
                    CancelOrigin::Batch if row == RowState::Printing => step(row, RowOp::Interrupt),
                    CancelOrigin::Batch => step(row, RowOp::Cancel),
                    CancelOrigin::Other if in_flight => step(row, RowOp::Interrupt),
                    CancelOrigin::Other => match job.error {
                        Some(code) => step(row, RowOp::Fail(code)),
                        None => step(row, RowOp::Interrupt),
                    },
                },
                JobState::Paused => match &job.pause_reason {
                    Some(PauseReason::NeedsUser {
                        doubtful_from,
                        doubtful_to,
                    }) => {
                        if first <= u64::from(*doubtful_to) && last >= u64::from(*doubtful_from) {
                            step(row, RowOp::Interrupt)
                        } else {
                            keep_queued(row)
                        }
                    }
                    // The host restarted or the job's data is gone: the in-flight row
                    // is doubtful; a secret row cannot be resent from stored values.
                    Some(PauseReason::HostRestarted) if in_flight => step(row, RowOp::Interrupt),
                    Some(PauseReason::SecretsNotRetained | PauseReason::Expired) => {
                        step(row, RowOp::Interrupt)
                    }
                    // Printer problems and offline: the rows keep their state.
                    _ => keep_queued(row),
                },
                // Processing and Reconnecting: the first open row is being printed,
                // the rest wait.
                JobState::Processing | JobState::Reconnecting => {
                    if in_flight {
                        to_printing(row)
                    } else {
                        keep_queued(row)
                    }
                }
                // Pending, Held and any later state: nothing was reached yet.
                _ => keep_queued(row),
            }
        })
        .collect()
}

/// A row in a chunk that has a job is at least `Queued`.
fn keep_queued(row: RowState) -> Result<RowState, BatchError> {
    match row {
        RowState::Pending => row.apply(RowOp::Queue),
        other => Ok(other),
    }
}

fn to_printing(row: RowState) -> Result<RowState, BatchError> {
    match row {
        RowState::Pending => row.apply(RowOp::Queue)?.apply(RowOp::Start),
        RowState::Queued => step(row, RowOp::Start),
        other => Ok(other),
    }
}

fn failed_or_interrupted(
    row: RowState,
    in_flight: bool,
    code: ErrorCode,
) -> Result<RowState, BatchError> {
    let row = keep_queued(row)?;
    if in_flight {
        step(row, RowOp::Interrupt)
    } else {
        step(row, RowOp::Fail(code))
    }
}

/// Apply one operation; a `Pending` row is queued first where the table needs it.
fn step(row: RowState, op: RowOp) -> Result<RowState, BatchError> {
    let row = if row == RowState::Pending && op != RowOp::Cancel {
        row.apply(RowOp::Queue)?
    } else {
        row
    };
    row.apply(op)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn zero_copies_is_refused() {
        let job = JobSnapshot::new(JobState::Processing, 0);
        assert!(matches!(
            reconcile_chunk(0, &[RowState::Queued], &job, CancelOrigin::Batch),
            Err(BatchError::InvalidSpec { field: "copies" })
        ));
    }

    #[test]
    fn empty_chunk_is_empty() {
        let job = JobSnapshot::new(JobState::Completed, 0);
        assert!(
            reconcile_chunk(1, &[], &job, CancelOrigin::Batch)
                .unwrap()
                .is_empty()
        );
    }
}
