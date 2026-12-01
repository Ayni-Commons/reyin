//! The row state machine.
//!
//! [`RowState`] and [`RowOp`] hold the one transition table of a row. A row in
//! `Printed` never moves again, and the only ways into `Printed` start in `Queued`,
//! `Printing` or `Interrupted`, so the batch layer never sends a printed label again
//! unless a person chooses a retry.

use reyin_model::ErrorCode;
use serde::{Deserialize, Serialize};

use crate::BatchError;

/// Why a row was never sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum SkipReason {
    /// Pre-validation refused the row; the code says why.
    Invalid(ErrorCode),
    /// The batch was canceled before the row was sent.
    Canceled,
}

/// The state of one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum RowState {
    /// Valid, not yet in a submitted chunk.
    Pending,
    /// In a chunk recorded for submission (its job id may still be unset).
    Queued,
    /// Its chunk's job is processing and not all its labels are confirmed.
    Printing,
    /// Every copy confirmed. Final.
    Printed,
    /// The job failed or was canceled by core before the row was confirmed.
    Failed(ErrorCode),
    /// Never sent. Final.
    Skipped(SkipReason),
    /// The outcome is unknown; a person chooses.
    Interrupted,
}

/// The state without its payload, for filters, tables and error messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum RowStateKind {
    /// [`RowState::Pending`].
    Pending,
    /// [`RowState::Queued`].
    Queued,
    /// [`RowState::Printing`].
    Printing,
    /// [`RowState::Printed`].
    Printed,
    /// [`RowState::Failed`].
    Failed,
    /// [`RowState::Skipped`].
    Skipped,
    /// [`RowState::Interrupted`].
    Interrupted,
}

impl std::fmt::Display for RowStateKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl RowStateKind {
    /// Every kind, for exhaustive tests.
    pub const ALL: [RowStateKind; 7] = [
        Self::Pending,
        Self::Queued,
        Self::Printing,
        Self::Printed,
        Self::Failed,
        Self::Skipped,
        Self::Interrupted,
    ];

    /// The stable name, used in error messages.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Printing => "printing",
            Self::Printed => "printed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Interrupted => "interrupted",
        }
    }
}

/// A request to change the state of a row. Each variant is one cause in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RowOp {
    /// The row was put into a chunk recorded for submission.
    Queue,
    /// Core started printing the row's labels.
    Start,
    /// The job was paused before the row was reached.
    Requeue,
    /// Every copy is confirmed.
    Confirm,
    /// The job failed or was canceled by core with this code.
    Fail(ErrorCode),
    /// The outcome is doubtful.
    Interrupt,
    /// The batch was canceled before the row was sent.
    Cancel,
    /// An explicit retry of a failed row, or a person's choice to resend a doubtful one.
    Retry,
}

impl RowOp {
    /// The operation name used in [`BatchError::InvalidRowState`].
    pub const fn name(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Start => "start",
            Self::Requeue => "requeue",
            Self::Confirm => "confirm",
            Self::Fail(_) => "fail",
            Self::Interrupt => "interrupt",
            Self::Cancel => "cancel",
            Self::Retry => "retry",
        }
    }
}

impl RowState {
    /// The kind of this state.
    pub const fn kind(&self) -> RowStateKind {
        match self {
            Self::Pending => RowStateKind::Pending,
            Self::Queued => RowStateKind::Queued,
            Self::Printing => RowStateKind::Printing,
            Self::Printed => RowStateKind::Printed,
            Self::Failed(_) => RowStateKind::Failed,
            Self::Skipped(_) => RowStateKind::Skipped,
            Self::Interrupted => RowStateKind::Interrupted,
        }
    }

    /// The state of a row that pre-validation refused: `Skipped(Invalid(code))`.
    pub const fn invalid(code: ErrorCode) -> Self {
        Self::Skipped(SkipReason::Invalid(code))
    }

    /// Whether the row can never change again: `Printed` or `Skipped`.
    pub const fn is_final(&self) -> bool {
        matches!(self, Self::Printed | Self::Skipped(_))
    }

    /// Apply `op`, or refuse it. There is no no-op: a repeated cause is an error, so a
    /// caller that may repeat itself (reconcile) compares states first.
    ///
    /// # Errors
    /// [`BatchError::InvalidRowState`] naming the operation and the current state.
    pub fn apply(self, op: RowOp) -> Result<RowState, BatchError> {
        use RowOp as O;
        use RowState as S;
        let next = match (self, op) {
            (S::Pending, O::Queue) => S::Queued,
            (S::Queued, O::Start) => S::Printing,
            (S::Printing, O::Requeue) => S::Queued,
            (S::Queued | S::Printing | S::Interrupted, O::Confirm) => S::Printed,
            (S::Queued | S::Printing | S::Interrupted, O::Fail(code)) => S::Failed(code),
            (S::Queued | S::Printing, O::Interrupt) => S::Interrupted,
            (S::Pending | S::Queued, O::Cancel) => S::Skipped(SkipReason::Canceled),
            (S::Failed(_) | S::Interrupted, O::Retry) => S::Queued,
            _ => {
                return Err(BatchError::InvalidRowState {
                    op: op.name(),
                    state: self.kind(),
                });
            }
        };
        Ok(next)
    }

