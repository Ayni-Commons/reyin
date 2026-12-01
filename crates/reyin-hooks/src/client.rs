//! The guarded outbound client (HK-E1 to HK-E28).
//!
//! One [`GuardedClient`] is the only way automation traffic leaves the machine. Each
//! [`GuardedClient::send`] call is one attempt (plus at most one transparent retry when the TCP
//! connection could not be made, HK-E13) and works like this:
//!
//! 1. the request was validated when it was built ([`Request`]) and is validated again, with the
//!    connection's own credential header name, at the start of `send`;
//! 2. the URL goes through [`crate::egress::check_url`] and the connection's allow list;
//! 3. the name is resolved **once**, every answer is vetted ([`crate::egress::vet`]) and the
//!    client connects to a vetted address by socket address (no second lookup, HK-E5);
//! 4. TLS 1.3 starts on that connection with the host **name** as server name, against the
//!    bundled public roots, from the one shared builder in `reyin-channel` (HK-E23, HK-E27);
//! 5. one HTTP/1.1 exchange runs with `Connection: close`: nothing is pooled, so the next call
//!    resolves and vets again (HK-E26);
//! 6. the response is read under a size cap and the timeouts, and classified.
//!
//! The client never reads `HTTP_PROXY` and its relatives, the operating-system proxy settings,
//! `SSL_CERT_FILE`, `SSL_CERT_DIR` or `SSLKEYLOGFILE`: it uses no library that does. There is no
//! option to turn verification off, to add a root or to set a proxy.
//!
//! Errors are fixed sentences: no URL, host, address, header value or credential appears in
//! them, and [`Request`] prints scheme, host and port only.
//!
//! Limits of memory hygiene: a credential is read from the connection's secret store for each
//! request and copied into the request head, where it lives in ordinary (unwiped) memory until
//! the request is dropped.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
pub use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use ipnet::IpNet;
use reyin_channel::tls::{self, Trust};
use reyin_channel::{Endpoint, Host};
use reyin_flow::{Clock, IdemKey, SecretRef};
use reyin_model::{Error as ModelError, ErrorCode};
use rustls::ClientConfig;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use url::Url;

pub mod executor;
pub mod notify;

use crate::config::ConfigError;
use crate::egress::{
    AllowEntry, CheckedUrl, PolicyViolation, ResolveError, Resolver, SystemResolver,
    VettingResolver, allows_local_exceptions, check_destination, check_url, percent_encode,
    validate_local_exception,
};
use crate::secrets::{SecretSetStore, SecretStoreError};
use crate::types::ConnectionId;

/// Connection pooling is off: no idle connection is kept for any host (HK-E26).
pub const POOL_MAX_IDLE_PER_HOST: usize = 0;

/// The most request headers (HK-E17).
pub const MAX_REQUEST_HEADERS: usize = 32;

/// The longest `Retry-After` the client reports (HK-E13).
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);

/// The most bytes of response head the client reads.
const MAX_HEAD_BYTES: usize = 64 * 1024;

/// Response headers that are handed to the caller (everything else is dropped; never cookies).
const KEPT_RESPONSE_HEADERS: &[&str] = &[
    "content-type",
    "retry-after",
    "link",
    "etag",
    "date",
    "x-request-id",
    "x-ratelimit-remaining",
    "x-ratelimit-reset",
];

/// Request headers the caller can never set (HK-E17); `Proxy-*` is checked by prefix.
const RESERVED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
    "te",
    "keep-alive",
    "trailer",
];

/// Credential headers a step can never set (HK-E17).
const CREDENTIAL_HEADERS: &[&str] = &["authorization", "proxy-authorization", "cookie"];

const DEFAULT_ACCEPT: &[&str] = &[
    "application/json",
    "application/problem+json",
    "text/plain",
    "text/csv",
];

// ---- errors ------------------------------------------------------------------------------------

/// The kind of network failure (no address, no host, no OS text).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum NetKind {
    /// The name did not resolve.
    #[error("name resolution failed")]
    Dns,
    /// No TCP connection could be made.
    #[error("connection failed")]
    Connect,
    /// The connection broke while the exchange was running.
    #[error("connection error")]
    Io,
    /// The peer did not speak HTTP/1.1 as expected.
    #[error("protocol error")]
    Protocol,
    /// The local per-host rate limit is used up.
    #[error("local rate limit reached")]
    RateLimited,
}

/// A parsed `application/problem+json` body (HK-E15); every string is cut at 512 characters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Problem {
    /// `type`.
    pub type_: Option<String>,
    /// `title`.
    pub title: Option<String>,
    /// `status`.
    pub status: Option<u16>,
    /// `detail`.
    pub detail: Option<String>,
    /// `instance`.
    pub instance: Option<String>,
}

/// Why a call failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HttpError {
    /// The egress policy refused the request or the response.
    #[error("egress policy: {0}")]
    Policy(PolicyViolation),
    /// A network failure.
    #[error("network: {0}")]
    Network(NetKind),
    /// The call ran out of time.
    #[error("request timed out")]
    Timeout,
    /// The response body is over the cap.
    #[error("response too large")]
    ResponseTooLarge,
    /// The server answered with a failing status (see [`Response::error_for_status`]).
    #[error("upstream answered with status {status}")]
    Upstream {
        /// The status code.
        status: u16,
        /// The parsed problem body, when there was one.
        problem: Option<Problem>,
        /// The server's `Retry-After`, capped.
        retry_after: Option<Duration>,
    },
    /// The TLS handshake or the certificate check failed (never retried on another version).
    #[error("TLS handshake or certificate check failed")]
    Tls,
    /// The request or the client could not be built.
    #[error("request not built: {0}")]
    Build(&'static str),
}

