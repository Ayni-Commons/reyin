//! `reyin-hooks`: the base of Reyin's connections to the outside (webhooks and polling).
//!
//! The skeleton, everything that touches a secret, the verification of inbound
//! deliveries ([`verify`], [`dedupe`], [`preset`], [`fetch_limit`]) and the outbound side:
//!
//! * [`types`]: validated ids ([`ConnectionId`], [`Topic`]).
//! * [`redact`]: [`Redacted`], a wrapper that prints `[redacted]`, and [`LoggedUrl`], which
//!   shows a URL as scheme, host and port only.
//! * [`secrets`]: the secret stores. A secret is named by a [`SecretRef`]; a host catalog
//!   maps each name to one locator (`env:NAME` or `file:NAME`) **and to exactly one
//!   connection**, and a store bound to a connection refuses every other name.
//!   [`FileSecrets`] (the preferred store) re-checks directory, file and parent on every
//!   read; [`EnvSecrets`] (the fallback) reads `REYIN_SECRET_<NAME>` once and removes the
//!   variable from the process environment. [`SecretCache`] is the only other place a
//!   [`SecretSet`] lives, and it is wiped on drop and on invalidation.
//!
//! * [`egress`], [`client`] and [`config`]: the egress guard (which addresses and hosts may be
//!   reached), the guarded outbound client (TLS 1.3, no proxy, no pooling, vetted address
//!   pinning) and the egress configuration, whose proxy keys are rejected. The client has no
//!   optional feature; only `test-support` exists, for tests that trust their own roots.
//!
//! * [`inbound`]: the inbound webhook listener, the delivery store trait and its in-memory
//!   reference, and the hand-off to the flow engine. `testkit` (feature
//!   `test-support`) holds the contract suite every delivery store must pass.
//!
//! * [`poll`] and [`flow_glue`]: the polling trigger, the cursor store and its contract suite,
//!   the hint coalescing, and the shaping of events for the flow engine.
//!
//! The OS keychain and age-encrypted files are not built (a later package).
//!
//! # Rules this crate keeps
//!
//! * No secret value, and nothing derived from one, is stored except in a zeroizing buffer
//!   ([`SecretValue`] and the environment copy). None has `Clone`, `Display` or `Serialize`;
//!   `Debug` prints a marker.
//! * Errors are fixed sentences. They carry no value, no name and no file path.
//! * Every failed check fails closed: nothing is read from a file that does not pass.
//! * Secret files are for the owner only (Unix). On other platforms the file store reports
//!   [`SecretStoreError::Unsupported`].
//!
//! # The one `unsafe` call, and the call order it needs
//!
//! Removing a variable from the process environment is `unsafe` since Rust 2024: Rust's own
//! `std::env` calls take a lock, but C code that reads the environment does not. So
//! [`EnvSecrets::load`] and [`ProcessEnv::new`] are `unsafe fn`. A host that uses them must
//! call [`EnvSecrets::load`] first thing in `main`, before the async runtime, a thread pool
//! or a foreign library starts (the daemon start package names this order as an acceptance
//! item). Tests and hosts that can supply their own [`EnvSource`] need no `unsafe`.
//!
//! [`Redacted`] is a log guard, not a secret container: it does not wipe its content. A
//! secret value belongs in a [`SecretValue`].
#![deny(unsafe_code)]
// Tests may unwrap; a panic there is the failure report.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod dedupe;
pub mod fetch_limit;
pub mod flow_glue;
pub mod inbound;
pub mod poll;
pub mod preset;
pub mod redact;
pub mod secrets;
pub mod types;
pub mod verify;

#[cfg(any(test, feature = "test-support"))]
pub mod testkit;

/// Test probes for hosts and contract tests; never used by the code itself.
#[cfg(any(test, feature = "test-support"))]
pub mod probe {
    /// Dummy MACs the inbound listener has computed (a failed authentication costs a fixed
    /// number of MACs, real and dummy together, whichever way it fails).
    #[must_use]
    pub fn dummy_macs() -> u64 {
        crate::inbound::DUMMY_MACS.load(std::sync::atomic::Ordering::Relaxed)
    }
}

// Outbound: the egress guard, its configuration and the guarded client.
pub mod client;
pub mod config;
pub mod egress;

pub use redact::{LoggedUrl, Redacted};
pub use reyin_flow::{SecretError, SecretRef, SecretValue};
pub use secrets::{
    CatalogBuilder, CatalogError, CatalogSecrets, ConnectionSecrets, EnvSecrets, EnvSource,
    FileSecrets, ProcessEnv, SecretCache, SecretHealth, SecretLocator, SecretSet, SecretSetStore,
    SecretStoreError,
};
pub use types::{ConnectionId, IdError, Topic, TriggerName};
