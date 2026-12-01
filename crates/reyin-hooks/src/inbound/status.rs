//! Counters for `hooks.status` (spec section 3.4). No secret, no body, no path token (only its
//! four-character fingerprint, HK-L3).

use std::collections::BTreeMap;
use std::time::SystemTime;

use crate::types::ConnectionId;

/// Why a request was turned away, by class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum RejectClass {
    /// 401: unknown connection, no secret, missing or bad signature, bad timestamp, missing
    /// topic. One class, as on the wire (WH-13); the precise cause is in the local log.
    Auth,
    /// 404: outside the grammar, or a wrong path token.
    NotFound,
    /// 405.
    MethodNotAllowed,
    /// 403: `Origin` present or `Host` not allowed.
    Hygiene,
    /// 415.
    ContentType,
    /// 413.
    BodyTooLarge,
    /// 431 or 400 from the HTTP parser.
    BadRequest,
    /// 408.
    Timeout,
    /// 429.
    RateLimited,
    /// 503 (store failure, full pending set, shutting down). Only before a row exists.
    Unavailable,
}

/// Counters of one connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionStatus {
    /// New deliveries accepted.
    pub accepted: u64,
    /// Duplicates answered 200.
    pub duplicate: u64,
    /// Requests turned away, by class.
    pub rejected: BTreeMap<RejectClass, u64>,
    /// When the last delivery verified.
    pub last_verified: Option<SystemTime>,
    /// The measured clock skew of the last verified delivery that carries a signed timestamp,
    /// in seconds (positive: the sender is behind this machine).
    pub last_skew_secs: Option<i64>,
    /// The fingerprint of the path token of a hint route.
    pub token_fingerprint: Option<String>,
}

/// A snapshot of the listener.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InboundStatus {
    /// One entry per configured connection.
    pub connections: BTreeMap<ConnectionId, ConnectionStatus>,
    /// Requests turned away that matched no configured connection (the name is not kept).
    pub unmatched_rejected: BTreeMap<RejectClass, u64>,
    /// Connections open now.
    pub open_connections: usize,
    /// Connections closed unanswered by the connection limits or the connection rate.
    pub connections_refused: u64,
    /// Connections to a TLS listener that did not complete a TLS 1.3 handshake: plaintext,
    /// garbage, a TLS 1.2 client, a stalled or failed handshake. A steady rise after a
    /// certificate change means senders do not trust the new certificate.
    pub tls_handshake_failures: u64,
}