impl HttpError {
    /// Whether a later attempt may succeed (HK-E13 classification). The engine decides.
    #[must_use]
    pub fn retryable(&self) -> bool {
        match self {
            Self::Network(kind) => !matches!(kind, NetKind::Protocol),
            Self::Timeout => true,
            Self::Upstream { status, .. } => is_retryable_status(*status),
            _ => false,
        }
    }

    /// The server's `Retry-After`, when the error carries one.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Upstream { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// The registry code the error maps to.
    #[must_use]
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Policy(_) => ErrorCode::EEgressDenied,
            Self::Network(_) | Self::Timeout | Self::Tls => ErrorCode::EUpstreamUnavailable,
            Self::Upstream { status, .. } if is_retryable_status(*status) => {
                ErrorCode::EUpstreamUnavailable
            }
            Self::Upstream { .. } | Self::ResponseTooLarge => ErrorCode::EUpstreamRejected,
            Self::Build(_) => ErrorCode::EHookConfig,
        }
    }

    /// Convert into the shared model error.
    #[must_use]
    pub fn into_model(self) -> ModelError {
        if self.retryable() {
            ModelError::retryable(self.code(), self.to_string())
        } else {
            ModelError::new(self.code(), self.to_string())
        }
    }
}

impl From<ConfigError> for HttpError {
    fn from(_: ConfigError) -> Self {
        Self::Build("invalid egress policy")
    }
}

const fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504)
}

// ---- policy ------------------------------------------------------------------------------------

/// Whether redirects are followed (HK-E8, HK-E22).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectPolicy {
    /// A redirect is refused with [`PolicyViolation::RedirectNotAllowed`] (the default).
    Off,
    /// Follow up to `max_hops` (1 to 3) hops; each hop is a new, fully checked request.
    Follow {
        /// The most hops.
        max_hops: u8,
    },
}

impl RedirectPolicy {
    /// The most hops a connection may allow.
    pub const MAX_HOPS: u8 = 3;
}

/// How the connection's credential is attached (HK-E19). The secret is named by a
/// [`SecretRef`] that the connection's own store must own.
#[derive(Clone, Debug)]
pub enum AuthSlot {
    /// A header: `name: <prefix><secret>` (for example `Authorization: Bearer <secret>`).
    Header {
        /// The header name.
        name: HeaderName,
        /// Text in front of the secret.
        prefix: String,
        /// The secret.
        secret: SecretRef,
    },
    /// HTTP Basic with a fixed user name and the secret as password.
    Basic {
        /// The user name.
        user: String,
        /// The secret.
        secret: SecretRef,
    },
    /// A query parameter (a discouraged fallback for services that need it).
    Query {
        /// The parameter name.
        name: String,
        /// The secret.
        secret: SecretRef,
    },
}

impl AuthSlot {
    fn validate(&self) -> Result<(), ConfigError> {
        match self {
            Self::Header { name, .. } => {
                let n = name.as_str();
                if RESERVED_HEADERS.contains(&n)
                    || n.starts_with("proxy-")
                    || n == "cookie"
                    || n == IDEMPOTENCY_HEADER
                {
                    return Err(ConfigError::Invalid("credential header name"));
                }
                Ok(())
            }
            Self::Basic { user, .. } => {
                if user.is_empty() || user.len() > 128 || user.contains(':') || !user.is_ascii() {
                    return Err(ConfigError::Invalid("credential user"));
                }
                Ok(())
            }
            Self::Query { name, .. } => {
                if name.is_empty() || name.len() > 64 {
                    return Err(ConfigError::Invalid("credential parameter"));
                }
                Ok(())
            }
        }
    }

    fn header_name(&self) -> Option<&HeaderName> {
        match self {
            Self::Header { name, .. } => Some(name),
            Self::Basic { .. } => Some(&http::header::AUTHORIZATION),
            Self::Query { .. } => None,
        }
    }

    fn secret(&self) -> &SecretRef {
        match self {
            Self::Header { secret, .. }
            | Self::Basic { secret, .. }
            | Self::Query { secret, .. } => secret,
        }
    }
}

/// The egress rules of one connection. Built by the host from its configuration and the
/// preset; a preset cannot add local exceptions (HK-E7).
#[derive(Clone)]
pub struct ConnectionEgress {
    /// The connection.
    pub id: ConnectionId,
    /// Hosts and addresses this connection may reach.
    pub allow: Vec<AllowEntry>,
    /// Private destinations this connection may reach by explicit address (HK-E7). Never used
    /// for a redirect hop.
    pub local_exceptions: Vec<IpNet>,
    /// Redirect handling.
    pub redirects: RedirectPolicy,
    /// The credential slot and the store that owns its secret.
    pub auth: Option<(AuthSlot, Arc<dyn SecretSetStore>)>,
}

