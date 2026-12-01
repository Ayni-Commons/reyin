//! The one or two values of a secret.

use std::fmt;

use reyin_flow::{SecretError, SecretValue};
use zeroize::{Zeroize, ZeroizeOnDrop};

use super::SecretStoreError;

/// One or two secret values, the current one first (rotation, HK-S7).
///
/// No `Clone`, `Display` or `Serialize`; `Debug` prints `<redacted>`; every value is wiped
/// on drop.
///
/// ```compile_fail
/// fn needs_clone<T: Clone>() {}
/// needs_clone::<reyin_hooks::SecretSet>();
/// ```
///
/// ```compile_fail
/// fn needs_serialize<T: serde::Serialize>() {}
/// needs_serialize::<reyin_hooks::SecretSet>();
/// ```
pub struct SecretSet(Vec<SecretValue>);

impl SecretSet {
    /// The most values a set holds.
    pub const MAX_VALUES: usize = 2;

    /// Builds a set from values already checked by the flow length rule.
    ///
    /// # Errors
    ///
    /// [`SecretStoreError::NotFound`] for no value, [`SecretStoreError::TooManyValues`] for
    /// more than two.
    pub fn new(values: Vec<SecretValue>) -> Result<Self, SecretStoreError> {
        match values.len() {
            0 => Err(SecretStoreError::NotFound),
            1..=2 => Ok(Self(values)),
            _ => Err(SecretStoreError::TooManyValues),
        }
    }

    /// Parses stored text: one value per line, current first. A single trailing newline is
    /// allowed; `\r\n` is read as `\n`. An empty line is a value of length 0, so it is
    /// refused as too short.
    ///
    /// # Errors
    ///
    /// [`SecretStoreError::TooManyValues`], [`SecretStoreError::TooShort`] or
    /// [`SecretStoreError::TooLong`].
    pub fn parse(bytes: &[u8]) -> Result<Self, SecretStoreError> {
        let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        let mut values = Vec::with_capacity(Self::MAX_VALUES);
        for line in body.split(|b| *b == b'\n') {
            if values.len() == Self::MAX_VALUES {
                return Err(SecretStoreError::TooManyValues);
            }
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            values.push(SecretValue::from_slice(line).map_err(|e| match e {
                SecretError::TooLong => SecretStoreError::TooLong,
                _ => SecretStoreError::TooShort,
            })?);
        }
        Self::new(values)
    }

    /// The values, current first.
    pub fn iter(&self) -> impl Iterator<Item = &SecretValue> {
        self.0.iter()
    }

    /// The current value.
    #[must_use]
    pub fn current(&self) -> &SecretValue {
        // `new` guarantees at least one value, and `zeroize` keeps the vector.
        &self.0[0]
    }

    /// The number of values (1 or 2).
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always false: a set holds at least one value.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl Zeroize for SecretSet {
    fn zeroize(&mut self) {
        for v in &mut self.0 {
            v.zeroize();
        }
    }
}

impl ZeroizeOnDrop for SecretSet {}
