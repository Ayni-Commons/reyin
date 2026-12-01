//! The error type of the crate.

use reyin_model::ErrorCode;

use crate::{BatchState, RowStateKind};

/// Everything the batch layer can refuse. Messages name a field or a limit, never a
/// cell value (values may be secrets).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BatchError {
    /// A table-level problem handed up from `reyin-data`.
    #[error("data error: {0}")]
    Data(String),
    /// A structural template error.
    #[error("template error: {0}")]
    Template(String),
    /// The request is not acceptable; `field` names the offending input.
    #[error("invalid batch specification: {field}")]
    InvalidSpec {
        /// The field, for example `copies`, `range.first` or `chunk_size`.
        field: &'static str,
    },
    /// A size limit was exceeded.
    #[error("batch too large: {what} exceeds {limit}")]
    TooLarge {
        /// What is too large: `rows`, `labels`, `records` or `record`.
        what: &'static str,
        /// The limit (a count, or bytes for `records` and `record`).
        limit: u64,
    },
    /// An error of `reyin-core`, with its code and `retryable` kept.
    #[error(transparent)]
    Core(#[from] reyin_model::Error),
    /// The call is not allowed in the current state.
    #[error("operation {op} is not allowed in state {state}")]
    InvalidState {
        /// The operation.
        op: &'static str,
        /// The state the batch is in.
        state: BatchState,
    },
    /// A row change that the row state table does not list.
    #[error("row operation {op} is not allowed in state {state}")]
    InvalidRowState {
        /// The operation.
        op: &'static str,
        /// The state the row is in.
        state: RowStateKind,
    },
    /// The idempotency key names a different request.
    #[error("idempotency key conflict")]
    IdempotencyConflict,
    /// The plan was not started in time.
    #[error("the plan expired")]
    PlanExpired,
    /// The batch cannot be resumed.
    #[error("the batch is not resumable")]
    NotResumable,
    /// No such batch.
    #[error("unknown batch")]
    Unknown,
    /// Too many active batches.
    #[error("too many active batches")]
    Busy,
    /// A job that was cut off by a restart has labels sent but not yet confirmed, and core
    /// has not yet worked out which ones are in doubt. Nothing was sent; check again.
    #[error("the doubtful labels are not known yet; check again in a moment")]
    DoubtNotReady,
    /// The batch store failed.
    #[error("batch store error: {0}")]
    Store(String),
    /// A label pack or a pack plan input is not acceptable. The text is fixed and never
    /// holds a cell value or a secret.
    #[error("label pack error: {0}")]
    Pack(String),
    /// A pack member has no template, or its printer role has no printer.
    #[error("pack member {member} is unbound: {what}")]
    PackUnbound {
        /// The member id (from the pack file: `[a-z][a-z0-9_]*`).
        member: String,
        /// What is missing: `template` or `printer`.
        what: &'static str,
    },
    /// The plan still waits for a secret that a person has to type.
    #[error("the pack plan needs a secret value before it can start")]
    PackNeedsSecret,
    /// A pack with a secret was planned for a source that has no person present.
    #[error("a pack with a secret cannot be planned for an unattended source")]
    PackSecretUntrusted,
    /// A title, an idempotency key or an option holds a supplied secret.
    #[error("a pack title, key or option holds a secret value")]
    PackSecretInMetadata,
    /// A secret would travel over a link that is not encrypted and authenticated, and the
    /// start did not carry the confirmation (LP-830).
    #[error(
        "a secret would be sent over a link that is not encrypted and authenticated; confirm for: {printers}"
    )]
    PackSecretTransport {
        /// The printers and their transports, for the confirmation text (never a value).
        printers: String,
    },
    /// A secret would travel over a plaintext network link whose printer has no host flag, or
    /// over Bluetooth that is not bonded. Refused whatever the run confirms (LP-830, Q11 B).
    #[error(
        "a secret may not be sent over a link that is not encrypted and authenticated; refused for: {printers}"
    )]
    PackSecretLinkRefused {
        /// The printers and their transports (never a value).
        printers: String,
    },
}

impl BatchError {
    /// The stable error code of the shared registry.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Data(_) | Self::Template(_) => ErrorCode::EInvalidDocument,
            Self::InvalidSpec { .. } | Self::NotResumable => ErrorCode::EUnsupportedOption,
            Self::TooLarge { .. } => ErrorCode::EDocumentTooLarge,
            Self::Core(e) => e.code,
            Self::InvalidState { .. } | Self::InvalidRowState { .. } | Self::DoubtNotReady => {
                ErrorCode::EBatchState
            }
            Self::IdempotencyConflict => ErrorCode::EBatchIdempotencyConflict,
            Self::PlanExpired => ErrorCode::EBatchPlanExpired,
            Self::Unknown => ErrorCode::EBatchNotFound,
            Self::Busy => ErrorCode::ETransportBusy,
            Self::Store(_) => ErrorCode::EJournal,
            Self::Pack(_) => ErrorCode::EInvalidDocument,
            Self::PackUnbound { .. }
            | Self::PackSecretUntrusted
            | Self::PackSecretInMetadata
            | Self::PackSecretTransport { .. }
            | Self::PackSecretLinkRefused { .. } => ErrorCode::EUnsupportedOption,
            Self::PackNeedsSecret => ErrorCode::EBatchState,
        }
    }
}