    /// Whether `self` may move to `to` by some operation (equal states do not count).
    pub fn can_move_to(self, to: RowState) -> bool {
        use RowOp as O;
        let ops = [
            O::Queue,
            O::Start,
            O::Requeue,
            O::Confirm,
            O::Interrupt,
            O::Cancel,
            O::Retry,
        ];
        match to {
            RowState::Failed(code) => self.apply(O::Fail(code)).is_ok(),
            _ => ops.iter().any(|op| self.apply(*op).ok() == Some(to)),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const CODE: ErrorCode = ErrorCode::EInternal;
    const OPS: [RowOp; 8] = [
        RowOp::Queue,
        RowOp::Start,
        RowOp::Requeue,
        RowOp::Confirm,
        RowOp::Fail(CODE),
        RowOp::Interrupt,
        RowOp::Cancel,
        RowOp::Retry,
    ];

    fn sample(kind: RowStateKind) -> RowState {
        match kind {
            RowStateKind::Pending => RowState::Pending,
            RowStateKind::Queued => RowState::Queued,
            RowStateKind::Printing => RowState::Printing,
            RowStateKind::Printed => RowState::Printed,
            RowStateKind::Failed => RowState::Failed(ErrorCode::EJournal),
            RowStateKind::Skipped => RowState::Skipped(SkipReason::Canceled),
            RowStateKind::Interrupted => RowState::Interrupted,
        }
    }

    #[test]
    fn kind_matches_state_and_names_are_distinct() {
        for k in RowStateKind::ALL {
            assert_eq!(sample(k).kind(), k);
        }
        let mut n: Vec<_> = RowStateKind::ALL.iter().map(|k| k.name()).collect();
        n.sort_unstable();
        n.dedup();
        assert_eq!(n.len(), 7);
        assert_eq!(RowState::invalid(CODE).kind(), RowStateKind::Skipped);
    }

    #[test]
    fn transitions_serialize() {
        for s in [
            RowState::Failed(CODE),
            RowState::invalid(CODE),
            RowState::Printed,
        ] {
            let back: RowState = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(back, s);
        }
    }

    /// The row table of the specification, written out cell by cell: every
    /// (state, operation) pair is listed, and the result is `None` when refused.
    #[test]
    fn transitions_exhaustive() {
        use RowStateKind as K;
        let expected = |k: K, op: RowOp| -> Option<RowState> {
            let s = |x: RowState| Some(x);
            match (k, op) {
                (K::Pending, RowOp::Queue) => s(RowState::Queued),
                (K::Pending, RowOp::Cancel) => s(RowState::Skipped(SkipReason::Canceled)),
                (K::Queued, RowOp::Start) => s(RowState::Printing),
                (K::Queued, RowOp::Confirm) => s(RowState::Printed),
                (K::Queued, RowOp::Fail(c)) => s(RowState::Failed(c)),
                (K::Queued, RowOp::Interrupt) => s(RowState::Interrupted),
                (K::Queued, RowOp::Cancel) => s(RowState::Skipped(SkipReason::Canceled)),
                (K::Printing, RowOp::Requeue) => s(RowState::Queued),
                (K::Printing, RowOp::Confirm) => s(RowState::Printed),
                (K::Printing, RowOp::Fail(c)) => s(RowState::Failed(c)),
                (K::Printing, RowOp::Interrupt) => s(RowState::Interrupted),
                (K::Failed, RowOp::Retry) => s(RowState::Queued),
                (K::Interrupted, RowOp::Confirm) => s(RowState::Printed),
                (K::Interrupted, RowOp::Fail(c)) => s(RowState::Failed(c)),
                (K::Interrupted, RowOp::Retry) => s(RowState::Queued),
                _ => None,
            }
        };
        let mut accepted = 0;
        for k in RowStateKind::ALL {
            for op in OPS {
                let got = sample(k).apply(op);
                match expected(k, op) {
                    Some(to) => {
                        assert_eq!(got.unwrap(), to, "{k:?} {op:?}");
                        accepted += 1;
                    }
                    None => match got {
                        Err(BatchError::InvalidRowState { op: o, state }) => {
                            assert_eq!(o, op.name());
                            assert_eq!(state, k);
                        }
                        other => panic!("{k:?} {op:?} should be refused, got {other:?}"),
                    },
                }
            }
        }
        assert_eq!(accepted, 15);
    }

    #[test]
    fn printed_never_moves_and_only_three_states_reach_it() {
        for op in OPS {
            assert!(RowState::Printed.apply(op).is_err(), "{op:?}");
        }
        let sources: Vec<_> = RowStateKind::ALL
            .into_iter()
            .filter(|k| sample(*k).apply(RowOp::Confirm).is_ok())
            .collect();
        assert_eq!(
            sources,
            [
                RowStateKind::Queued,
                RowStateKind::Printing,
                RowStateKind::Interrupted
            ]
        );
        // No other operation produces Printed.
        for k in RowStateKind::ALL {
            for op in OPS.into_iter().filter(|o| *o != RowOp::Confirm) {
                assert_ne!(sample(k).apply(op).ok(), Some(RowState::Printed));
            }
        }
    }

    #[test]
    fn skipped_is_final_and_failed_only_retries() {
        for op in OPS {
            assert!(RowState::Skipped(SkipReason::Canceled).apply(op).is_err());
            assert!(RowState::invalid(CODE).apply(op).is_err());
        }
        let failed = RowState::Failed(CODE);
        for op in OPS {
            assert_eq!(failed.apply(op).is_ok(), op == RowOp::Retry, "{op:?}");
        }
        assert!(RowState::Printed.is_final() && RowState::invalid(CODE).is_final());
        assert!(!failed.is_final());
    }

    #[test]
    fn can_move_to_agrees_with_apply() {
        assert!(RowState::Pending.can_move_to(RowState::Queued));
        assert!(!RowState::Pending.can_move_to(RowState::Printed));
        assert!(RowState::Printing.can_move_to(RowState::Failed(CODE)));
        assert!(!RowState::Printed.can_move_to(RowState::Queued));
        assert!(!RowState::Queued.can_move_to(RowState::Queued));
    }
}
