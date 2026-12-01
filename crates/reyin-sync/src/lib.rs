//! End-to-end encrypted sync client and hub for Reyin.
//!
//! The wire protocol, cryptography and storage are specified in
//! `docs/standards/automerge-sync.md`.
//!
//! ```
//! use reyin_sync::codec::Frame;
//! use reyin_sync::crypto::WorkspaceKey;
//! use reyin_sync::ids::DeviceId;
//!
//! let workspace = WorkspaceKey::random();
//! let device = DeviceId::random();
//! let frame = Frame::Pull { since: 0 };
//! let bytes = frame.encode().expect("encode");
//! let decoded = Frame::decode(&bytes).expect("decode");
//! assert_eq!(frame, decoded);
//! # let _ = (&workspace, &device);
//! ```
#![forbid(unsafe_code)]

pub mod audit;
pub mod client;
pub mod codec;
pub mod crypto;
pub mod error;
pub mod hub;
pub mod ids;
pub mod items;
pub mod jwks;
pub mod pairing;
#[cfg(feature = "hub-postgres")]
pub mod postgres_store;
pub mod store;
pub mod tenant;
pub mod tickets;
pub mod transport;

pub use error::SyncError;
