//! Channel policy for Reyin (finding CH-01).
//!
//! Every channel that reaches another process or another machine is either a
//! local operating-system channel that checks its peer or TLS 1.3 with server
//! verification; plaintext TCP exists only at a literal loopback address and in
//! the recorded printer-side exceptions. This crate is the single home of:
//!
//! - [`EndpointPolicy`]: strict parsing and the plaintext decision for every
//!   URL, address and bind list a caller supplies (CH-2). A refusal is a
//!   [`ChannelError`] with the registry code `E_INSECURE_CHANNEL`.
//! - [`tls`]: the TLS 1.3 client and server builders and the trust-anchor
//!   policy per channel kind (CH-4, CH-5, CH-6).
//! - [`pin`]: the one certificate pin verifier, the only custom verifier in the
//!   workspace (CH-7).
//! - [`destination`]: the address forms (IPv4-mapped unmapping, embedded IPv4 extraction for
//!   deny decisions) and the local-destination classifier of the mobile print paths.
//!
//! A channel registry lists every listener and outbound connection, and a local gate
//! keeps it equal to the source.
//!
//! ```
//! use reyin_channel::EndpointPolicy;
//!
//! // plaintext only at a literal loopback address
//! assert!(EndpointPolicy::check_websocket("ws://127.0.0.1:8484/sync", false).is_ok());
//! assert!(EndpointPolicy::check_websocket("ws://hub.example/sync", false).is_err());
//! assert!(EndpointPolicy::check_websocket("wss://hub.example/sync", false).is_ok());
//! ```
#![forbid(unsafe_code)]

pub mod destination;
pub mod endpoint;
pub mod error;
pub mod pin;
pub mod tls;

pub use endpoint::{Endpoint, EndpointPolicy, Host, Scheme};
pub use error::{ChannelError, ERROR_CODE};
pub use pin::Pin;
pub use tls::{ChannelKind, RootsPolicy, Trust};
