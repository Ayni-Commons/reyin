//! Retry and resolution of doubtful rows: the types of `retry_failed` and
//! `resolve_interrupted`, and the pure arithmetic behind them.
//!
//! # Retry (`retry_failed`)
//!
//! A batch in `CompletedWithFailures` can be retried. Only rows that are `Failed` (and,
//! when the caller asks, `Interrupted`) are taken; each goes into a **new chunk** with a
//! new number, so a retried label is a new core job with its own idempotency key
//! (`<batch>:<chunk number>`). Chunk numbers are never reused, so a retry can never name,
//! and so never resend, a chunk that was already printed or is still in flight. A retried
//! row gets **new counter values**: core allocates them when it accepts the new job, and the
//! counters the failed job consumed are not given back.
//!
//! # Doubtful rows
//!
//! A row that is `Interrupted` may or may not have printed. The batch layer never resends
//! one by itself. Two explicit paths exist and both can print a label twice:
//!
//! * [`RetryScope::FailedAndInterrupted`](crate::RetryScope) puts the doubtful rows of
//!   finished jobs into the retry.
//! * `resolve_interrupted(ResumeFrom)` decides what a core job that is paused and waiting
//!   for a person does with its doubtful labels (see [`ResumeFrom`]).

use serde::{Deserialize, Serialize};

use crate::RowState;

/// What a core job that is waiting for a person does with its doubtful labels.
///
/// The choice is always explicit: there is no default and no silent resend. Mirror of the
/// core type of the same name.
///
/// **A label can print twice.** When a job stops with a label whose outcome is unknown (the
/// printer may have printed it before the link or the host failed), `FirstUnconfirmed` and
/// `Label` send it again. If it had already printed, the shelf ends up with a duplicate
/// label, and with a **new counter value** if the label carries a counter. `Skip` never
/// sends it again, so a label that did not print stays missing and its row stays
/// `Interrupted` for a person to look at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum ResumeFrom {
    /// Send again from the first label that was never confirmed. Any doubtful label may be
    /// duplicated.
    FirstUnconfirmed,
    /// Send again from this 1-based label of the chunk's job (the number a person saw in
    /// "label n may have printed"). Labels before it are not sent again; the label and the
    /// ones after it may be duplicated. A number below the first unconfirmed label starts
    /// at that label.
    Label(u32),
    /// Continue after the doubtful range. Nothing is sent again; the doubtful rows stay
    /// `Interrupted`.
    Skip,
}

/// What a batch that has not ended waits for from a person: its doubtful labels, or a job that
/// core no longer resumes (see [`Runner::doubt`](crate::Runner::doubt)). When several apply, the
/// answer is the first of: `Expired`, `ExpiredUnsent` with `others` false, `NeedsChoice`,
/// `Ended`, `ExpiredUnsent` with `others` true.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Doubt {
    /// The job that was printing them waited for a person for 24 hours, and core no longer
    /// resumes it. Nothing sends its labels again: only canceling the batch ends it.
    Expired,
    /// A job with no label in doubt (stopped by a printer problem, say) waited for a person for
    /// 24 hours, and core no longer resumes it: the labels it had not sent are never sent.
    ExpiredUnsent {
        /// The rest of the batch can still move, and [`Runner::resume`](crate::Runner::resume)
        /// sends it. When false, only canceling the batch ends it.
        others: bool,
    },
    /// The job that was printing them waits for a person's choice
    /// ([`Runner::resolve_interrupted`](crate::Runner::resolve_interrupted)).
    NeedsChoice,
    /// The job that was printing them ended. The batch can go on, without these labels.
    Ended,
}

/// What a retry did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub struct RetryReport {
    /// Rows put into new chunks. Each got new counter values when core accepts its chunk.
    pub retried: u32,
    /// Rows of the chosen scope that were not retried because they used all their attempts
    /// (`BatchConfig::max_attempts`).
    pub exhausted: u32,
    /// New chunks created.
    pub new_chunks: u32,
}

