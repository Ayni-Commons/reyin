//! The batch state machine.
//!
//! [`BatchState`] and [`BatchOp`] hold the one transition table of a batch. Every
//! change of state goes through [`BatchState::apply`]; a pair the table does not list
//! is refused with [`BatchError::InvalidState`], so there are no hidden states.

use reyin_model::event::PauseReason;
use serde::{Deserialize, Serialize};

use crate::{BatchError, StartMode};

/// The state of a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum BatchState {
    /// Persisted, nothing submitted; waits for `release` (or `cancel`).
    Pending,
    /// Chunks are being submitted or printed.
    Running,
    /// No new chunk is submitted until `resume`.
    Paused,
    /// `cancel` was accepted; the jobs are being canceled.
    Canceling,
    /// Canceled. Terminal.
    Canceled,
    /// Every row is printed or skipped. Terminal.
    Completed,
    /// Nothing left to send, but at least one row failed or is doubtful. Final until
    /// `retry_failed` starts it again.
    CompletedWithFailures,
    /// The store or the runner failed irrecoverably. Terminal.
    Failed,
}

/// Why a batch is paused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum BatchPauseReason {
    /// A person called `pause`.
    User,
    /// Too many chunk failures in a row.
    Error,
    /// A core job paused for a printer reason.
    Printer {
        /// The core reason.
        reason: PauseReason,
    },
    /// The host restarted; a person resumes.
    Restart,
    /// The service shut down.
    Shutdown,
}

/// A request to change the state of a batch. Each variant is one cause in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BatchOp {
    /// `Batch::release`.
    Release,
    /// `Batch::pause`, a core job paused, or shutdown.
    Pause,
    /// `Batch::resume`, or the core job resumed.
    Resume,
    /// `Batch::cancel`.
    Cancel,
    /// Every job was canceled; the cancel is done.
    CancelFinished,
    /// Every row is `Printed` or `Skipped`.
    Complete,
    /// No chunk left to send and at least one row `Failed` or `Interrupted`.
    CompleteWithFailures,
    /// `retry_failed` created new chunks.
    Retry,
    /// The store or the runner failed irrecoverably.
    Fail,
}

impl std::fmt::Display for BatchState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl BatchOp {
    /// The operation name used in [`BatchError::InvalidState`].
    pub const fn name(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Cancel => "cancel",
            Self::CancelFinished => "cancel_finished",
            Self::Complete => "complete",
            Self::CompleteWithFailures => "complete_with_failures",
            Self::Retry => "retry_failed",
            Self::Fail => "fail",
        }
    }
}

/// The result of an accepted [`BatchOp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchTransition {
    /// The state before.
    pub from: BatchState,
    /// The state after; equal to `from` for the idempotent no-ops.
    pub to: BatchState,
}

impl BatchTransition {
    /// Whether the state changed (false for a no-op success).
    pub fn changed(&self) -> bool {
        self.from != self.to
    }
}

impl BatchState {
    /// Every state, for exhaustive tests and listings.
    pub const ALL: [BatchState; 8] = [
        Self::Pending,
        Self::Running,
        Self::Paused,
        Self::Canceling,
        Self::Canceled,
        Self::Completed,
        Self::CompletedWithFailures,
        Self::Failed,
    ];

    /// The state a new batch starts in (the `(none)` rows of the table).
    pub const fn initial(mode: StartMode) -> Self {
        // Exhaustive on purpose: a new mode must choose its state here (fail closed).
        // `StartMode` is `non_exhaustive` only for other crates.
        match mode {
            StartMode::Pending => Self::Pending,
            StartMode::Immediate => Self::Running,
        }
    }

