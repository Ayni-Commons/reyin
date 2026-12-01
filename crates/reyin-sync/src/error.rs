//! Error type for the sync crate.

use reyin_model::{Error as ModelError, ErrorCode};

/// Everything that can go wrong in the sync client or hub.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// A protocol frame or payload is malformed or exceeds a limit.
    #[error("invalid sync data: {0}")]
    InvalidData(String),
    /// Authentication, signatures or pairing checks failed.
    #[error("sync authentication failed: {0}")]
    Auth(String),
    /// Local storage failed.
    #[error("sync store error: {0}")]
    Store(String),
    /// The remote closed or the connection was lost.
    #[error("sync connection error: {0}")]
    Connection(String),
    /// The requested operation is not implemented in this build.
    #[error("sync operation not supported: {0}")]
    Unsupported(String),
    /// A key or random source failed.
    #[error("sync crypto error: {0}")]
    Crypto(String),
    /// The channel policy refused the endpoint (plaintext to a non-loopback
    /// address, a pin with a plaintext URL, a TLS configuration below policy).
    /// The text starts with `insecure channel`; the registry code is `E_INSECURE_CHANNEL`.
    #[error("{0}")]
    InsecureChannel(String),
}

impl From<reyin_channel::ChannelError> for SyncError {
    fn from(error: reyin_channel::ChannelError) -> Self {
        Self::InsecureChannel(error.to_string())
    }
}

impl SyncError {
    /// A retryable connection error.
    pub fn connection(message: impl Into<String>) -> Self {
        Self::Connection(message.into())
    }

    /// Convert into the shared model error surface.
    pub fn into_model(self) -> ModelError {
        let code = match &self {
            Self::Auth(_) => ErrorCode::EAuth,
            Self::Unsupported(_) => ErrorCode::EUnsupportedOption,
            Self::InsecureChannel(_) => ErrorCode::EInsecureChannel,
            Self::InvalidData(_) => ErrorCode::EInvalidDocument,
            Self::Store(_) | Self::Connection(_) | Self::Crypto(_) => ErrorCode::ESync,
        };
        ModelError::new(code, self.to_string()).with_source(self)
    }
}

impl From<SyncError> for ModelError {
    fn from(value: SyncError) -> Self {
        value.into_model()
    }
}
