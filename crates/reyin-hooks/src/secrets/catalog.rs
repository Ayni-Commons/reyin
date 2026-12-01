//! The host catalog: each secret name maps to one locator and to exactly one connection
//! (HK-S1), and a store bound to a connection resolves only its own names.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use reyin_flow::{BoxFuture, SecretError, SecretRef, SecretStore, SecretValue};

use super::file::valid_file_name;
use super::{EnvSecrets, FileSecrets, SecretSet, SecretSetStore, SecretStoreError};
use crate::types::ConnectionId;

/// Where a secret lives, from the host configuration. Names only, never values.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SecretLocator {
    /// `env:NAME`: the variable `REYIN_SECRET_<NAME>` read at start.
    Env(String),
    /// `file:NAME`: the file `NAME` in the secrets directory.
    File(String),
}

impl SecretLocator {
    /// Parses `env:NAME` or `file:NAME`. The backend keywords are lowercase; other schemes
    /// (`keychain:`, `age:`) are not built and are refused.
    ///
    /// # Errors
    ///
    /// [`CatalogError::InvalidLocator`].
    pub fn parse(s: &str) -> Result<Self, CatalogError> {
        match s.split_once(':') {
            Some(("env", n)) if EnvSecrets::valid_name(n) => Ok(Self::Env(n.to_owned())),
            Some(("file", n)) if valid_file_name(n) => Ok(Self::File(n.to_owned())),
            _ => Err(CatalogError::InvalidLocator),
        }
    }
}

impl fmt::Display for SecretLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env(n) => write!(f, "env:{n}"),
            Self::File(n) => write!(f, "file:{n}"),
        }
    }
}

/// Why the catalog could not be built. Fixed sentences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CatalogError {
    /// A secret name does not follow the grammar (a literal secret in a name field is
    /// refused here).
    #[error("invalid secret name")]
    InvalidName,
    /// A connection id does not follow the grammar.
    #[error("invalid connection id")]
    InvalidConnection,
    /// A locator is not `env:NAME` or `file:NAME` with a valid name.
    #[error("invalid secret locator")]
    InvalidLocator,
    /// The name is already mapped (to this or another connection).
    #[error("secret name already mapped")]
    DuplicateName,
    /// The locator is already used by another name, which would let two connections read
    /// one secret.
    #[error("secret locator already in use")]
    SharedLocator,
    /// A locator needs a backend that was not supplied (or is unsupported here).
    #[error("secret backend missing")]
    MissingBackend,
    /// A file failed its start-up check; this is fatal (HK-S3).
    #[error("insecure permissions on the secret store")]
    InsecurePermissions,
    /// A start-up check could not complete.
    #[error("secret store check failed")]
    Store,
}

/// What the last read of a connection's secret showed (for `hooks.status`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SecretHealth {
    /// No failed re-check since the last good read.
    Ok,
    /// The last read was refused for permissions; the connection is blocked until the
    /// file is fixed (every read re-checks).
    InsecurePermissions,
}

struct Entry {
    owner: ConnectionId,
    locator: SecretLocator,
}

struct Inner {
    entries: HashMap<SecretRef, Entry>,
    env: Option<EnvSecrets>,
    files: Option<Arc<FileSecrets>>,
    health: Mutex<HashMap<ConnectionId, SecretHealth>>,
    /// Test seam: counts reads and presence checks. Never records a name or a value.
    reads: Option<Arc<AtomicUsize>>,
}

