//! Error type for [`crate`].

use reyin_model::ErrorCode;

/// Errors produced by `reyin-qr`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The serialized payload exceeds the largest symbol at the lowest ECC (L).
    #[error("payload too long: {len} bytes, at most {max} fit at ECC L (version 40)")]
    TooLong {
        /// Actual serialized length in bytes.
        len: usize,
        /// Maximum that fits at ECC L, version 40 (byte mode).
        max: usize,
    },
    /// The QR encoder rejected the data (never triggered by length; reported defensively).
    #[error("QR encoding failed: {0}")]
    Encode(String),
    /// PNG export failed.
    #[error("PNG export failed: {0}")]
    Png(String),
}

impl From<Error> for reyin_model::Error {
    fn from(e: Error) -> Self {
        let code = match &e {
            Error::TooLong { .. } => ErrorCode::EDocumentTooLarge,
            Error::Encode(_) | Error::Png(_) => ErrorCode::EInternal,
        };
        reyin_model::Error::new(code, e.to_string()).with_source(e)
    }
}