impl fmt::Debug for ConnectionEgress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionEgress")
            .field("id", &self.id)
            .field("allow", &self.allow.len())
            .field("local_exceptions", &self.local_exceptions.len())
            .field("redirects", &self.redirects)
            .field("auth", &self.auth.is_some())
            .finish()
    }
}

impl ConnectionEgress {
    /// A connection with an empty allow list (everything denied) and redirects off.
    #[must_use]
    pub fn new(id: ConnectionId) -> Self {
        Self {
            id,
            allow: Vec::new(),
            local_exceptions: Vec::new(),
            redirects: RedirectPolicy::Off,
            auth: None,
        }
    }

    /// Check the local exceptions (width, never global space) and the credential slot (its
    /// header must not be a reserved, framing, cookie or proxy header).
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`].
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.local_exceptions.len() > 64 || self.allow.len() > 256 {
            return Err(ConfigError::Invalid("too many entries"));
        }
        self.local_exceptions
            .iter()
            .try_for_each(validate_local_exception)?;
        if let Some((slot, _)) = &self.auth {
            slot.validate()?;
        }
        Ok(())
    }

    /// Attach the credential slot with the connection's own (bound) secret store.
    #[must_use]
    pub fn with_auth(mut self, slot: AuthSlot, store: Arc<dyn SecretSetStore>) -> Self {
        self.auth = Some((slot, store));
        self
    }
}

/// Timeouts and caps (HK-E9, HK-E10, HK-E16).
#[derive(Clone, Debug, PartialEq)]
pub struct EgressLimits {
    /// TCP connect and TLS handshake, 5 s.
    pub connect_timeout: Duration,
    /// The whole call, 30 s.
    pub total_timeout: Duration,
    /// Waiting for the next bytes of the response, 15 s.
    pub idle_timeout: Duration,
    /// The largest per-request timeout, 120 s.
    pub max_total_timeout: Duration,
    /// Response body cap, 1 MiB.
    pub response_cap: usize,
    /// Request body cap, 1 MiB.
    pub request_cap: usize,
    /// Per-host token refill per second, 5.
    pub host_rate: f64,
    /// Per-host burst, 10.
    pub host_burst: u32,
    /// Calls in flight at once, 16.
    pub max_inflight: usize,
}

impl Default for EgressLimits {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(5),
            total_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(15),
            max_total_timeout: Duration::from_secs(120),
            response_cap: 1 << 20,
            request_cap: 1 << 20,
            host_rate: 5.0,
            host_burst: 10,
            max_inflight: 16,
        }
    }
}

/// The egress policy. It has no proxy member (HK-E11).
#[derive(Clone, Debug, Default)]
pub struct EgressPolicy {
    /// Hosts every connection may reach (names only).
    pub global_allow: Vec<AllowEntry>,
    /// One entry per connection.
    pub connections: Vec<ConnectionEgress>,
    /// Timeouts and caps.
    pub limits: EgressLimits,
}

impl EgressPolicy {
    /// Check the policy for duplicate connections and out-of-range limits.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`].
    pub fn validate(&self) -> Result<(), ConfigError> {
        let l = &self.limits;
        let mut ids = std::collections::HashSet::new();
        if !self.connections.iter().all(|c| ids.insert(c.id.as_str())) {
            return Err(ConfigError::Invalid("duplicate connection"));
        }
        if self.global_allow.len() > 256 || self.connections.len() > 256 {
            return Err(ConfigError::Invalid("too many entries"));
        }
        for conn in &self.connections {
            conn.validate()?;
        }
        let timeouts_ok = [l.connect_timeout, l.total_timeout, l.idle_timeout]
            .iter()
            .all(|d| !d.is_zero())
            && l.max_total_timeout >= l.total_timeout
            && l.max_total_timeout <= Duration::from_secs(120);
        let caps_ok =
            (1..=(16 << 20)).contains(&l.response_cap) && (1..=(16 << 20)).contains(&l.request_cap);
        let rate_ok = l.host_rate.is_finite()
            && l.host_rate > 0.0
            && l.host_burst >= 1
            && (1..=1024).contains(&l.max_inflight);
        if timeouts_ok && caps_ok && rate_ok {
            Ok(())
        } else {
            Err(ConfigError::Invalid("limits"))
        }
    }
}

// ---- request and response ----------------------------------------------------------------------

/// An idempotency key (HK-E14): 1 to 255 visible ASCII characters.
#[derive(Clone, PartialEq, Eq)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// Parse a key.
    ///
    /// # Errors
    ///
    /// [`HttpError::Build`] outside the grammar.
    pub fn parse(text: &str) -> Result<Self, HttpError> {
        if (1..=255).contains(&text.len()) && text.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
            Ok(Self(text.to_owned()))
        } else {
            Err(HttpError::Build("idempotency key"))
        }
    }

    /// Forward the flow engine's key unchanged (stable across retries and restarts).
    ///
    /// # Errors
    ///
    /// [`HttpError::Build`] if the key is outside the grammar.
    pub fn from_idem(key: &IdemKey) -> Result<Self, HttpError> {
        Self::parse(key.as_str())
    }

    /// The key text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for IdempotencyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("IdempotencyKey(..)")
    }
}

