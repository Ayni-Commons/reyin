//! Error codes shared across the stack.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Stable error codes. The string form (`E_MEDIA_EMPTY`, …) never changes: Dart, Node,
/// Python and C callers switch on it, and the CLI maps it to exit codes.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum ErrorCode {
    /// Out of labels.
    EMediaEmpty,
    /// Cover or head open.
    ECoverOpen,
    /// Ribbon out.
    ERibbonOut,
    /// Printer not reachable.
    EPrinterOffline,
    /// No such printer.
    EPrinterNotFound,
    /// No such job.
    EJobNotFound,
    /// The transport timed out.
    ETransportTimeout,
    /// The device went away.
    ETransportGone,
    /// The device is claimed by someone else.
    ETransportBusy,
    /// Stall, broken pipe or CRC error.
    ETransportPipe,
    /// The OS needs a permission first.
    EPermissionRequired,
    /// An option is not supported.
    EUnsupportedOption,
    /// A document format is not supported.
    EUnsupportedFormat,
    /// The document is malformed.
    EInvalidDocument,
    /// The document exceeds a limit.
    EDocumentTooLarge,
    /// A QR code does not fit its frame.
    EQrDoesNotFit,
    /// A QR code failed verification.
    EQrVerifyFailed,
    /// No such profile.
    EProfileNotFound,
    /// No such driver.
    EDriverNotFound,
    /// Journal (local database) error.
    EJournal,
    /// Sync error.
    ESync,
    /// Authentication failed.
    EAuth,
    /// Internal error (a bug).
    EInternal,
    /// The batch is in a state that does not allow the call, or a journal batch invariant would be broken.
    EBatchState,
    /// No such batch.
    EBatchNotFound,
    /// A batch plan expired before it was started.
    EBatchPlanExpired,
    /// An idempotency key was reused for a different batch plan.
    EBatchIdempotencyConflict,
    /// An inbound hook delivery was rejected.
    EHookRejected,
    /// An inbound hook delivery was already received.
    EHookDuplicate,
    /// A flow document is invalid.
    EFlowInvalid,
    /// A flow limit was exceeded.
    EFlowLimit,
    /// Invalid control API parameters.
    EApiParams,
    /// The control API call is not allowed.
    EApiNotAllowed,
    /// A hook or connection configuration is invalid.
    EHookConfig,
    /// An outbound request was denied by the egress policy.
    EEgressDenied,
    /// An upstream service could not be reached.
    EUpstreamUnavailable,
    /// An upstream service rejected the request.
    EUpstreamRejected,
    /// A secret reference could not be resolved.
    ESecret,
    /// A channel was refused by the channel policy: plaintext to a non-loopback
    /// address, a pin with a plaintext URL, or a TLS setting below the policy.
    EInsecureChannel,
}

impl ErrorCode {
    /// The stable string form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EMediaEmpty => "E_MEDIA_EMPTY",
            Self::ECoverOpen => "E_COVER_OPEN",
            Self::ERibbonOut => "E_RIBBON_OUT",
            Self::EPrinterOffline => "E_PRINTER_OFFLINE",
            Self::EPrinterNotFound => "E_PRINTER_NOT_FOUND",
            Self::EJobNotFound => "E_JOB_NOT_FOUND",
            Self::ETransportTimeout => "E_TRANSPORT_TIMEOUT",
            Self::ETransportGone => "E_TRANSPORT_GONE",
            Self::ETransportBusy => "E_TRANSPORT_BUSY",
            Self::ETransportPipe => "E_TRANSPORT_PIPE",
            Self::EPermissionRequired => "E_PERMISSION_REQUIRED",
            Self::EUnsupportedOption => "E_UNSUPPORTED_OPTION",
            Self::EUnsupportedFormat => "E_UNSUPPORTED_FORMAT",
            Self::EInvalidDocument => "E_INVALID_DOCUMENT",
            Self::EDocumentTooLarge => "E_DOCUMENT_TOO_LARGE",
            Self::EQrDoesNotFit => "E_QR_DOES_NOT_FIT",
            Self::EQrVerifyFailed => "E_QR_VERIFY_FAILED",
            Self::EProfileNotFound => "E_PROFILE_NOT_FOUND",
            Self::EDriverNotFound => "E_DRIVER_NOT_FOUND",
            Self::EJournal => "E_JOURNAL",
            Self::ESync => "E_SYNC",
            Self::EAuth => "E_AUTH",
            Self::EInternal => "E_INTERNAL",
            Self::EBatchState => "E_BATCH_STATE",
            Self::EBatchNotFound => "E_BATCH_NOT_FOUND",
            Self::EBatchPlanExpired => "E_BATCH_PLAN_EXPIRED",
            Self::EBatchIdempotencyConflict => "E_BATCH_IDEMPOTENCY_CONFLICT",
            Self::EHookRejected => "E_HOOK_REJECTED",
            Self::EHookDuplicate => "E_HOOK_DUPLICATE",
            Self::EFlowInvalid => "E_FLOW_INVALID",
            Self::EFlowLimit => "E_FLOW_LIMIT",
            Self::EApiParams => "E_API_PARAMS",
            Self::EApiNotAllowed => "E_API_NOT_ALLOWED",
            Self::EHookConfig => "E_HOOK_CONFIG",
            Self::EEgressDenied => "E_EGRESS_DENIED",
            Self::EUpstreamUnavailable => "E_UPSTREAM_UNAVAILABLE",
            Self::EUpstreamRejected => "E_UPSTREAM_REJECTED",
            Self::ESecret => "E_SECRET",
            Self::EInsecureChannel => "E_INSECURE_CHANNEL",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The error type every crate converts into.
#[derive(Debug, thiserror::Error)]
#[error("{code}: {message}")]
pub struct Error {
    /// Stable code.
    pub code: ErrorCode,
    /// Human-readable message; never contains secrets or document contents.
    pub message: String,
    /// Whether retrying the same operation can succeed.
    pub retryable: bool,
    /// Underlying cause.
    #[source]
    pub source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl Error {
    /// A non-retryable error.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: false,
            source: None,
        }
    }

