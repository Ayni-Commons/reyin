//! The environment backend (the fallback store, HK-S4).

use std::collections::HashMap;
use std::fmt;

use zeroize::Zeroizing;

use super::{SecretSet, SecretStoreError};

/// Where [`EnvSecrets`] takes its variables from. `take` reads a variable and removes it.
pub trait EnvSource {
    /// Reads the variable `key` and removes it from the source. `None` when it is not set
    /// (or is not valid text).
    fn take(&mut self, key: &str) -> Option<Zeroizing<Vec<u8>>>;
}

/// The process environment. It can only be made through the `unsafe` [`ProcessEnv::new`],
/// because reading-and-removing a variable is not synchronised with C code that reads the
/// environment.
#[derive(Debug)]
pub struct ProcessEnv(());

impl ProcessEnv {
    /// The process environment as a source.
    ///
    /// # Safety
    ///
    /// While the returned value is used, no other thread may read or change the process
    /// environment through anything that bypasses Rust's own environment lock (`getenv`
    /// and `setenv` in C code, resolvers, time-zone code, a foreign library). Rust code that
    /// uses `std::env` is serialised by the standard library and is fine. In practice: build
    /// the source and call [`EnvSecrets::load`] first thing in `main`, before a runtime, a
    /// thread pool or a foreign library is started.
    #[must_use]
    #[allow(unsafe_code)]
    pub unsafe fn new() -> Self {
        Self(())
    }
}

impl EnvSource for ProcessEnv {
    fn take(&mut self, key: &str) -> Option<Zeroizing<Vec<u8>>> {
        let value = std::env::var_os(key)?;
        remove_process_var(key);
        #[cfg(unix)]
        let bytes = std::os::unix::ffi::OsStringExt::into_vec(value);
        #[cfg(not(unix))]
        let bytes = value.into_string().ok()?.into_bytes();
        Some(Zeroizing::new(bytes))
    }
}

/// Removes one variable from the process environment.
///
/// `std::env::remove_var` is `unsafe` since Rust 2024: Rust's own `std::env` calls are
/// serialised by a lock, but C code reading the environment is not. This is the crate's only
/// `unsafe` block; its contract is carried by [`ProcessEnv::new`], the only way to reach it.
#[allow(unsafe_code)]
fn remove_process_var(key: &str) {
    // SAFETY: a `ProcessEnv` exists only through `ProcessEnv::new`, whose caller promised
    // that no non-Rust reader or writer of the environment runs meanwhile. `key` is built
    // from a validated name (no `=`, no NUL), so the call cannot hit its panic conditions.
    unsafe { std::env::remove_var(key) };
}

/// Secrets read once from `REYIN_SECRET_<NAME>` and held in a zeroizing in-memory copy.
///
/// The variables are removed from the process environment as they are read, so later child
/// processes and in-process readers do not see them. Residual: on some platforms the
/// initial environment block stays readable to the same user (for example through
/// `/proc/<pid>/environ` on Linux); this store is the fallback, the owner-only file store
/// is preferred. A change needs a restart: [`EnvSecrets::get_set`] reads the copy, never the
/// environment.
pub struct EnvSecrets {
    values: HashMap<String, Zeroizing<Vec<u8>>>,
}

impl EnvSecrets {
    /// The variable prefix.
    pub const PREFIX: &'static str = "REYIN_SECRET_";

    /// Whether `name` follows `[A-Z0-9_]{1,64}` (the part after the prefix).
    #[must_use]
    pub fn valid_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    }

    /// Reads `REYIN_SECRET_<NAME>` for each name from the process environment and removes
    /// the variables.
    ///
    /// # Safety
    ///
    /// As [`ProcessEnv::new`]: no foreign (non-Rust) code may read or change the environment
    /// while this runs. Call it first thing in `main`, before the async runtime, a thread pool
    /// or a foreign library starts. Threads that only use `std::env` are safe.
    ///
    /// # Errors
    ///
    /// [`SecretStoreError::InvalidName`] for a bad name (nothing is read), or the length and
    /// count errors of [`SecretSet::parse`] for a bad value (the variables are removed
    /// anyway and nothing is kept).
    #[allow(unsafe_code)]
    pub unsafe fn load(names: &[&str]) -> Result<Self, SecretStoreError> {
        // SAFETY: the caller upholds the contract of `ProcessEnv::new` (this function's own).
        let mut source = unsafe { ProcessEnv::new() };
        Self::load_from(&mut source, names)
    }

    /// As [`EnvSecrets::load`], from any [`EnvSource`].
    ///
    /// # Errors
    ///
    /// As [`EnvSecrets::load`].
    pub fn load_from(source: &mut dyn EnvSource, names: &[&str]) -> Result<Self, SecretStoreError> {
        if !names.iter().all(|n| Self::valid_name(n)) {
            return Err(SecretStoreError::InvalidName);
        }
        let mut values = HashMap::new();
        for name in names {
            // Every variable is taken (and so removed) before any value is judged.
            if let Some(v) = source.take(&format!("{}{name}", Self::PREFIX)) {
                values.insert((*name).to_owned(), v);
            }
        }
        for v in values.values() {
            SecretSet::parse(v)?; // checked once at start; the set is dropped (wiped) at once
        }
        Ok(Self { values })
    }

    /// Whether a value was read for `name`.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    /// The one or two values of `name`, parsed from the in-memory copy.
    ///
    /// # Errors
    ///
    /// [`SecretStoreError::NotFound`] when the variable was not set at start.
    pub fn get_set(&self, name: &str) -> Result<SecretSet, SecretStoreError> {
        let raw = self.values.get(name).ok_or(SecretStoreError::NotFound)?;
        SecretSet::parse(raw)
    }
}

impl fmt::Debug for EnvSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvSecrets")
            .field("count", &self.values.len())
            .finish()
    }
}