impl Inner {
    fn count_read(&self) {
        if let Some(c) = &self.reads {
            c.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// Builds a [`CatalogSecrets`].
#[derive(Default)]
pub struct CatalogBuilder {
    entries: HashMap<SecretRef, Entry>,
    locators: HashSet<SecretLocator>,
    env: Option<EnvSecrets>,
    files: Option<FileSecrets>,
    reads: Option<Arc<AtomicUsize>>,
}

impl CatalogBuilder {
    /// Test seam: `counter` goes up by one for every read of a secret and every presence
    /// check made through a [`ConnectionSecrets`] of the built catalog. It records no name
    /// and no value, and nothing else changes.
    #[doc(hidden)]
    #[must_use]
    pub fn read_counter(mut self, counter: Arc<AtomicUsize>) -> Self {
        self.reads = Some(counter);
        self
    }

    /// Supplies the environment backend.
    #[must_use]
    pub fn env(mut self, env: EnvSecrets) -> Self {
        self.env = Some(env);
        self
    }

    /// Supplies the file backend.
    #[must_use]
    pub fn files(mut self, files: FileSecrets) -> Self {
        self.files = Some(files);
        self
    }

    /// Maps a secret name to a locator and to its owning connection.
    ///
    /// # Errors
    ///
    /// [`CatalogError::DuplicateName`] when the name is already mapped,
    /// [`CatalogError::SharedLocator`] when another name already uses the locator.
    pub fn secret(
        &mut self,
        name: SecretRef,
        owner: ConnectionId,
        locator: SecretLocator,
    ) -> Result<&mut Self, CatalogError> {
        if self.entries.contains_key(&name) {
            return Err(CatalogError::DuplicateName);
        }
        if !self.locators.insert(locator.clone()) {
            return Err(CatalogError::SharedLocator);
        }
        self.entries.insert(name, Entry { owner, locator });
        Ok(self)
    }

    /// As [`CatalogBuilder::secret`], from the three configuration strings.
    ///
    /// # Errors
    ///
    /// [`CatalogError::InvalidName`], [`CatalogError::InvalidConnection`],
    /// [`CatalogError::InvalidLocator`] and the errors of [`CatalogBuilder::secret`].
    pub fn secret_from_config(
        &mut self,
        name: &str,
        connection: &str,
        locator: &str,
    ) -> Result<&mut Self, CatalogError> {
        let name = SecretRef::parse(name).ok_or(CatalogError::InvalidName)?;
        let owner = ConnectionId::parse(connection).map_err(|_| CatalogError::InvalidConnection)?;
        self.secret(name, owner, SecretLocator::parse(locator)?)
    }

    /// Checks the start-up rules and builds the catalog. A file that exists but fails its
    /// permission checks is fatal; a file that does not exist yet is not (the connection
    /// reports `NotFound` until it does).
    ///
    /// # Errors
    ///
    /// [`CatalogError::MissingBackend`], [`CatalogError::InsecurePermissions`],
    /// [`CatalogError::Store`].
    pub fn build(self) -> Result<CatalogSecrets, CatalogError> {
        for entry in self.entries.values() {
            match &entry.locator {
                SecretLocator::Env(_) if self.env.is_none() => {
                    return Err(CatalogError::MissingBackend);
                }
                SecretLocator::File(name) => {
                    let files = self.files.as_ref().ok_or(CatalogError::MissingBackend)?;
                    files.check(name).map_err(|e| match e {
                        SecretStoreError::InsecurePermissions => CatalogError::InsecurePermissions,
                        _ => CatalogError::Store,
                    })?;
                }
                SecretLocator::Env(_) => {}
            }
        }
        Ok(CatalogSecrets {
            inner: Arc::new(Inner {
                entries: self.entries,
                env: self.env,
                files: self.files.map(Arc::new),
                health: Mutex::new(HashMap::new()),
                reads: self.reads,
            }),
        })
    }
}

/// The catalog the host wires in. It is not itself a store: a store is bound to one
/// connection with [`CatalogSecrets::for_connection`], because a store that does not know
/// who is asking cannot enforce HK-S1.
#[derive(Clone)]
pub struct CatalogSecrets {
    inner: Arc<Inner>,
}

impl CatalogSecrets {
    /// Starts a catalog.
    #[must_use]
    pub fn builder() -> CatalogBuilder {
        CatalogBuilder::default()
    }

    /// A store that resolves only the names owned by `connection`.
    #[must_use]
    pub fn for_connection(&self, connection: ConnectionId) -> ConnectionSecrets {
        ConnectionSecrets {
            inner: Arc::clone(&self.inner),
            connection,
        }
    }

    /// What the last read of `connection` showed.
    #[must_use]
    pub fn health(&self, connection: &ConnectionId) -> SecretHealth {
        lock(&self.inner.health)
            .get(connection)
            .copied()
            .unwrap_or(SecretHealth::Ok)
    }
}

impl fmt::Debug for CatalogSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogSecrets")
            .field("names", &self.inner.entries.len())
            .finish()
    }
}

/// A secret store bound to one connection (HK-S1).
#[derive(Clone)]
pub struct ConnectionSecrets {
    inner: Arc<Inner>,
    connection: ConnectionId,
}

impl ConnectionSecrets {
    /// The connection this store serves.
    #[must_use]
    pub fn connection(&self) -> &ConnectionId {
        &self.connection
    }

