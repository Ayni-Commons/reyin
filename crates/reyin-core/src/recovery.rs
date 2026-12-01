//! Recovery hooks: the error taxonomy that maps transport errors, write
//! failures and printer status onto retry / reopen / abort / pause decisions.
//!
//! The state machine that acts on these verdicts lives in
//! [`crate::actor`]; this module is the pure decision logic so it can be
//! unit-tested against the known bug classes (retryable vs fatal, blocking
//! vs informational status reasons).

use std::time::Duration;

use reyin_model::status::{PrinterStatus, StateReason};
use reyin_model::transport::TransportError;
use reyin_model::{Error, ErrorCode};

/// What to do after a fault, per the recovery table in the crate spec.
#[derive(Debug)]
pub(crate) enum Recover {
    /// Retry the failed write after `backoff` (call `soft_reset` first).
    Retry {
        /// How long to wait before retrying.
        backoff: Duration,
    },
    /// The link is lost: close, wait for the same device to come back, reopen.
    Reopen,
    /// Unrecoverable: fail the job with this error.
    Abort(Error),
    /// The printer reported a blocking fault (media, cover, ribbon, jam).
    Fault(Vec<StateReason>),
    /// The last manager handle was dropped; stop the work and leave the job
    /// paused for the next manager (never delete its spool).
    Stop,
}

/// Write retry backoffs: 0.5 s, 1 s, 2 s (spec: "retry 3 times").
pub(crate) const WRITE_BACKOFFS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_millis(1000),
    Duration::from_millis(2000),
];

/// How long to wait for the same device to return before pausing as offline.
pub(crate) const RECONNECT_WINDOW: Duration = Duration::from_secs(30);

/// Per-page confirmation deadline: if a page is neither confirmed nor
/// explained by a printer fault within this time, treat the link as lost.
pub(crate) const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

/// Absolute ceiling for waiting on one confirmation, however long the printer keeps
/// reporting that it is working (a stuck "busy" flag must not hold a job forever).
pub(crate) const CONFIRM_CEILING: Duration = Duration::from_secs(30 * 60);

/// How long `calibrate` waits for the printer to become idle.
pub(crate) const CALIBRATE_TIMEOUT: Duration = Duration::from_secs(30);

/// Classify a transport error during a write. `attempt` is the number of
/// retries already spent on this write (0..3); at 3 the caller must reopen
/// the link rather than retry forever.
pub(crate) fn classify_transport(err: TransportError, attempt: u32) -> Recover {
    use TransportError::*;
    match err {
        Timeout | Busy(_) | Pipe(_) | Gone => {
            if attempt < WRITE_BACKOFFS.len() as u32 {
                Recover::Retry {
                    backoff: WRITE_BACKOFFS[attempt as usize],
                }
            } else {
                Recover::Reopen
            }
        }
        Permission(kind) => Recover::Abort(Error::new(
            ErrorCode::EPermissionRequired,
            format!("permission required before printing: {kind:?}"),
        )),
        Unsupported => Recover::Abort(Error::new(
            ErrorCode::EUnsupportedOption,
            "transport does not support this operation",
        )),
        Io(e) => Recover::Abort(Error::new(ErrorCode::EInternal, format!("io: {e}"))),
        // TransportError is non_exhaustive: an unknown transport error cannot be
        // classified, so stop the job rather than retry blindly.
        _ => Recover::Abort(Error::new(ErrorCode::EInternal, "unknown transport error")),
    }
}

/// Whether a write error merits a `soft_reset` before the next retry
/// (USB: clear halt + class SOFT_RESET; per the spec, "between retries call
/// `soft_reset`").
pub(crate) fn needs_soft_reset(err: &TransportError) -> bool {
    matches!(
        err,
        TransportError::Pipe(_) | TransportError::Timeout | TransportError::Busy(_)
    )
}

/// Fold a [`Recover`] verdict into a user-facing error for call sites that
/// cannot reopen a link themselves (settings, calibrate, identify).
pub(crate) fn recover_err(r: Recover) -> Error {
    match r {
        Recover::Abort(e) => e,
        Recover::Fault(reasons) => Error::new(
            ErrorCode::EPrinterOffline,
            format!(
                "printer fault: {}",
                reasons
                    .iter()
                    .map(|r| r.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
        Recover::Stop => Error::new(ErrorCode::EInternal, "the manager was dropped"),
        Recover::Reopen | Recover::Retry { .. } => {
            Error::retryable(ErrorCode::EPrinterOffline, "printer link is not usable")
        }
    }
}

/// The blocking reasons in a status snapshot (empty = printer can print).
///
/// Warnings such as `media-low` or `marker-supply-low` are deliberately not
/// blocking; `paused` and `offline` describe the printer's own state rather
/// than a fault to recover from (they are handled by the confirmation logic).
pub(crate) fn blocking_reasons(status: &PrinterStatus) -> Vec<StateReason> {
    use StateReason::*;
    status
        .reasons
        .iter()
        .filter(|r| {
            matches!(
                r,
                MediaEmpty
                    | MediaNeeded
                    | MediaJam
                    | CoverOpen
                    | MarkerSupplyEmpty
                    | HeadTooHot
                    | CutterError
                    | MediaNotAuthorized
            )
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_errors_back_off_then_reopen() {
        let mk = |kind: u8| -> TransportError {
            match kind {
                0 => TransportError::Timeout,
                1 => TransportError::Gone,
                2 => TransportError::Busy("claimed".into()),
                _ => TransportError::Pipe("stall".into()),
            }
        };
        for kind in 0u8..4 {
            for (attempt, expected_retry) in [(0u32, true), (1, true), (2, true), (3, false)] {
                match classify_transport(mk(kind), attempt) {
                    Recover::Retry { backoff } => {
                        assert!(expected_retry);
                        assert_eq!(backoff, WRITE_BACKOFFS[attempt as usize]);
                    }
                    Recover::Reopen => assert!(!expected_retry),
                    other => panic!("unexpected verdict: {other:?}"),
                }
            }
        }
    }

    #[test]
    fn fatal_errors_abort() {
        for err in [
            TransportError::Permission(reyin_model::transport::PermissionKind::Usb),
            TransportError::Unsupported,
            TransportError::Io(std::io::Error::other("x")),
        ] {
            assert!(matches!(classify_transport(err, 0), Recover::Abort(_)));
        }
    }

    #[test]
    fn warnings_do_not_block() {
        let mut status = PrinterStatus::idle();
        status.reasons.insert(StateReason::MediaLow);
        status.reasons.insert(StateReason::MarkerSupplyLow);
        assert!(blocking_reasons(&status).is_empty());
        status.reasons.insert(StateReason::MediaEmpty);
        status.reasons.insert(StateReason::CoverOpen);
        let reasons = blocking_reasons(&status);
        assert_eq!(reasons.len(), 2);
    }
}