impl From<reyin_data::pack::PackError> for BatchError {
    /// `TooLarge` and `InvalidSpec` keep their batch forms; the use-time rules that the
    /// registry maps to `E_UNSUPPORTED_OPTION` keep that code; the rest is a pack error.
    /// A `PackError` text is fixed and never holds a cell value or a secret.
    fn from(e: reyin_data::pack::PackError) -> Self {
        use reyin_data::pack::{PackError, codes};
        match e {
            PackError::TooLarge { what, limit, .. } => Self::TooLarge { what, limit },
            PackError::InvalidSpec { field, .. } => Self::InvalidSpec { field },
            PackError::Rejected {
                code:
                    codes::CONST_SECRET
                    | codes::PROMPT_KIND
                    | codes::INCLUDE_SECRET
                    | codes::SECRET_DERIVED,
                ..
            } => Self::Core(reyin_model::Error::from(e)),
            other => Self::Pack(other.to_string()),
        }
    }
}

impl From<reyin_data::DataError> for BatchError {
    fn from(e: reyin_data::DataError) -> Self {
        Self::Data(e.to_string())
    }
}

impl From<BatchError> for reyin_model::Error {
    fn from(e: BatchError) -> Self {
        match e {
            BatchError::Core(inner) => inner,
            other => reyin_model::Error::new(other.code(), other.to_string()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn codes_follow_the_registry() {
        let cases = [
            (BatchError::Data("x".into()), ErrorCode::EInvalidDocument),
            (
                BatchError::Template("x".into()),
                ErrorCode::EInvalidDocument,
            ),
            (
                BatchError::InvalidSpec { field: "copies" },
                ErrorCode::EUnsupportedOption,
            ),
            (
                BatchError::TooLarge {
                    what: "rows",
                    limit: 1,
                },
                ErrorCode::EDocumentTooLarge,
            ),
            (
                BatchError::InvalidState {
                    op: "pause",
                    state: BatchState::Completed,
                },
                ErrorCode::EBatchState,
            ),
            (
                BatchError::InvalidRowState {
                    op: "queue",
                    state: RowStateKind::Printed,
                },
                ErrorCode::EBatchState,
            ),
            (
                BatchError::IdempotencyConflict,
                ErrorCode::EBatchIdempotencyConflict,
            ),
            (BatchError::PlanExpired, ErrorCode::EBatchPlanExpired),
            (BatchError::NotResumable, ErrorCode::EUnsupportedOption),
            (BatchError::Unknown, ErrorCode::EBatchNotFound),
            (BatchError::Busy, ErrorCode::ETransportBusy),
            (BatchError::DoubtNotReady, ErrorCode::EBatchState),
            (BatchError::Store("x".into()), ErrorCode::EJournal),
            (BatchError::Pack("x".into()), ErrorCode::EInvalidDocument),
            (
                BatchError::PackUnbound {
                    member: "m".into(),
                    what: "printer",
                },
                ErrorCode::EUnsupportedOption,
            ),
            (BatchError::PackNeedsSecret, ErrorCode::EBatchState),
            (
                BatchError::PackSecretUntrusted,
                ErrorCode::EUnsupportedOption,
            ),
            (
                BatchError::PackSecretInMetadata,
                ErrorCode::EUnsupportedOption,
            ),
            (
                BatchError::PackSecretTransport {
                    printers: "p (tcp)".into(),
                },
                ErrorCode::EUnsupportedOption,
            ),
            (
                BatchError::PackSecretLinkRefused {
                    printers: "p (tcp)".into(),
                },
                ErrorCode::EUnsupportedOption,
            ),
        ];
        for (e, code) in cases {
            assert_eq!(e.code(), code, "{e}");
            let m: reyin_model::Error = e.into();
            assert_eq!(m.code, code);
        }
    }

    #[test]
    fn core_error_keeps_code_and_retryable() {
        let core = reyin_model::Error::retryable(ErrorCode::ETransportBusy, "busy");
        let e = BatchError::from(core);
        assert_eq!(e.code(), ErrorCode::ETransportBusy);
        let back: reyin_model::Error = e.into();
        assert!(back.retryable);
    }
}