/// A request. Build the URL with [`crate::egress::UrlBuilder`] (HK-E18).
#[derive(Clone)]
pub struct Request {
    method: Method,
    url: CheckedUrl,
    headers: Vec<(HeaderName, HeaderValue)>,
    body: Option<Bytes>,
    timeout: Option<Duration>,
    idempotency_key: Option<IdempotencyKey>,
    accept: Vec<String>,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Method, scheme, host and port; header names only; no values, no path, no body.
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("url", &self.url)
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("body_bytes", &self.body.as_ref().map(Bytes::len))
            .finish_non_exhaustive()
    }
}

impl Request {
    /// A request with no headers and no body. `GET`, `HEAD`, `POST`, `PUT`, `PATCH` and
    /// `DELETE` only.
    ///
    /// # Errors
    ///
    /// [`HttpError::Build`] for any other method.
    pub fn new(method: Method, url: CheckedUrl) -> Result<Self, HttpError> {
        if !matches!(
            method,
            Method::GET
                | Method::HEAD
                | Method::POST
                | Method::PUT
                | Method::PATCH
                | Method::DELETE
        ) {
            return Err(HttpError::Build("method"));
        }
        Ok(Self {
            method,
            url,
            headers: Vec::new(),
            body: None,
            timeout: None,
            idempotency_key: None,
            accept: DEFAULT_ACCEPT.iter().map(|s| (*s).to_owned()).collect(),
        })
    }

    /// Add a header (HK-E17): reserved headers, `Proxy-*` and credential headers are refused,
    /// names and values must be valid HTTP tokens and visible ASCII, at most 32 headers.
    ///
    /// # Errors
    ///
    /// [`HttpError::Policy`] with [`PolicyViolation::ReservedHeader`], or [`HttpError::Build`].
    pub fn header(mut self, name: &str, value: &str) -> Result<Self, HttpError> {
        let name =
            HeaderName::from_bytes(name.as_bytes()).map_err(|_| HttpError::Build("header name"))?;
        let lowered = name.as_str();
        if RESERVED_HEADERS.contains(&lowered)
            || lowered.starts_with("proxy-")
            || CREDENTIAL_HEADERS.contains(&lowered)
        {
            return Err(HttpError::Policy(PolicyViolation::ReservedHeader));
        }
        if !value.is_ascii() {
            return Err(HttpError::Build("header value"));
        }
        let value = HeaderValue::from_str(value).map_err(|_| HttpError::Build("header value"))?;
        if self.headers.len() >= MAX_REQUEST_HEADERS {
            return Err(HttpError::Build("too many headers"));
        }
        self.headers.push((name, value));
        Ok(self)
    }

    /// Set the body (at most the request cap, checked again by the client).
    ///
    /// # Errors
    ///
    /// [`HttpError::Build`] for `GET` and `HEAD`.
    pub fn body(mut self, body: Bytes) -> Result<Self, HttpError> {
        if matches!(self.method, Method::GET | Method::HEAD) {
            return Err(HttpError::Build("body on GET or HEAD"));
        }
        self.body = Some(body);
        Ok(self)
    }

    /// Set the idempotency key, sent unchanged on every attempt.
    #[must_use]
    pub fn idempotency_key(mut self, key: IdempotencyKey) -> Self {
        self.idempotency_key = Some(key);
        self
    }

    /// Override the total timeout (capped at 120 s).
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Replace the response content types that are accepted (media types, lowercase).
    #[must_use]
    pub fn accept_content_types(mut self, types: &[&str]) -> Self {
        self.accept = types.iter().map(|t| t.to_ascii_lowercase()).collect();
        self
    }
}

/// A response that passed the content-type and size rules.
#[derive(Clone, Debug)]
pub struct Response {
    /// The status.
    pub status: StatusCode,
    /// An allow-listed subset of the headers.
    pub headers: HeaderMap,
    /// The body (at most the cap; empty when the type was not accepted on a failing status).
    pub body: Bytes,
    /// Transport tries inside this call: 1 or 2.
    pub attempts: u8,
    /// Whether the status is one the engine may retry (408, 425, 429, 500, 502, 503, 504).
    pub retryable: bool,
    /// `Retry-After`, capped at 120 s.
    pub retry_after: Option<Duration>,
    /// The parsed `application/problem+json` body of a failing status.
    pub problem: Option<Problem>,
}

impl Response {
    /// Turn a failing status (anything outside 2xx) into [`HttpError::Upstream`].
    ///
    /// # Errors
    ///
    /// [`HttpError::Upstream`].
    pub fn error_for_status(self) -> Result<Self, HttpError> {
        if self.status.is_success() {
            Ok(self)
        } else {
            Err(HttpError::Upstream {
                status: self.status.as_u16(),
                problem: self.problem,
                retry_after: self.retry_after,
            })
        }
    }
}

// ---- the client --------------------------------------------------------------------------------

struct Bucket {
    tokens: f64,
    last: Duration,
}

struct Inner {
    global_allow: Vec<AllowEntry>,
    connections: HashMap<String, ConnectionEgress>,
    limits: EgressLimits,
    clock: Arc<dyn Clock>,
    resolver: VettingResolver,
    tls: Arc<ClientConfig>,
    inflight: Semaphore,
    buckets: Mutex<HashMap<String, Bucket>>,
    /// Local exceptions that apply to redirect hops. Always empty (HK-E7: never through a
    /// redirect); only the unit tests fill it, so they can follow a hop to a local server.
    hop_exceptions: Mutex<Vec<IpNet>>,
}

