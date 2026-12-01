//! The inbound webhook listener (HK-I1 to HK-I14, WH-10 to WH-14, WH-18).
//!
//! `POST /hooks/{connection}` and `GET /healthz`, nothing else, on port 8633 of the loopback
//! interface by default. The pipeline is in [`service`](self) order of webhook-delivery
//! section 1; the contract is:
//!
//! * **Uniform 401 (WH-13).** After the path matches, every authentication failure (unknown
//!   connection, no secret set, missing or bad signature, bad timestamp, missing topic, a
//!   hint route reached without its token) is answered by one function: same status, same
//!   headers, empty body. The precise cause goes to the local log only. The reply has no
//!   `Date` header, so the bytes are equal over time as well.
//! * **2xx only when durable (HK-I7).** The reply is sent after
//!   [`DeliveryStore::accept`] wrote the dedupe key and the `pending` row in one step. A store
//!   failure or a full pending set before the row exists is 503 with `Retry-After`; nothing
//!   answers 503 after a 2xx. An engine `Busy` keeps the row `pending` and the
//!   [`HandOff`] tries again; `Busy` is never a status.
//! * **The reply carries the delivery id and nothing else (WH-12).** A duplicate gets the same
//!   200 with the first delivery's id.
//! * **Hints (WH-18).** A route without a verifiable signature lives at
//!   `/hooks/{connection}/{token}`; the body is discarded after the size check (only its
//!   digest is stored), the reply does not depend on it, and the token is a filter that never
//!   keys dedupe. A wrong token, or a token on a path with no hint route, is the same 404.
//!   A hint route reached without a token is answered like an unknown connection (401), so a
//!   bare path cannot list hint connections.
//! * **TLS (HK-I14, CH-11).** A non-loopback TCP address needs `allow_non_loopback`, a
//!   certificate chain and a user-only key file, built by the shared TLS 1.3 builder; a
//!   plaintext connection on a TLS listener is closed without a reply. Any failure is
//!   [`InboundError::UnsafeBind`] before a socket exists.
//! * **Hostile input.** One request per connection (`Connection: close`), so no second request
//!   can be smuggled behind the first; header block and header count capped by the HTTP
//!   parser; the body is capped before it is buffered, with or without `Content-Length`;
//!   the first byte, the header block and the whole request have deadlines; connection,
//!   per-source and per-route limits; an authentication-failure penalty per source. No log
//!   line, status field or error holds a secret, a body or a path token.
//!
//! The SQLite store is a later package; [`MemoryStore`] is the reference, and
//! `reyin_hooks::testkit` holds the contract suite every store must pass.

mod config;
mod handoff;
mod limits;
mod listener;
mod service;
mod status;
mod store;
mod tls;

pub use config::{
    DEFAULT_PORT, DEFAULT_TOPIC, ENV_LISTEN, Exposure, GENERIC_TOPIC_HEADER, InboundConfig,
    InboundError, InboundLimits, Listen, MAX_BODY_CEILING, MAX_BODY_RETENTION, MAX_SWEEP_INTERVAL,
    MAX_TOKEN_CHARS, MIN_TOKEN_CHARS, PathToken, Retention, RouteAuth, RouteConfig, TlsPaths,
};
pub use handoff::{
    BACKOFF_CAP, BACKOFF_START, HandOff, HandOffReport, REFEED_GRACE, RefeedGate, sweep,
    sweep_gated,
};
pub use listener::{DRAIN_DEADLINE, InboundListener, serve};
#[cfg(any(test, feature = "test-support"))]
pub(crate) use service::DUMMY_MACS;
pub use status::{ConnectionStatus, InboundStatus, RejectClass};
pub use store::{
    AcceptContext, Accepted, DeliveryFilter, DeliveryKind, DeliveryState, DeliveryStore,
    DeliverySummary, DropReason, InboundDelivery, MAX_KEY_BYTES, MAX_LIST_ROWS, MAX_ROW_HEADERS,
    MemoryStorage, MemoryStore, Purged, StoreError, StoredDelivery,
};