    /// A retryable error.
    pub fn retryable(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            retryable: true,
            ..Self::new(code, message)
        }
    }

    /// `EUnsupportedOption` for an operation the implementation does not offer.
    pub fn unsupported(what: &str) -> Self {
        Self::new(
            ErrorCode::EUnsupportedOption,
            format!("{what} is not supported"),
        )
    }

    /// Attach a cause.
    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_form_matches_serde_and_display() {
        for code in [
            ErrorCode::EMediaEmpty,
            ErrorCode::EPrinterNotFound,
            ErrorCode::ETransportPipe,
            ErrorCode::EQrDoesNotFit,
            ErrorCode::EInternal,
        ] {
            let json = serde_json::to_string(&code).unwrap_or_default();
            assert_eq!(json, format!("\"{}\"", code.as_str()));
            assert_eq!(code.to_string(), code.as_str());
        }
    }

    /// Every code, its stable string and a serde round trip (batch C5 MODEL-1).
    #[test]
    #[allow(clippy::unwrap_used)]
    fn codes_round_trip() {
        let all = [
            (ErrorCode::EMediaEmpty, "E_MEDIA_EMPTY"),
            (ErrorCode::ECoverOpen, "E_COVER_OPEN"),
            (ErrorCode::ERibbonOut, "E_RIBBON_OUT"),
            (ErrorCode::EPrinterOffline, "E_PRINTER_OFFLINE"),
            (ErrorCode::EPrinterNotFound, "E_PRINTER_NOT_FOUND"),
            (ErrorCode::EJobNotFound, "E_JOB_NOT_FOUND"),
            (ErrorCode::ETransportTimeout, "E_TRANSPORT_TIMEOUT"),
            (ErrorCode::ETransportGone, "E_TRANSPORT_GONE"),
            (ErrorCode::ETransportBusy, "E_TRANSPORT_BUSY"),
            (ErrorCode::ETransportPipe, "E_TRANSPORT_PIPE"),
            (ErrorCode::EPermissionRequired, "E_PERMISSION_REQUIRED"),
            (ErrorCode::EUnsupportedOption, "E_UNSUPPORTED_OPTION"),
            (ErrorCode::EUnsupportedFormat, "E_UNSUPPORTED_FORMAT"),
            (ErrorCode::EInvalidDocument, "E_INVALID_DOCUMENT"),
            (ErrorCode::EDocumentTooLarge, "E_DOCUMENT_TOO_LARGE"),
            (ErrorCode::EQrDoesNotFit, "E_QR_DOES_NOT_FIT"),
            (ErrorCode::EQrVerifyFailed, "E_QR_VERIFY_FAILED"),
            (ErrorCode::EProfileNotFound, "E_PROFILE_NOT_FOUND"),
            (ErrorCode::EDriverNotFound, "E_DRIVER_NOT_FOUND"),
            (ErrorCode::EJournal, "E_JOURNAL"),
            (ErrorCode::ESync, "E_SYNC"),
            (ErrorCode::EAuth, "E_AUTH"),
            (ErrorCode::EInternal, "E_INTERNAL"),
            (ErrorCode::EBatchState, "E_BATCH_STATE"),
            (ErrorCode::EBatchNotFound, "E_BATCH_NOT_FOUND"),
            (ErrorCode::EBatchPlanExpired, "E_BATCH_PLAN_EXPIRED"),
            (
                ErrorCode::EBatchIdempotencyConflict,
                "E_BATCH_IDEMPOTENCY_CONFLICT",
            ),
            (ErrorCode::EHookRejected, "E_HOOK_REJECTED"),
            (ErrorCode::EHookDuplicate, "E_HOOK_DUPLICATE"),
            (ErrorCode::EFlowInvalid, "E_FLOW_INVALID"),
            (ErrorCode::EFlowLimit, "E_FLOW_LIMIT"),
            (ErrorCode::EApiParams, "E_API_PARAMS"),
            (ErrorCode::EApiNotAllowed, "E_API_NOT_ALLOWED"),
            (ErrorCode::EHookConfig, "E_HOOK_CONFIG"),
            (ErrorCode::EEgressDenied, "E_EGRESS_DENIED"),
            (ErrorCode::EUpstreamUnavailable, "E_UPSTREAM_UNAVAILABLE"),
            (ErrorCode::EUpstreamRejected, "E_UPSTREAM_REJECTED"),
            (ErrorCode::ESecret, "E_SECRET"),
            (ErrorCode::EInsecureChannel, "E_INSECURE_CHANNEL"),
        ];
        let mut seen = std::collections::HashSet::new();
        for (code, text) in all {
            assert_eq!(code.as_str(), text);
            assert!(seen.insert(text), "duplicate string {text}");
            let json = serde_json::to_string(&code).unwrap();
            assert_eq!(json, format!("\"{text}\""));
            assert_eq!(serde_json::from_str::<ErrorCode>(&json).unwrap(), code);
        }
        assert_eq!(seen.len(), 39);
    }

    #[test]
    fn display_includes_code() {
        let e = Error::retryable(ErrorCode::ETransportTimeout, "no reply in 1000 ms");
        assert_eq!(e.to_string(), "E_TRANSPORT_TIMEOUT: no reply in 1000 ms");
        assert!(e.retryable);
    }
}
