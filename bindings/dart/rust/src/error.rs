//! Error mapping across the Dart glue boundary.
//!
//! Every failure becomes a `{"code","message","retryable"}` JSON object with the
//! stable model `E_*` code. Messages never echo document content, record values,
//! secrets or serde diagnostics that contain input: parse failures use fixed text.

use reyin::ErrorCode;

/// A boundary error: stable code, human-readable message and retryability.
#[derive(Clone, Debug)]
pub struct GlueError {
    /// Stable error code (`E_*`).
    pub code: String,
    /// Human-readable message.
    pub message: String,
    /// Whether the call may be retried unchanged.
    pub retryable: bool,
}

impl GlueError {
    /// Build an error from a stable code.
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            retryable: false,
        }
    }

    /// A retryable error.
    pub fn retryable(code: &str, message: impl Into<String>) -> Self {
        Self {
            retryable: true,
            ..Self::new(code, message)
        }
    }

    /// A malformed argument (fixed description, never input text).
    pub fn invalid(what: &str) -> Self {
        Self::new(
            ErrorCode::EInvalidDocument.as_str(),
            format!("invalid {what}"),
        )
    }

    /// An operation this build does not support.
    pub fn unsupported(what: &str) -> Self {
        Self::new(
            ErrorCode::EUnsupportedOption.as_str(),
            format!("{what} is not supported"),
        )
    }

    /// An internal failure (a bug).
    pub fn internal(what: &str) -> Self {
        Self::new(ErrorCode::EInternal.as_str(), what)
    }

    /// A busy/admission failure that may be retried.
    pub fn busy(what: &str) -> Self {
        Self::retryable(ErrorCode::ETransportBusy.as_str(), what)
    }

    /// The wire shape used by callbacks and `last error`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "code": self.code,
            "message": self.message,
            "retryable": self.retryable,
        })
    }
}

impl From<reyin::Error> for GlueError {
    fn from(error: reyin::Error) -> Self {
        Self {
            code: error.code.as_str().to_string(),
            message: error.message,
            retryable: error.retryable,
        }
    }
}

impl From<serde_json::Error> for GlueError {
    fn from(_error: serde_json::Error) -> Self {
        // Never forward serde diagnostics: they can echo input fragments.
        Self::invalid("JSON argument")
    }
}

impl From<reyin_templates::TemplateError> for GlueError {
    fn from(error: reyin_templates::TemplateError) -> Self {
        // TemplateError messages are designed to never contain record values or
        // secrets; keep them for actionable diagnostics.
        Self::new(ErrorCode::EInvalidDocument.as_str(), error.to_string())
    }
}

impl From<reyin_data::DataError> for GlueError {
    fn from(error: reyin_data::DataError) -> Self {
        let code = match &error {
            reyin_data::DataError::Unsupported { .. } => ErrorCode::EUnsupportedFormat,
            reyin_data::DataError::TooLarge { .. } => ErrorCode::EDocumentTooLarge,
            _ => ErrorCode::EInvalidDocument,
        };
        Self::new(code.as_str(), error.to_string())
    }
}

impl From<reyin_qr::Error> for GlueError {
    fn from(error: reyin_qr::Error) -> Self {
        let code = match &error {
            reyin_qr::Error::TooLong { .. } => ErrorCode::EQrDoesNotFit,
            _ => ErrorCode::EInvalidDocument,
        };
        Self::new(code.as_str(), error.to_string())
    }
}

impl From<reyin_render::RenderError> for GlueError {
    fn from(error: reyin_render::RenderError) -> Self {
        Self::from(error.into_model_error())
    }
}

impl From<reyin_sync::SyncError> for GlueError {
    fn from(error: reyin_sync::SyncError) -> Self {
        let code = match &error {
            reyin_sync::SyncError::InsecureChannel(_) => ErrorCode::EInsecureChannel,
            _ => ErrorCode::ESync,
        };
        Self::new(code.as_str(), error.to_string())
    }
}

impl From<reyin_channel::ChannelError> for GlueError {
    fn from(error: reyin_channel::ChannelError) -> Self {
        // Fixed text: the channel error never echoes the endpoint.
        Self::new(ErrorCode::EInsecureChannel.as_str(), error.to_string())
    }
}

impl From<reyin_ipp::server::IppServerError> for GlueError {
    fn from(error: reyin_ipp::server::IppServerError) -> Self {
        Self::new(ErrorCode::EInternal.as_str(), error.to_string())
    }
}

impl From<reyin_model::transport::TransportError> for GlueError {
    fn from(error: reyin_model::transport::TransportError) -> Self {
        use reyin_model::transport::TransportError;
        let code = match &error {
            TransportError::Timeout => ErrorCode::ETransportTimeout,
            TransportError::Gone => ErrorCode::ETransportGone,
            TransportError::Pipe(_) => ErrorCode::ETransportPipe,
            TransportError::Busy(_) => ErrorCode::ETransportBusy,
            TransportError::Permission(_) => ErrorCode::EPermissionRequired,
            TransportError::Unsupported => ErrorCode::EUnsupportedOption,
            TransportError::Io(_) => ErrorCode::EInternal,
            // TransportError is non_exhaustive: an unknown error maps to the
            // generic internal code rather than failing the binding.
            _ => ErrorCode::EInternal,
        };
        Self {
            code: code.as_str().to_string(),
            message: error.to_string(),
            retryable: matches!(
                error,
                TransportError::Timeout | TransportError::Gone | TransportError::Busy(_)
            ),
        }
    }
}

impl From<std::io::Error> for GlueError {
    fn from(error: std::io::Error) -> Self {
        Self::new(
            ErrorCode::EJournal.as_str(),
            format!("I/O error: {}", error.kind()),
        )
    }
}

impl std::fmt::Display for GlueError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

/// A result with the boundary error type.
pub type GlueResult<T> = Result<T, GlueError>;
