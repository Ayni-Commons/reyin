//! The wire between the transport core and a native Bluetooth host, written once.
//!
//! Two Rust hosts speak it: the C ABI (`reyin-ffi`) and the phone app (`reyin-mobile-host`),
//! with Swift and Kotlin on the other side. This module owns the request shapes, the operation
//! and field names, the shared limits and the reading of a host's reply, so the two cannot
//! drift. `host-wire.json` beside this crate pins the same names for the Swift tests.
//!
//! A reply comes from a nearby device through the host and is untrusted. Two readers differ on
//! purpose, and each keeps its own policy:
//!
//! - [`strict`] reads bytes and refuses a reply with any fault (the C ABI);
//! - [`lenient`] reads a parsed value and skips a faulty advert while the rest are shown (the
//!   phone app).
//!
//! The module holds no state: every function is pure.

pub mod lenient;
pub mod strict;

use serde::Serialize;
use uuid::Uuid;

/// The most peripherals, services, characteristics or filter UUIDs in one reply or request.
pub const MAX_ITEMS: usize = 256;
/// The longest scan a host is asked for, in milliseconds.
pub const MAX_SCAN_MS: u64 = 30_000;

/// A host reply that is not acceptable. It carries no detail: nothing a host says is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid;

/// The operation names of a request (`op`).
pub mod op {
    /// Look for peripherals.
    pub const SCAN: &str = "scan";
    /// Open a connection.
    pub const CONNECT: &str = "connect";
    /// Read the service table.
    pub const DISCOVER: &str = "discover";
    /// Turn notifications on.
    pub const SUBSCRIBE: &str = "subscribe";
    /// Turn notifications off.
    pub const UNSUBSCRIBE: &str = "unsubscribe";
    /// Negotiate the ATT MTU.
    pub const MTU: &str = "mtu";
    /// Write one chunk.
    pub const WRITE: &str = "write";
    /// Read one characteristic.
    pub const READ: &str = "read";
    /// Ask for a fast link.
    pub const HIGH_PRIORITY: &str = "high_priority";
    /// Close a connection.
    pub const DISCONNECT: &str = "disconnect";
    /// Stop an earlier request.
    pub const CANCEL: &str = "cancel";
}

/// The text of a UUID on the wire: hyphenated, lowercase.
fn text(uuid: Uuid) -> String {
    uuid.hyphenated().to_string()
}

#[derive(Serialize)]
struct Scan {
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<u64>,
    services: Vec<String>,
    timeout_ms: u64,
}

/// A scan request. `request_id` is for hosts that correlate by it; `None` leaves it out.
#[must_use]
pub fn scan(request_id: Option<u64>, services: &[Uuid], timeout_ms: u64) -> impl Serialize {
    Scan {
        op: op::SCAN,
        request_id,
        services: services.iter().copied().map(text).collect(),
        timeout_ms,
    }
}

#[derive(Serialize)]
struct Connect<'a> {
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<u64>,
    device_id: &'a str,
    connection: u64,
}

/// A request to open `connection` to the device `device_id`.
#[must_use]
pub fn connect(request_id: Option<u64>, device_id: &str, connection: u64) -> impl Serialize {
    Connect {
        op: op::CONNECT,
        request_id,
        device_id,
        connection,
    }
}

#[derive(Serialize)]
struct OnConnection {
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<u64>,
    connection: u64,
}

/// A request that names only its connection: [`op::DISCOVER`], [`op::HIGH_PRIORITY`] or
/// [`op::DISCONNECT`].
#[must_use]
pub fn on_connection(op: &'static str, request_id: Option<u64>, connection: u64) -> impl Serialize {
    OnConnection {
        op,
        request_id,
        connection,
    }
}

#[derive(Serialize)]
struct OnCharacteristic {
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<u64>,
    connection: u64,
    characteristic: String,
}

/// A request that names a characteristic: [`op::SUBSCRIBE`], [`op::UNSUBSCRIBE`] or [`op::READ`].
#[must_use]
pub fn on_characteristic(
    op: &'static str,
    request_id: Option<u64>,
    connection: u64,
    characteristic: Uuid,
) -> impl Serialize {
    OnCharacteristic {
        op,
        request_id,
        connection,
        characteristic: text(characteristic),
    }
}

#[derive(Serialize)]
struct Mtu {
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<u64>,
    connection: u64,
    target: u16,
}

/// A request for the MTU `target`.
#[must_use]
pub fn mtu(request_id: Option<u64>, connection: u64, target: u16) -> impl Serialize {
    Mtu {
        op: op::MTU,
        request_id,
        connection,
        target,
    }
}

#[derive(Serialize)]
struct Write<'a> {
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<u64>,
    connection: u64,
    characteristic: String,
    data: &'a [u8],
    with_response: bool,
}

/// A request to write `data` (an integer array on the wire).
#[must_use]
pub fn write<'a>(
    request_id: Option<u64>,
    connection: u64,
    characteristic: Uuid,
    data: &'a [u8],
    with_response: bool,
) -> impl Serialize + 'a {
    Write {
        op: op::WRITE,
        request_id,
        connection,
        characteristic: text(characteristic),
        data,
        with_response,
    }
}

#[derive(Serialize)]
struct Cancel {
    op: &'static str,
    request_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    connection: Option<u64>,
}

/// A request to stop the request `original`, on `connection` when it has one.
#[must_use]
pub fn cancel(original: u64, connection: Option<u64>) -> impl Serialize {
    Cancel {
        op: op::CANCEL,
        request_id: original,
        connection,
    }
}

#[cfg(test)]
mod tests;
