//! Rust glue for the Reyin Dart package.
//!
//! The Dart package is a Flutter plugin: Dart calls a curated JSON C ABI exposed by
//! this crate and native host backends (Kotlin/Swift) implement the platform pieces
//! Rust cannot do alone (Android USB file descriptors, BLE, Classic SPP, NSD, Apple
//! registrar). The public editor surface lives in the Dart package.
//!
//! Rules:
//! * opaque manager tokens only, never pointers, in the Dart-facing ABI;
//! * JSON at the boundary and no unbounded materialization (64 MiB input cap,
//!   96 MiB output cap, bounded queues and timeouts);
//! * panics never cross the boundary;
//! * every exported function documents its pointer contract.
#![deny(unsafe_code)]

#[allow(unsafe_code)]
mod api;
mod bridge;
mod dispatch;
mod error;
mod host;
mod keystore;
mod syncapi;
mod wire;

pub use api::*;
pub use bridge::{
    CALLBACK_EVENT, CALLBACK_HOST_CANCEL, CALLBACK_HOST_REQUEST, CALLBACK_KEYSTORE_REQUEST,
    CALLBACK_NSD_REQUEST, CALLBACK_RESULT,
};

/// ABI major version.
pub const ABI_MAJOR: u32 = 1;
/// ABI minor version.
pub const ABI_MINOR: u32 = 0;

/// The packed ABI version returned to Dart.
pub const fn abi_version() -> u32 {
    (ABI_MAJOR << 16) | ABI_MINOR
}

/// Standard base64 encoding (the same encoding the ABI uses for byte payloads).
///
/// Exposed so host integration tests can build wire arguments without a second
/// base64 implementation.
pub fn base64_public(bytes: &[u8]) -> String {
    wire::b64_encode(bytes)
}
