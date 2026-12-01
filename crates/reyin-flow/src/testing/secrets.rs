use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use super::lock;
use crate::ports::{BoxFuture, SecretError, SecretRef, SecretStore, SecretValue};

const MAX_ENTRIES: usize = 64;
const MAX_LOG: usize = 1000;

#[derive(Default)]
struct Inner {
    values: HashMap<SecretRef, SecretValue>,
    script: VecDeque<SecretError>,
    requested: Vec<String>,
}

/// A secret store in memory. Applies the length rule when a value is added, can be told
/// to fail the next calls, and records which names were asked for (names, never values).
/// `Debug` prints the number of entries only.
#[derive(Default)]
pub struct FakeSecrets {
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for FakeSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeSecrets")
            .field("entries", &lock(&self.inner).values.len())
            .finish()
    }
}

impl FakeSecrets {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a secret.
    ///
    /// # Errors
    ///
    /// The length rule ([`SecretError::TooShort`], [`SecretError::TooLong`]);
    /// [`SecretError::NotFound`] for a name outside the grammar; [`SecretError::Denied`]
    /// when the fake is full.
    pub fn insert(&self, name: &str, value: &[u8]) -> Result<(), SecretError> {
        let r = SecretRef::parse(name).ok_or(SecretError::NotFound)?;
        let v = SecretValue::from_slice(value)?;
        let mut g = lock(&self.inner);
        if g.values.len() >= MAX_ENTRIES && !g.values.contains_key(&r) {
            return Err(SecretError::Denied);
        }
        g.values.insert(r, v);
        Ok(())
    }

    /// Makes the next `get` fail with `e` (queued; one error per call).
    pub fn fail_next(&self, e: SecretError) {
        lock(&self.inner).script.push_back(e);
    }

    /// The names asked for so far (at most 1000).
    #[must_use]
    pub fn requested(&self) -> Vec<String> {
        lock(&self.inner).requested.clone()
    }
}

impl SecretStore for FakeSecrets {
    fn get<'a>(&'a self, r: &'a SecretRef) -> BoxFuture<'a, Result<SecretValue, SecretError>> {
        Box::pin(async move {
            let mut g = lock(&self.inner);
            if g.requested.len() < MAX_LOG {
                g.requested.push(r.as_str().to_owned());
            }
            if let Some(e) = g.script.pop_front() {
                return Err(e);
            }
            let v = g.values.get(r).ok_or(SecretError::NotFound)?;
            SecretValue::from_slice(v.expose())
        })
    }
}
