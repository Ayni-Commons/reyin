//! IPP Everywhere-style print server for Reyin (full conformance is not claimed yet).
//!
//! # Channel exposure (class L-TCP)
//!
//! The listener is plaintext TCP on a loopback address by default (port 8631). A
//! loopback port has no peer identity: any local user or process can connect, so on a
//! multi-user host another user can read job data in transit or talk to the listener.
//! Authentication stays in the protocol (local-only administration checks the peer
//! address; HTTP Basic authentication requires TLS). A non-loopback bind is refused for
//! local-only administration, and every bind address goes through the shared listener
//! check (`reyin_channel::EndpointPolicy::check_bind`): a listener that is not on a
//! loopback address needs TLS 1.3 and serves TLS only, closing a plaintext connection
//! without a reply. TLS is 1.3 only.
//!
//! # Example
//!
//! ```
//! let config = reyin_ipp::server::IppConfig::default();
//! assert_eq!(config.max_document_bytes, 64 * 1024 * 1024);
//! ```
#![forbid(unsafe_code)]

pub mod attributes;
pub mod auth;
pub mod codec;
pub mod dnssd;
pub mod http;
pub mod jobs;
pub mod server;
pub mod service;
pub mod subscriptions;
pub mod tls;
pub mod upload;
