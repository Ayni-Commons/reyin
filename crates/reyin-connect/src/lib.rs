//! Connector to a remote Reyin print relay (reyin-connect.v1).
//!
//! The connector runs next to the printers, opens one outbound WebSocket to a
//! relay, verifies every signed server message against a pinned offline relay
//! root key, applies the intersection of the local and server policy, and
//! executes only the operations both sides allow: print, cancel, status query,
//! probe and, when locally permitted, settings. Local policy always has the
//! last word.
//!
//! This crate implements the connector side only. It does not implement a
//! relay, and it makes no live relay or TLS deployment claim.
//!
//! # Example
//!
//! ```
//! use reyin_connect::policy::{LocalPolicy, ServerPolicy};
//!
//! // The effective permission is the intersection of both policies.
//! let local = LocalPolicy {
//!     exposed: vec!["printer-a".into()],
//!     allow_raw: true,
//!     max_payload_mib: 8,
//!     ..LocalPolicy::default()
//! };
//! let server = ServerPolicy {
//!     exposed: vec!["printer-a".into(), "printer-b".into()],
//!     allow_raw: false,
//!     allow_native: true,
//!     allow_remote_settings: false,
//!     max_payload_mib: 64,
//!     require_confirm_reprint: false,
//! };
//! let effective = local.effective(&server);
//! assert!(effective.allows_printer("printer-a"));
//! assert!(!effective.allows_printer("printer-b"));
//! assert!(!effective.allow_raw);
//! assert_eq!(effective.max_payload_mib, 8);
//! ```
//!
//! Published canonical vectors live in the crate's vectors directory and are
//! checked by the test suite.

pub mod cert;
pub mod clock;
pub mod codec;
pub mod connector;
pub mod enrol;
pub mod keys;
pub mod message;
pub mod offer;
pub mod payload;
pub mod policy;
pub mod session;
pub mod state;
pub mod wire;