    fn entry(&self, r: &SecretRef) -> Result<&Entry, SecretStoreError> {
        let entry = self
            .inner
            .entries
            .get(r)
            .ok_or(SecretStoreError::NotFound)?;
        if entry.owner == self.connection {
            Ok(entry)
        } else {
            Err(SecretStoreError::Denied)
        }
    }

    fn note(&self, result: &Result<impl Sized, SecretStoreError>) {
        let health = match result {
            Err(SecretStoreError::InsecurePermissions) => SecretHealth::InsecurePermissions,
            _ => SecretHealth::Ok,
        };
        lock(&self.inner.health).insert(self.connection.clone(), health);
    }

    async fn read(&self, r: &SecretRef) -> Result<SecretSet, SecretStoreError> {
        let result = self.read_inner(r).await;
        self.note(&result);
        result
    }

    async fn read_inner(&self, r: &SecretRef) -> Result<SecretSet, SecretStoreError> {
        self.inner.count_read();
        let entry = self.entry(r)?;
        match &entry.locator {
            SecretLocator::Env(name) => self
                .inner
                .env
                .as_ref()
                .ok_or(SecretStoreError::Unsupported)?
                .get_set(name),
            SecretLocator::File(name) => {
                let files = Arc::clone(
                    self.inner
                        .files
                        .as_ref()
                        .ok_or(SecretStoreError::Unsupported)?,
                );
                let name = name.clone();
                blocking(move || files.get_set(&name)).await
            }
        }
    }
}

impl fmt::Debug for ConnectionSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionSecrets")
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl SecretStore for ConnectionSecrets {
    fn get<'a>(&'a self, r: &'a SecretRef) -> BoxFuture<'a, Result<SecretValue, SecretError>> {
        Box::pin(async move {
            let set = self.read(r).await?;
            SecretValue::from_slice(set.current().expose())
        })
    }
}

impl SecretSetStore for ConnectionSecrets {
    fn get_set<'a>(
        &'a self,
        r: &'a SecretRef,
    ) -> BoxFuture<'a, Result<SecretSet, SecretStoreError>> {
        Box::pin(self.read(r))
    }

    fn exists<'a>(&'a self, r: &'a SecretRef) -> BoxFuture<'a, Result<bool, SecretStoreError>> {
        Box::pin(async move {
            // The environment answer is a presence flag; the file answer is the full
            // permission check. Neither returns a value.
            self.inner.count_read();
            let entry = self.entry(r)?;
            let result = match &entry.locator {
                SecretLocator::Env(name) => Ok(self
                    .inner
                    .env
                    .as_ref()
                    .ok_or(SecretStoreError::Unsupported)?
                    .contains(name)),
                SecretLocator::File(name) => {
                    let files = Arc::clone(
                        self.inner
                            .files
                            .as_ref()
                            .ok_or(SecretStoreError::Unsupported)?,
                    );
                    let name = name.clone();
                    blocking(move || files.check(&name)).await
                }
            };
            self.note(&result);
            result
        })
    }
}

/// Runs a blocking read on the runtime's blocking pool, or inline when there is no runtime.
/// A failed worker is `Unavailable`; its panic text is dropped.
async fn blocking<T, F>(f: F) -> Result<T, SecretStoreError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, SecretStoreError> + Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle
            .spawn_blocking(f)
            .await
            .unwrap_or(Err(SecretStoreError::Unavailable)),
        Err(_) => f(),
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
