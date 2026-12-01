//! The error of the secret stores: fixed sentences, no value, no name, no path.

use reyin_flow::SecretError;

/// Why a secret could not be given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SecretStoreError {
    /// No such secret.
    #[error("secret not found")]
    NotFound,
    /// A value is shorter than the flow limit (6 bytes), or a line is empty.
    #[error("secret is too short")]
    TooShort,
    /// A value, or the whole file, is longer than the limit.
    #[error("secret is too long")]
    TooLong,
    /// More than two values (the rotation pair is the most).
    #[error("secret has too many values")]
    TooManyValues,
    /// The name belongs to another connection.
    #[error("secret access denied")]
    Denied,
    /// The store cannot answer now (an I/O error, a worker that failed).
    #[error("secret store temporarily unavailable")]
    Unavailable,
    /// The secrets directory, a file or the parent directory is not private to the running
    /// user, is a symlink, or is not a regular file.
    #[error("insecure permissions on the secret store")]
    InsecurePermissions,
    /// The backend does not exist on this platform.
    #[error("secret backend unsupported")]
    Unsupported,
    /// A name does not follow the grammar of its backend.
    #[error("invalid secret name")]
    InvalidName,
}

impl SecretStoreError {
    /// Whether asking again later can succeed.
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable)
    }
}

impl From<SecretStoreError> for SecretError {
    fn from(e: SecretStoreError) -> Self {
        match e {
            SecretStoreError::NotFound => Self::NotFound,
            SecretStoreError::TooShort => Self::TooShort,
            SecretStoreError::TooLong => Self::TooLong,
            SecretStoreError::Unavailable => Self::Unavailable,
            // Policy failures (permissions, ownership, unsupported, malformed) fail closed
            // as a refusal; the flow engine treats `Denied` as permanent.
            _ => Self::Denied,
        }
    }
}
