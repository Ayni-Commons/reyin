//! Secrets: a reference, a zeroizing value and the store trait.

use std::fmt;

use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::{BoxFuture, is_label};
use crate::limits;

/// The name of a stored secret (`[a-z0-9][a-z0-9_.-]{0,63}`). It names a secret and is
/// never the secret. A flow file cannot carry one (there is no secret form).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SecretRef(String);

impl SecretRef {
    /// Parses a name; `None` when it does not follow the grammar.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        is_label(name, limits::MAX_SECRET_REF).then(|| Self(name.to_owned()))
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a secret could not be given. Fixed sentences; no name and no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SecretError {
    /// The store has no secret of that name.
    #[error("secret not found")]
    NotFound,
    /// The secret is shorter than [`limits::MIN_SECRET_BYTES`], so the run scrubber
    /// could not tell it from other text. Consumers treat this as a `Policy` failure.
    #[error("secret is too short")]
    TooShort,
    /// The secret is longer than [`limits::MAX_SECRET_BYTES`].
    #[error("secret is too long")]
    TooLong,
    /// The caller may not read this secret.
    #[error("secret access denied")]
    Denied,
    /// The store cannot answer now (a locked keychain, a file being replaced).
    /// Transient: the step is retried, never failed for good.
    #[error("secret store temporarily unavailable")]
    Unavailable,
}

impl SecretError {
    /// Whether asking again later can succeed.
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable)
    }
}

/// A secret value. The bytes are wiped when the value is dropped.
///
/// * There is no `Clone`, `Display`, `Serialize`, `PartialEq` or `Hash`: a copy or a
///   rendering is a decision made at one place, [`SecretValue::expose`].
/// * `Debug` prints `<redacted>` and nothing else, not even the length.
/// * The length rule is checked when the value is made: at least
///   [`limits::MIN_SECRET_BYTES`] and at most [`limits::MAX_SECRET_BYTES`] bytes.
///
/// Limit: a `Vec` that was grown before it reached [`SecretValue::new`] may have left
/// copies in memory the process has freed; callers should build the vector at its final
/// size.
///
/// A value is never written to a file or sent through serde:
///
/// ```compile_fail
/// fn needs_serialize<T: serde::Serialize>() {}
/// needs_serialize::<reyin_flow::SecretValue>();
/// ```
///
/// ```compile_fail
/// fn needs_clone<T: Clone>() {}
/// needs_clone::<reyin_flow::SecretValue>();
/// ```
pub struct SecretValue(Zeroizing<Vec<u8>>);

impl SecretValue {
    /// Takes the bytes (which are wiped at once when the length rule refuses them).
    ///
    /// # Errors
    ///
    /// [`SecretError::TooShort`] or [`SecretError::TooLong`].
    pub fn new(bytes: Vec<u8>) -> Result<Self, SecretError> {
        let bytes = Zeroizing::new(bytes);
        Self::check(bytes.len())?;
        Ok(Self(bytes))
    }

    /// Copies the bytes after checking the length, so a value over the limit is never
    /// copied.
    ///
    /// # Errors
    ///
    /// As [`SecretValue::new`].
    pub fn from_slice(bytes: &[u8]) -> Result<Self, SecretError> {
        Self::check(bytes.len())?;
        Ok(Self(Zeroizing::new(bytes.to_vec())))
    }

    fn check(len: usize) -> Result<(), SecretError> {
        if len < limits::MIN_SECRET_BYTES {
            Err(SecretError::TooShort)
        } else if len > limits::MAX_SECRET_BYTES {
            Err(SecretError::TooLong)
        } else {
            Ok(())
        }
    }

    /// The bytes, for the one executor that sends them to the step's own connection.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    /// The length in bytes (zero only after `zeroize`).
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the value was wiped.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl Zeroize for SecretValue {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl ZeroizeOnDrop for SecretValue {}

/// A store of secrets. Implemented by the host (`reyin-hooks`); the `testing` feature has a
/// fake. Called only by executors, for the connection of the step they run (the engine
/// never hands an executor a reference it did not get from that connection).
pub trait SecretStore: Send + Sync {
    /// Reads one secret. A store applies the length rule: a value outside
    /// [`limits::MIN_SECRET_BYTES`]..=[`limits::MAX_SECRET_BYTES`] is an error, and the
    /// error carries no name and no value.
    fn get<'a>(&'a self, r: &'a SecretRef) -> BoxFuture<'a, Result<SecretValue, SecretError>>;
}