    /// The stable name, used in error messages.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Canceling => "canceling",
            Self::Canceled => "canceled",
            Self::Completed => "completed",
            Self::CompletedWithFailures => "completed_with_failures",
            Self::Failed => "failed",
        }
    }

    /// Whether the state can never change again: `Completed`, `Canceled`, `Failed`.
    /// `CompletedWithFailures` is not terminal in this sense because a retry can start
    /// it again (see [`BatchState::is_finished`]); `Pending` is not terminal either.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Canceled | Self::Failed)
    }

    /// Whether `wait` returns: terminal, or `CompletedWithFailures`.
    pub const fn is_finished(self) -> bool {
        self.is_terminal() || matches!(self, Self::CompletedWithFailures)
    }

    /// Apply `op`, or refuse it.
    ///
    /// Two repeated calls are accepted as no-ops (`from == to`): `pause` while
    /// `Paused`, and `cancel` while `Canceling` or `Canceled`. Everything else the
    /// table does not list is refused, including `resume` while `Running` and
    /// `release` while `Running`. Those two are errors here by decision, not no-ops; a
    /// caller that can see a double click (the runner) must not surface them to a user
    /// as a failure.
    ///
    /// # Errors
    /// [`BatchError::InvalidState`] naming the operation and the current state.
    pub fn apply(self, op: BatchOp) -> Result<BatchTransition, BatchError> {
        use BatchOp as O;
        use BatchState as S;
        let to = match (self, op) {
            (S::Pending, O::Release) => S::Running,
            (S::Pending, O::Cancel) => S::Canceled,
            (S::Running, O::Pause) => S::Paused,
            (S::Paused, O::Pause) => S::Paused,
            (S::Paused, O::Resume) => S::Running,
            (S::Running | S::Paused, O::Cancel) => S::Canceling,
            (S::Canceling | S::Canceled, O::Cancel) => self,
            (S::Canceling, O::CancelFinished) => S::Canceled,
            (S::Running, O::Complete) => S::Completed,
            (S::Running, O::CompleteWithFailures) => S::CompletedWithFailures,
            (S::CompletedWithFailures, O::Retry) => S::Running,
            // Any non-terminal state can fail; `CompletedWithFailures` is final.
            (S::Pending | S::Running | S::Paused | S::Canceling, O::Fail) => S::Failed,
            _ => {
                return Err(BatchError::InvalidState {
                    op: op.name(),
                    state: self,
                });
            }
        };
        Ok(BatchTransition { from: self, to })
    }

    /// The state a stored batch takes after a restart (BAT-53).
    ///
    /// A `Running` batch becomes `Paused` (reason `restart`) unless `auto_resume` is
    /// true. Every other state is unchanged: `Pending` still waits for `release`,
    /// `Canceling` still has to finish, final states stay final. Applying it twice
    /// gives the same result as applying it once.
    pub const fn after_restart(self, auto_resume: bool) -> Self {
        match self {
            Self::Running if !auto_resume => Self::Paused,
            other => other,
        }
    }

    /// The finishing operation due when no row is left to send, if any.
    ///
    /// Only a `Running` batch settles. Rows that are `Pending`, `Queued` or `Printing`
    /// keep it running; otherwise it is `Complete` when nothing failed or is doubtful
    /// and `CompleteWithFailures` when something did.
    pub fn settle(self, counts: &RowCounts) -> Option<BatchOp> {
        if self != Self::Running || counts.in_progress() > 0 {
            return None;
        }
        Some(if counts.failed + counts.interrupted > 0 {
            BatchOp::CompleteWithFailures
        } else {
            BatchOp::Complete
        })
    }
}

/// How many rows are in each state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowCounts {
    /// Valid rows not yet in a submitted chunk.
    pub pending: u32,
    /// Rows in a chunk recorded for submission.
    pub queued: u32,
    /// Rows being printed.
    pub printing: u32,
    /// Rows with every copy confirmed.
    pub printed: u32,
    /// Rows that failed.
    pub failed: u32,
    /// Rows never sent.
    pub skipped: u32,
    /// Rows with an unknown outcome.
    pub interrupted: u32,
}

