//! Secret stores: a set of one or two values, the environment and file backends, the
//! connection-owned catalog and the zeroizing cache.

mod cache;
mod catalog;
mod env;
mod error;
mod file;
mod set;

pub use cache::SecretCache;
pub use catalog::{
    CatalogBuilder, CatalogError, CatalogSecrets, ConnectionSecrets, SecretHealth, SecretLocator,
};
pub use env::{EnvSecrets, EnvSource, ProcessEnv};
pub use error::SecretStoreError;
pub use file::FileSecrets;
pub use set::SecretSet;

use reyin_flow::{BoxFuture, SecretRef, SecretStore};

/// A [`SecretStore`] that can also give the rotation pair of a secret (HK-S7). The inbound
/// listener and the outbound client receive `dyn SecretSetStore`; the flow engine receives
/// `dyn SecretStore`.
pub trait SecretSetStore: SecretStore {
    /// Reads the one or two values of a secret, current first. Hooks keeps the finer error
    /// ([`SecretStoreError`]) so a health report can tell `InsecurePermissions` apart.
    fn get_set<'a>(
        &'a self,
        r: &'a SecretRef,
    ) -> BoxFuture<'a, Result<SecretSet, SecretStoreError>>;

    /// Whether the secret exists and is readable under the store's policy. Never returns a
    /// value (for health checks).
    fn exists<'a>(&'a self, r: &'a SecretRef) -> BoxFuture<'a, Result<bool, SecretStoreError>>;

    /// The store work a read of a secret costs, done for a name nobody owns, so that a
    /// request for a known connection and one for an unknown name do the same file work
    /// (WH-13: no timing oracle on connection names). It reads and drops what it reads and
    /// reports nothing. The default does nothing (a store with no file behind it).
    fn decoy_read<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}