/// What the host knows about one stored row, for building a retry chunk. No cell value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RetryRow {
    /// Labels the row owns (its copies).
    pub copies: u32,
    /// Serialized size of its record, in bytes.
    pub record_bytes: usize,
    /// Rows of different groups never share a retry chunk (a pack: template snapshot and
    /// secret flag). A plain batch has one group, `0`.
    pub group: u64,
    /// The printer lane and media the row's chunk needs.
    pub lane: crate::Lane,
}

impl RetryRow {
    /// A row's copies and record size, in group `0` and the default lane.
    pub fn new(copies: u32, record_bytes: usize) -> Self {
        Self {
            copies,
            record_bytes,
            group: 0,
            lane: crate::Lane::default(),
        }
    }

    /// The same row in `group` and `lane`.
    #[must_use]
    pub fn with_class(mut self, group: u64, lane: crate::Lane) -> Self {
        self.group = group;
        self.lane = lane;
        self
    }
}

/// Whether a retry takes a row in `state`.
pub(crate) fn takes(state: RowState, with_interrupted: bool) -> bool {
    match state {
        RowState::Failed(_) => true,
        RowState::Interrupted => with_interrupted,
        _ => false,
    }
}

/// The labels a job owns before the row at each position, as a prefix sum, plus the end label
/// of each row: row `k` owns labels `before[k] + 1 ..= end[k]` (1-based).
pub(crate) fn label_ends(row_copies: &[u32]) -> Vec<u64> {
    let mut sum = 0u64;
    row_copies
        .iter()
        .map(|&c| {
            sum += u64::from(c);
            sum
        })
        .collect()
}

/// The 0-based count of labels a resume leaves alone: labels up to it are not sent again.
///
/// This is an upper bound of what core uses, so the rows chosen for resending are never more
/// than core will send: a row left `Interrupted` that core did resend is only a missed
/// update, while a row marked `Queued` that core skips would later be marked `Printed` for a
/// label that never printed.
pub(crate) fn resume_after(from: ResumeFrom, confirmed: u32) -> u64 {
    match from {
        ResumeFrom::FirstUnconfirmed => u64::from(confirmed),
        ResumeFrom::Label(n) => u64::from(n.saturating_sub(1).max(confirmed)),
        // Nothing is sent again: no label is "after" it.
        ResumeFrom::Skip => u64::MAX,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use reyin_model::ErrorCode;

    #[test]
    fn takes_only_failed_and_optionally_interrupted() {
        for s in [
            RowState::Pending,
            RowState::Queued,
            RowState::Printing,
            RowState::Printed,
            RowState::invalid(ErrorCode::EInternal),
        ] {
            assert!(!takes(s, true), "{s:?}");
            assert!(!takes(s, false), "{s:?}");
        }
        assert!(takes(RowState::Failed(ErrorCode::EInternal), false));
        assert!(!takes(RowState::Interrupted, false));
        assert!(takes(RowState::Interrupted, true));
    }

    #[test]
    fn label_ends_and_resume_points() {
        assert_eq!(label_ends(&[2, 1, 3]), [2, 3, 6]);
        assert_eq!(resume_after(ResumeFrom::FirstUnconfirmed, 4), 4);
        assert_eq!(resume_after(ResumeFrom::Label(3), 1), 2);
        // A label before the first unconfirmed one starts at that one.
        assert_eq!(resume_after(ResumeFrom::Label(2), 4), 4);
        assert_eq!(resume_after(ResumeFrom::Label(0), 0), 0);
        assert_eq!(resume_after(ResumeFrom::Skip, 4), u64::MAX);
    }

    #[test]
    fn choices_serialize() {
        for f in [
            ResumeFrom::FirstUnconfirmed,
            ResumeFrom::Label(7),
            ResumeFrom::Skip,
        ] {
            let back: ResumeFrom =
                serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
            assert_eq!(back, f);
        }
        let r = RetryReport::default();
        let back: RetryReport = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }
}