impl RowCounts {
    /// Count a set of row states.
    pub fn from_states<'a>(states: impl IntoIterator<Item = &'a crate::RowState>) -> Self {
        use crate::RowState as R;
        let mut c = Self::default();
        for s in states {
            let slot = match s {
                R::Pending => &mut c.pending,
                R::Queued => &mut c.queued,
                R::Printing => &mut c.printing,
                R::Printed => &mut c.printed,
                R::Failed(_) => &mut c.failed,
                R::Skipped(_) => &mut c.skipped,
                R::Interrupted => &mut c.interrupted,
            };
            *slot = slot.saturating_add(1);
        }
        c
    }

    /// Rows that still have to be sent or confirmed.
    pub fn in_progress(&self) -> u32 {
        self.pending
            .saturating_add(self.queued)
            .saturating_add(self.printing)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const OPS: [BatchOp; 9] = [
        BatchOp::Release,
        BatchOp::Pause,
        BatchOp::Resume,
        BatchOp::Cancel,
        BatchOp::CancelFinished,
        BatchOp::Complete,
        BatchOp::CompleteWithFailures,
        BatchOp::Retry,
        BatchOp::Fail,
    ];

    #[test]
    fn initial_follows_the_start_mode() {
        assert_eq!(
            BatchState::initial(StartMode::Immediate),
            BatchState::Running
        );
        assert_eq!(BatchState::initial(StartMode::Pending), BatchState::Pending);
    }

    #[test]
    fn terminal_and_finished() {
        let terminal: Vec<_> = BatchState::ALL
            .into_iter()
            .filter(|s| s.is_terminal())
            .collect();
        assert_eq!(
            terminal,
            [
                BatchState::Canceled,
                BatchState::Completed,
                BatchState::Failed
            ]
        );
        assert!(BatchState::CompletedWithFailures.is_finished());
        assert!(!BatchState::CompletedWithFailures.is_terminal());
        assert!(!BatchState::Pending.is_finished());
    }

    #[test]
    fn serde_names() {
        let s = serde_json::to_string(&BatchState::CompletedWithFailures).unwrap();
        assert_eq!(s, "\"completed-with-failures\"");
        let r = BatchPauseReason::Printer {
            reason: PauseReason::Offline,
        };
        let back: BatchPauseReason =
            serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn op_names_are_distinct() {
        let mut names: Vec<_> = OPS.iter().map(|o| o.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), OPS.len());
        let mut states: Vec<_> = BatchState::ALL.iter().map(|s| s.name()).collect();
        states.sort_unstable();
        states.dedup();
        assert_eq!(states.len(), BatchState::ALL.len());
    }

    #[test]
    fn restart_is_idempotent_and_conservative() {
        for s in BatchState::ALL {
            for auto in [false, true] {
                let once = s.after_restart(auto);
                assert_eq!(once.after_restart(auto), once, "{s:?}");
            }
        }
        assert_eq!(BatchState::Running.after_restart(false), BatchState::Paused);
        assert_eq!(BatchState::Running.after_restart(true), BatchState::Running);
        assert_eq!(BatchState::Pending.after_restart(true), BatchState::Pending);
        assert_eq!(
            BatchState::Canceling.after_restart(false),
            BatchState::Canceling
        );
    }

    #[test]
    fn settle_only_for_running_with_nothing_in_progress() {
        let done = RowCounts {
            printed: 3,
            skipped: 1,
            ..RowCounts::default()
        };
        assert_eq!(BatchState::Running.settle(&done), Some(BatchOp::Complete));
        let bad = RowCounts {
            printed: 3,
            interrupted: 1,
            ..RowCounts::default()
        };
        assert_eq!(
            BatchState::Running.settle(&bad),
            Some(BatchOp::CompleteWithFailures)
        );
        let busy = RowCounts {
            printed: 3,
            pending: 1,
            ..RowCounts::default()
        };
        assert_eq!(BatchState::Running.settle(&busy), None);
        for s in BatchState::ALL
            .into_iter()
            .filter(|s| *s != BatchState::Running)
        {
            assert_eq!(s.settle(&done), None, "{s:?}");
        }
    }

    #[test]
    fn counts_from_states() {
        use crate::{RowState as R, SkipReason};
        use reyin_model::ErrorCode;
        let rows = [
            R::Pending,
            R::Queued,
            R::Queued,
            R::Printing,
            R::Printed,
            R::Failed(ErrorCode::EInternal),
            R::Skipped(SkipReason::Canceled),
            R::Interrupted,
        ];
        let c = RowCounts::from_states(&rows);
        assert_eq!((c.pending, c.queued, c.printing, c.printed), (1, 2, 1, 1));
        assert_eq!((c.failed, c.skipped, c.interrupted), (1, 1, 1));
        assert_eq!(c.in_progress(), 4);
    }
}