/// The guarded outbound client. Cheap to clone.
#[derive(Clone)]
pub struct GuardedClient {
    inner: Arc<Inner>,
}

impl fmt::Debug for GuardedClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GuardedClient")
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl GuardedClient {
    /// A client with the system resolver and the bundled public roots.
    ///
    /// # Errors
    ///
    /// [`HttpError::Build`] for an invalid policy, [`HttpError::Tls`] if TLS cannot be set up.
    pub fn new(policy: EgressPolicy, clock: Arc<dyn Clock>) -> Result<Self, HttpError> {
        Self::build(policy, clock, Arc::new(SystemResolver), Trust::PublicRoots)
    }

    /// A client with its own resolver (a stub in tests, a host resolver). The answers are
    /// vetted exactly as the system resolver's are.
    ///
    /// # Errors
    ///
    /// As [`GuardedClient::new`].
    pub fn with_resolver(
        policy: EgressPolicy,
        clock: Arc<dyn Clock>,
        resolver: Arc<dyn Resolver>,
    ) -> Result<Self, HttpError> {
        Self::build(policy, clock, resolver, Trust::PublicRoots)
    }

    /// Like [`GuardedClient::with_resolver`] but trusting exactly the roots given in code.
    /// Compiled only for tests and the `test-support` feature; never reachable from a
    /// configuration or an environment variable.
    ///
    /// # Errors
    ///
    /// As [`GuardedClient::new`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_test_roots(
        policy: EgressPolicy,
        clock: Arc<dyn Clock>,
        resolver: Arc<dyn Resolver>,
        roots: Vec<rustls::pki_types::CertificateDer<'static>>,
    ) -> Result<Self, HttpError> {
        Self::build(policy, clock, resolver, Trust::Roots(roots))
    }

    fn build(
        policy: EgressPolicy,
        clock: Arc<dyn Clock>,
        resolver: Arc<dyn Resolver>,
        trust: Trust,
    ) -> Result<Self, HttpError> {
        policy.validate()?;
        let tls = tls::client_config(trust).map_err(|_| HttpError::Tls)?;
        let connections = policy
            .connections
            .into_iter()
            .map(|c| (c.id.as_str().to_owned(), c))
            .collect();
        Ok(Self {
            inner: Arc::new(Inner {
                global_allow: policy.global_allow,
                connections,
                inflight: Semaphore::new(policy.limits.max_inflight),
                limits: policy.limits,
                clock,
                resolver: VettingResolver::new(resolver),
                tls,
                buckets: Mutex::new(HashMap::new()),
                hop_exceptions: Mutex::new(Vec::new()),
            }),
        })
    }

    /// Let redirect hops reach these networks (unit tests only; production hops never do).
    #[cfg(test)]
    pub(crate) fn with_hop_exceptions(self, nets: Vec<IpNet>) -> Self {
        *self.inner.hop_exceptions.lock().unwrap() = nets;
        self
    }

    /// The TLS configuration (for assertions: TLS 1.3 only, key logging off).
    #[cfg(test)]
    pub(crate) fn tls_config(&self) -> &Arc<ClientConfig> {
        &self.inner.tls
    }

    /// Send one request for `connection` and return the final response.
    ///
    /// Any status except a followed or refused redirect is returned as a [`Response`];
    /// [`Response::error_for_status`] turns failures into errors. Dropping the future cancels
    /// the request and releases its slot.
    ///
    /// # Errors
    ///
    /// [`HttpError`].
    pub async fn send(
        &self,
        request: Request,
        connection: &ConnectionId,
    ) -> Result<Response, HttpError> {
        let inner = &self.inner;
        let conn = inner
            .connections
            .get(connection.as_str())
            .ok_or(HttpError::Policy(PolicyViolation::HostNotAllowed))?;
        validate_for_send(&request, conn, &inner.limits)?;
        let total = request
            .timeout
            .unwrap_or(inner.limits.total_timeout)
            .min(inner.limits.max_total_timeout);
        let work = async {
            let _permit = inner
                .inflight
                .acquire()
                .await
                .map_err(|_| HttpError::Build("client closed"))?;
            inner.run(conn, request).await
        };
        timeout(total, work).await.map_err(|_| HttpError::Timeout)?
    }
}

fn validate_for_send(
    request: &Request,
    conn: &ConnectionEgress,
    limits: &EgressLimits,
) -> Result<(), HttpError> {
    if matches!(request.method, Method::POST | Method::PATCH) && request.idempotency_key.is_none() {
        return Err(HttpError::Build("idempotency key required"));
    }
    if request
        .body
        .as_ref()
        .is_some_and(|b| b.len() > limits.request_cap)
    {
        return Err(HttpError::Policy(PolicyViolation::BodyTooLarge));
    }
    if let Some((slot, _)) = &conn.auth
        && let Some(name) = slot.header_name()
        && request.headers.iter().any(|(n, _)| n == name)
    {
        return Err(HttpError::Policy(PolicyViolation::ReservedHeader));
    }
    if request
        .headers
        .iter()
        .any(|(n, _)| n.as_str() == IDEMPOTENCY_HEADER)
        && request.idempotency_key.is_some()
    {
        return Err(HttpError::Build("idempotency header set twice"));
    }
    Ok(())
}

