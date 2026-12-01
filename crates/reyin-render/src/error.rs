//! Errors produced while laying out a label.

use reyin_model::{Error, ErrorCode};

/// One error per failure class, converting into [`reyin_model::Error`] with a stable
/// code. Layout fails closed: nothing is clamped or truncated to make a document fit.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RenderError {
    /// The document is structurally invalid (`LabelDocument::validate` findings, bad
    /// element geometry, malformed barcode data, …).
    #[error("invalid document: {0}")]
    InvalidDocument(String),
    /// The page or an element exceeds a size backstop.
    #[error("document too large: {0}")]
    TooLarge(String),
    /// A QR payload does not fit its frame at ECC ≥ M (see `reyin-qr`).
    #[error("QR code does not fit: {0}")]
    QrDoesNotFit(String),
    /// A raw passthrough element targets a different printer language.
    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),
    /// An option value has no meaning for this element or symbology.
    #[error("unsupported option: {0}")]
    UnsupportedOption(String),
    /// Barcode data cannot be encoded in the requested symbology.
    #[error("barcode: {0}")]
    Barcode(String),
    /// Decoding an image asset failed.
    #[error("image: {0}")]
    Image(String),
    /// An SVG asset failed to parse or render.
    #[error("SVG: {0}")]
    Svg(String),
    /// Loading a font failed.
    #[error("font: {0}")]
    Font(String),
    /// A date pattern, offset or timezone is invalid.
    #[error("date: {0}")]
    Date(String),
    /// A reyin-model level error (used when a sub-step already produced one).
    #[error(transparent)]
    Model(#[from] Error),
}

impl RenderError {
    /// The stable code this error converts into.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidDocument(_)
            | Self::Barcode(_)
            | Self::Image(_)
            | Self::Svg(_)
            | Self::Font(_)
            | Self::Date(_) => ErrorCode::EInvalidDocument,
            Self::TooLarge(_) => ErrorCode::EDocumentTooLarge,
            Self::QrDoesNotFit(_) => ErrorCode::EQrDoesNotFit,
            Self::UnsupportedFormat(_) => ErrorCode::EUnsupportedFormat,
            Self::UnsupportedOption(_) => ErrorCode::EUnsupportedOption,
            Self::Model(e) => e.code,
        }
    }

    /// A `reyin_model::Error` with the same failure, for APIs that return the shared
    /// error type.
    pub fn into_model_error(self) -> Error {
        Error::new(self.code(), self.to_string())
    }
}

impl RenderError {
    /// SVG parse/render failure.
    pub fn svg(msg: impl Into<String>) -> Self {
        Self::Svg(msg.into())
    }

    /// Date pattern, offset or timezone failure.
    pub fn date(msg: impl Into<String>) -> Self {
        Self::Date(msg.into())
    }
}

impl From<RenderError> for Error {
    fn from(e: RenderError) -> Self {
        e.into_model_error()
    }
}
