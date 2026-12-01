//! The channel error: every refusal carries the registry code `E_INSECURE_CHANNEL`.

use reyin_model::{Error as ModelError, ErrorCode};

/// The stable registry code of every channel refusal.
pub const ERROR_CODE: &str = "E_INSECURE_CHANNEL";

/// Why a channel was refused.
///
/// Messages are fixed text: they never echo the endpoint text, because a pairing
/// URI or a URL may carry user information or other secrets.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ChannelError {
    /// The endpoint text is not a well-formed URL or address of the allowed shape.
    #[error("insecure channel: malformed endpoint ({0})")]
    Malformed(&'static str),
    /// The scheme is not on the allow list for this call.
    #[error("insecure channel: scheme not allowed here ({0})")]
    UnsupportedScheme(&'static str),
    /// The authority carries user information (`user:password@`).
    #[error("insecure channel: user information in the endpoint is refused")]
    UserInfo,
    /// The host is not an accepted spelling of a name or an address.
    #[error("insecure channel: host not accepted ({0})")]
    BadHost(&'static str),
    /// The port is missing where required, zero, or not a plain number.
    #[error("insecure channel: port not accepted")]
    BadPort,
    /// Plaintext (`ws`, `http`, a plain listener) to an address that is not a literal loopback address.
    #[error(
        "insecure channel: plaintext is allowed only at a literal loopback address (use wss or https)"
    )]
    PlaintextRemote,
    /// A certificate pin was supplied for a URL that does not use TLS.
    #[error("insecure channel: a certificate pin cannot be combined with a plaintext URL")]
    PinWithPlaintext,
    /// A TLS configuration could not be built.
    #[error("insecure channel: TLS configuration refused ({0})")]
    Tls(String),
}

impl ChannelError {
    /// The stable registry code, `E_INSECURE_CHANNEL`.
    pub const fn code(&self) -> &'static str {
        ERROR_CODE
    }

    /// Convert into the shared model error.
    pub fn into_model(self) -> ModelError {
        ModelError::new(ErrorCode::EInsecureChannel, self.to_string())
    }
}

impl From<ChannelError> for ModelError {
    fn from(value: ChannelError) -> Self {
        value.into_model()
    }
}