/// The most per-host buckets kept at once.
const MAX_BUCKETS: usize = 1024;

const IDEMPOTENCY_HEADER: &str = "idempotency-key";

/// What one transport exchange returned, before classification.
struct Raw {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
    attempts: u8,
}

enum ConnectFailure {
    /// Resolution or TCP connect failed: nothing was written, one retry is allowed.
    Retryable(NetKind),
    Fatal(Box<HttpError>),
}

impl Inner {
    async fn run(&self, conn: &ConnectionEgress, request: Request) -> Result<Response, HttpError> {
        let Request {
            mut method,
            url,
            headers,
            mut body,
            idempotency_key,
            accept,
            ..
        } = request;
        let mut endpoint = url.endpoint().clone();
        let origin_host = endpoint.host_text();
        let mut hop: u8 = 0;
        let mut credentials = true;
        loop {
            let from_connection = check_destination(&endpoint, &conn.allow, &self.global_allow)
                .map_err(HttpError::Policy)?;
            if hop > 0 && matches!(endpoint.host(), Host::Ip(_)) {
                // A hop to a literal address is refused whatever the allow list says (HK-E22).
                return Err(HttpError::Policy(PolicyViolation::IpLiteral));
            }
            self.take_token(&endpoint.host_text())?;
            let hop_local = self
                .hop_exceptions
                .lock()
                .map_err(|_| HttpError::Build("client state"))?
                .clone();
            // Local exceptions apply to the first request only, and only to an IP-literal host
            // or an exact (non-wildcard) name in the connection's own list (HK-E7).
            let local: &[IpNet] = if hop == 0 {
                if allows_local_exceptions(&endpoint, &conn.allow) {
                    &conn.local_exceptions
                } else {
                    &[]
                }
            } else {
                &hop_local
            };

            let mut target = endpoint.path_and_query().to_owned();
            let mut extra: Vec<(HeaderName, HeaderValue)> = Vec::new();
            if credentials && from_connection {
                self.attach_credential(conn, &mut target, &mut extra)
                    .await?;
            }

            let mut head = headers.clone();
            head.extend(extra);
            // The key is sent to the connection's own host only: after a redirect to another
            // host it stays behind with the credentials.
            if credentials && let Some(key) = &idempotency_key {
                head.push((
                    HeaderName::from_static(IDEMPOTENCY_HEADER),
                    HeaderValue::from_str(key.as_str())
                        .map_err(|_| HttpError::Build("idempotency key"))?,
                ));
            }
            let prepared = Prepared {
                method: method.clone(),
                target,
                headers: head,
                body: body.clone(),
                accept: accept.join(", "),
                host: if endpoint.port() == 443 {
                    endpoint.host_text()
                } else {
                    endpoint.authority()
                },
            };
            let raw = self.attempts(&endpoint, local, &prepared).await?;

            let redirect = matches!(raw.status.as_u16(), 301 | 302 | 303 | 307 | 308);
            let location = raw
                .headers
                .get(http::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            if !redirect {
                return self.finish(raw, &accept);
            }
            let max_hops = match conn.redirects {
                RedirectPolicy::Off => {
                    return Err(HttpError::Policy(PolicyViolation::RedirectNotAllowed));
                }
                RedirectPolicy::Follow { max_hops } => max_hops.min(RedirectPolicy::MAX_HOPS),
            };
            let Some(location) = location else {
                return self.finish(raw, &accept);
            };
            hop += 1;
            if hop > max_hops {
                return Err(HttpError::Policy(PolicyViolation::TooManyRedirects));
            }
            let next = resolve_location(&endpoint, &location)?;
            if next.endpoint().host_text() != origin_host {
                // Credentials never follow a host change (HK-E8).
                credentials = false;
            }
            endpoint = next.endpoint().clone();
            if !matches!(raw.status.as_u16(), 307 | 308) {
                method = Method::GET;
                body = None;
            }
        }
    }

    /// One transport call: at most two tries, the second only after a connect failure.
    async fn attempts(
        &self,
        endpoint: &Endpoint,
        local: &[IpNet],
        prepared: &Prepared,
    ) -> Result<Raw, HttpError> {
        let mut attempt: u8 = 1;
        loop {
            match self.connect(endpoint, local).await {
                Ok(tls) => {
                    let mut raw = self.exchange(tls, prepared).await?;
                    raw.attempts = attempt;
                    return Ok(raw);
                }
                Err(ConnectFailure::Retryable(_)) if attempt == 1 => attempt = 2,
                Err(ConnectFailure::Retryable(kind)) => return Err(HttpError::Network(kind)),
                Err(ConnectFailure::Fatal(error)) => return Err(*error),
            }
        }
    }

    /// Resolve once, vet, connect to a vetted socket address, then start TLS with the host name.
    async fn connect(
        &self,
        endpoint: &Endpoint,
        local: &[IpNet],
    ) -> Result<tokio_rustls::client::TlsStream<TcpStream>, ConnectFailure> {
        let limit = self.limits.connect_timeout;
        let vetted = timeout(limit, self.resolver.resolve_vetted(endpoint.host(), local))
            .await
            .map_err(|_| ConnectFailure::Retryable(NetKind::Dns))?
            .map_err(|e| match e {
                ResolveError::Policy(p) => ConnectFailure::Fatal(Box::new(HttpError::Policy(p))),
                ResolveError::Failed => ConnectFailure::Retryable(NetKind::Dns),
            })?;
        let port = endpoint.port();
        let tcp = timeout(limit, async {
            for ip in vetted {
                let addr = SocketAddr::new(ip, port);
                if let Ok(stream) = TcpStream::connect(addr).await {
                    // Belt and braces: the peer must be the address that was vetted.
                    if stream
                        .peer_addr()
                        .is_ok_and(|p| p.ip().to_canonical() == ip)
                    {
                        let _ = stream.set_nodelay(true);
                        return Some(stream);
                    }
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
        .ok_or(ConnectFailure::Retryable(NetKind::Connect))?;
        let name = endpoint
            .server_name()
            .map_err(|_| ConnectFailure::Fatal(Box::new(HttpError::Tls)))?;
        timeout(
            limit,
            TlsConnector::from(self.tls.clone()).connect(name, tcp),
        )
        .await
        .map_err(|_| ConnectFailure::Fatal(Box::new(HttpError::Timeout)))?
        .map_err(|e| ConnectFailure::Fatal(Box::new(map_tls_error(&e))))
    }

    async fn exchange(
        &self,
        stream: tokio_rustls::client::TlsStream<TcpStream>,
        prepared: &Prepared,
    ) -> Result<Raw, HttpError> {
        let idle = self.limits.idle_timeout;
        let cap = self.limits.response_cap;
        let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
            .max_buf_size(MAX_HEAD_BYTES)
            .handshake::<_, Full<Bytes>>(TokioIo::new(stream))
            .await
            .map_err(|_| HttpError::Network(NetKind::Protocol))?;
        let _driver = AbortOnDrop(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let request = prepared.to_http()?;
        let response = timeout(idle, sender.send_request(request))
            .await
            .map_err(|_| HttpError::Timeout)?
            .map_err(|e| {
                if e.is_parse() || e.is_parse_status() {
                    HttpError::Network(NetKind::Protocol)
                } else {
                    HttpError::Network(NetKind::Io)
                }
            })?;
        let status = response.status();
        if status.is_informational() {
            return Err(HttpError::Network(NetKind::Protocol));
        }
        let (parts, mut incoming) = response.into_parts();
        if parts
            .headers
            .get(http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok())
            .is_some_and(|n| n > cap)
        {
            return Err(HttpError::ResponseTooLarge);
        }
        let mut body: Vec<u8> = Vec::new();
        if prepared.method != Method::HEAD
            && !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
        {
            loop {
                let frame = timeout(idle, incoming.frame())
                    .await
                    .map_err(|_| HttpError::Timeout)?;
                match frame {
                    None => break,
                    Some(Err(_)) => return Err(HttpError::Network(NetKind::Io)),
                    Some(Ok(frame)) => {
                        if let Ok(data) = frame.into_data() {
                            if body.len().saturating_add(data.len()) > cap {
                                return Err(HttpError::ResponseTooLarge);
                            }
                            body.extend_from_slice(&data);
                        }
                    }
                }
            }
        }
        Ok(Raw {
            status,
            headers: parts.headers,
            body: Bytes::from(body),
            attempts: 1,
        })
    }

    fn finish(&self, raw: Raw, accept: &[String]) -> Result<Response, HttpError> {
        let mut headers = HeaderMap::new();
        for name in KEPT_RESPONSE_HEADERS {
            for value in raw.headers.get_all(*name) {
                headers.append(HeaderName::from_static(name), value.clone());
            }
        }
        let media = raw
            .headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| {
                v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default();
        let mut body = raw.body;
        if !body.is_empty() && !accept.contains(&media) {
            if raw.status.is_success() {
                return Err(HttpError::Policy(PolicyViolation::ContentTypeNotAllowed));
            }
            body = Bytes::new();
        }
        let status = raw.status.as_u16();
        let retry_after = raw
            .headers
            .get(http::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| self.parse_retry_after(v));
        let problem = (status >= 400 && media == "application/problem+json")
            .then(|| parse_problem(&body))
            .flatten();
        Ok(Response {
            status: raw.status,
            headers,
            body,
            attempts: raw.attempts,
            retryable: is_retryable_status(status),
            retry_after,
            problem,
        })
    }

    fn parse_retry_after(&self, text: &str) -> Option<Duration> {
        let text = text.trim();
        let wait = if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
            Duration::from_secs(text.parse::<u64>().unwrap_or(u64::MAX))
        } else {
            let when = httpdate::parse_http_date(text).ok()?;
            let when_ms = when.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
            let now_ms = u128::try_from(self.clock.now().as_millis()).unwrap_or(0);
            Duration::from_millis(u64::try_from(when_ms.saturating_sub(now_ms)).unwrap_or(u64::MAX))
        };
        Some(wait.min(MAX_RETRY_AFTER))
    }

    /// Per-host token bucket (HK-E16). A call over the limit fails fast; the engine waits.
    fn take_token(&self, host: &str) -> Result<(), HttpError> {
        let now = self.clock.monotonic();
        let burst = f64::from(self.limits.host_burst);
        let mut buckets = self
            .buckets
            .lock()
            .map_err(|_| HttpError::Build("client state"))?;
        if buckets.len() >= MAX_BUCKETS && !buckets.contains_key(host) {
            // Drop only idle buckets (full again); a flow cannot reset another host's limit
            // by touching many names. Still full of busy buckets: fail closed.
            let rate = self.limits.host_rate;
            buckets
                .retain(|_, b| b.tokens + now.saturating_sub(b.last).as_secs_f64() * rate < burst);
            if buckets.len() >= MAX_BUCKETS {
                return Err(HttpError::Network(NetKind::RateLimited));
            }
        }
        let bucket = buckets.entry(host.to_owned()).or_insert(Bucket {
            tokens: burst,
            last: now,
        });
        let elapsed = now.saturating_sub(bucket.last).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.limits.host_rate).min(burst);
        bucket.last = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            Err(HttpError::Network(NetKind::RateLimited))
        }
    }

    async fn attach_credential(
        &self,
        conn: &ConnectionEgress,
        target: &mut String,
        headers: &mut Vec<(HeaderName, HeaderValue)>,
    ) -> Result<(), HttpError> {
        let Some((slot, store)) = &conn.auth else {
            return Ok(());
        };
        let set = store.get_set(slot.secret()).await.map_err(|e| match e {
            SecretStoreError::Denied => HttpError::Policy(PolicyViolation::CredentialNotOwned),
            _ => HttpError::Build("credential unavailable"),
        })?;
        let secret = set.current().expose();
        match slot {
            AuthSlot::Header { name, prefix, .. } => {
                let mut bytes = zeroize::Zeroizing::new(prefix.as_bytes().to_vec());
                bytes.extend_from_slice(secret);
                let mut value = HeaderValue::from_bytes(bytes.as_slice())
                    .map_err(|_| HttpError::Build("credential not usable in a header"))?;
                value.set_sensitive(true);
                headers.push((name.clone(), value));
            }
            AuthSlot::Basic { user, .. } => {
                let mut raw = zeroize::Zeroizing::new(user.as_bytes().to_vec());
                raw.push(b':');
                raw.extend_from_slice(secret);
                let encoded = zeroize::Zeroizing::new(
                    base64::engine::general_purpose::STANDARD.encode(raw.as_slice()),
                );
                let mut value = HeaderValue::from_str(&format!("Basic {}", encoded.as_str()))
                    .map_err(|_| HttpError::Build("credential not usable in a header"))?;
                value.set_sensitive(true);
                headers.push((http::header::AUTHORIZATION, value));
            }
            AuthSlot::Query { name, .. } => {
                let text = std::str::from_utf8(secret)
                    .map_err(|_| HttpError::Build("credential not usable in a query"))?;
                target.push(if target.contains('?') { '&' } else { '?' });
                target.push_str(&percent_encode(name));
                target.push('=');
                target.push_str(&percent_encode(text));
            }
        }
        Ok(())
    }
}

struct Prepared {
    method: Method,
    target: String,
    headers: Vec<(HeaderName, HeaderValue)>,
    body: Option<Bytes>,
    accept: String,
    host: String,
}

impl Prepared {
    fn to_http(&self) -> Result<http::Request<Full<Bytes>>, HttpError> {
        let mut builder = http::Request::builder()
            .method(self.method.clone())
            .uri(self.target.as_str())
            .header(http::header::HOST, self.host.as_str())
            .header(http::header::CONNECTION, "close")
            .header(
                http::header::USER_AGENT,
                concat!("reyin-hooks/", env!("CARGO_PKG_VERSION")),
            )
            .header(http::header::ACCEPT, self.accept.as_str());
        let has_type = self
            .headers
            .iter()
            .any(|(n, _)| n == http::header::CONTENT_TYPE);
        if self.body.is_some() && !has_type {
            builder = builder.header(http::header::CONTENT_TYPE, "application/json");
        }
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        builder
            .body(Full::new(self.body.clone().unwrap_or_default()))
            .map_err(|_| HttpError::Build("request"))
    }
}

fn map_tls_error(error: &std::io::Error) -> HttpError {
    let is_tls = error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<rustls::Error>().is_some());
    if is_tls || error.kind() == std::io::ErrorKind::InvalidData {
        HttpError::Tls
    } else {
        HttpError::Network(NetKind::Io)
    }
}

/// Resolve a `Location` value against the current URL, then run it through the strict check
/// like any other URL (so `//host`, userinfo, fragments, `http`, literal and legacy hosts
/// are all refused by the same rules).
fn resolve_location(current: &Endpoint, location: &str) -> Result<CheckedUrl, HttpError> {
    let base =
        Url::parse(&current.url()).map_err(|_| HttpError::Policy(PolicyViolation::InvalidUrl))?;
    let mut joined = base
        .join(location)
        .map_err(|_| HttpError::Policy(PolicyViolation::InvalidUrl))?;
    joined.set_fragment(None);
    check_url(joined.as_str()).map_err(HttpError::Policy)
}

fn parse_problem(body: &[u8]) -> Option<Problem> {
    if body.len() > 64 * 1024 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let object = value.as_object()?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(|s| s.chars().take(512).collect::<String>())
    };
    Some(Problem {
        type_: text("type"),
        title: text("title"),
        status: object
            .get("status")
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| u16::try_from(n).ok()),
        detail: text("detail"),
        instance: text("instance"),
    })
}

#[cfg(test)]
mod tests;
