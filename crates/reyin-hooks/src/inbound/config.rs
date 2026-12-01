//! The configuration of the inbound listener (HK-I2, HK-I6, HK-I8, HK-I13, HK-I14).
//!
//! Everything here is plain data with a `validate` step. A configuration that is not
//! valid is refused before any socket exists.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use base64::Engine as _;
use ipnet::IpNet;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq as _;

use crate::SecretRef;
use crate::config::ConfigError;
use crate::preset::PlatformPreset;
use crate::types::ConnectionId;
use crate::verify::{self, VerifyConfig};

/// The default port of the webhook listener. The port table: 8631 IPP, 8632 editor web
/// print, 8633 webhook listener. The listener never falls back to another port (HK-I3).
pub const DEFAULT_PORT: u16 = 8633;

/// The environment variable that overrides the listen address (HK-I14: it goes through the
/// same check as every other source).
pub const ENV_LISTEN: &str = "REYIN_AUTOMATION_LISTEN";

/// The shortest path token, in characters (22 base64url characters carry 132 bits).
pub const MIN_TOKEN_CHARS: usize = 22;
/// The fewest different characters a token must have.
pub const MIN_DISTINCT_CHARS: usize = 10;
/// The longest path token, in characters.
pub const MAX_TOKEN_CHARS: usize = 64;

/// Why the listener could not start. Fixed sentences: no path, address or value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InboundError {
    /// A non-loopback address without `allow_non_loopback`, without TLS 1.3 loaded, with a key
    /// file that is not user-only, or a Unix socket location that is not private. Nothing is
    /// bound (HK-I2, HK-I14, CH-11).
    #[error("unsafe listener address or TLS configuration; nothing was bound")]
    UnsafeBind,
    /// The socket could not be bound. The listener never falls back to another address or
    /// port (HK-I3).
    #[error("could not bind the listener")]
    Bind(std::io::ErrorKind),
    /// The TLS certificate or key of a loopback listener could not be loaded.
    #[error("could not load the TLS certificate or key")]
    Tls,
    /// The configuration is not valid (HK-I8 included).
    #[error(transparent)]
    Config(#[from] ConfigError),
}

/// Where the listener listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listen {
    /// A TCP address. Default `127.0.0.1:8633`.
    Tcp(SocketAddr),
    /// A Unix socket path (container mode, shared with a tunnel sidecar, HK-I2).
    Unix(PathBuf),
}

impl Default for Listen {
    fn default() -> Self {
        Self::Tcp(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            DEFAULT_PORT,
        ))
    }
}

impl Listen {
    /// Parses the text of a configuration value, an environment variable or a flag: a literal
    /// `ip:port` or `unix:<path>`. Names are refused (a name could resolve to a wildcard).
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] for anything else.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        if text.len() > 4096 || text.chars().any(char::is_control) {
            return Err(ConfigError::Invalid("listen address"));
        }
        if let Some(path) = text.strip_prefix("unix:") {
            if path.is_empty() {
                return Err(ConfigError::Invalid("listen address"));
            }
            return Ok(Self::Unix(PathBuf::from(path)));
        }
        SocketAddr::from_str(text)
            .map(Self::Tcp)
            .map_err(|_| ConfigError::Invalid("listen address"))
    }
}

/// How the listener is reached (HK-I8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Exposure {
    /// Loopback clients only; there is no per-source penalty because every peer is loopback.
    #[default]
    Local,
    /// A user-run tunnel or proxy forwards to the listener. `trusted_proxies` and
    /// `source_ip_header` are required.
    Tunnel,
    /// Clients connect directly: the TCP peer is the source and HK-I14 applies.
    Direct,
}

/// The certificate chain and the private key of a TLS listener (PEM files).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsPaths {
    /// The certificate chain.
    pub cert: PathBuf,
    /// The private key. The file must be a regular file owned by the running user and not
    /// readable by anyone else.
    pub key: PathBuf,
}

/// The limits of HK-I6, with their ceilings. `validate` enforces the ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct InboundLimits {
    /// The largest body, in bytes. Default 1 MiB, ceiling 16 MiB.
    pub max_body_bytes: usize,
    /// The largest request line plus header block, in bytes. Default 16 KiB, range 8 KiB to
    /// 64 KiB.
    pub max_header_bytes: usize,
    /// The most headers. Default 64, ceiling 128.
    pub max_headers: usize,
    /// The deadline to read the whole request. Default 10 s.
    pub read_deadline: Duration,
    /// The deadline for the first byte and for the header block. Default 5 s.
    pub first_byte_deadline: Duration,
    /// The deadline of the TLS handshake. Default 5 s.
    pub tls_handshake_deadline: Duration,
    /// The most open connections. Default 64, ceiling 1,024.
    pub max_connections: usize,
    /// The most open requests of one source (applies when the source is knowable, HK-I8).
    /// Default 8.
    pub per_source_connections: u32,
    /// Requests per second of one source. Default 20.
    pub source_rate_per_sec: u32,
    /// The burst of one source. Default 40.
    pub source_burst: u32,
    /// New connections per second, all sources together. Default 50.
    pub connection_rate_per_sec: u32,
    /// The burst of the connection rate. Default 100.
    pub connection_burst: u32,
    /// Authentication failures of one source that start the penalty. Default 10.
    pub auth_fail_threshold: u32,
    /// The window in which they are counted. Default 60 s.
    pub auth_fail_window: Duration,
    /// How long the penalty lasts. Default 5 minutes.
    pub auth_fail_penalty: Duration,
    /// The most sources remembered (least recently seen are dropped). Default 4,096.
    pub source_table_size: usize,
    /// The most deliveries in state `pending`. Default 1,024.
    pub max_pending: u64,
    /// The most `pending` deliveries of one connection. Default 256, a quarter of the
    /// shared set: a connection whose deliveries are held (the engine is paused) fills only
    /// its own share, so the others keep being accepted.
    pub max_pending_per_connection: u64,
    /// Requests per minute of one route (HK-I13). Default 600: one order sends several
    /// topics (created, paid, updated), so a busy shop passes tens of deliveries a minute.
    /// A signed route is charged only after its signature verified; a hint route and an
    /// unknown name are charged before the body is read.
    pub route_rate_per_min: u32,
    /// The burst of one route. Default 100.
    pub route_burst: u32,
}

impl Default for InboundLimits {
    fn default() -> Self {
        Self {
            max_body_bytes: 1024 * 1024,
            max_header_bytes: 16 * 1024,
            max_headers: 64,
            read_deadline: Duration::from_secs(10),
            first_byte_deadline: Duration::from_secs(5),
            tls_handshake_deadline: Duration::from_secs(5),
            max_connections: 64,
            per_source_connections: 8,
            source_rate_per_sec: 20,
            source_burst: 40,
            connection_rate_per_sec: 50,
            connection_burst: 100,
            auth_fail_threshold: 10,
            auth_fail_window: Duration::from_secs(60),
            auth_fail_penalty: Duration::from_secs(300),
            source_table_size: 4096,
            max_pending: 1024,
            max_pending_per_connection: 256,
            route_rate_per_min: 600,
            route_burst: 100,
        }
    }
}

/// The ceiling of the body size.
pub const MAX_BODY_CEILING: usize = 16 * 1024 * 1024;

impl InboundLimits {
    /// Checks every value against its range.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] naming the kind of value.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let ok = (1..=MAX_BODY_CEILING).contains(&self.max_body_bytes)
            && (8 * 1024..=64 * 1024).contains(&self.max_header_bytes)
            && (1..=verify::MAX_HEADERS).contains(&self.max_headers)
            && self.read_deadline >= Duration::from_millis(1)
            && self.read_deadline <= Duration::from_secs(120)
            && self.first_byte_deadline >= Duration::from_millis(1)
            && self.first_byte_deadline <= self.read_deadline
            && self.tls_handshake_deadline >= Duration::from_millis(1)
            && self.tls_handshake_deadline <= Duration::from_secs(60)
            && (1..=1024).contains(&self.max_connections)
            && (1..=1024).contains(&self.per_source_connections)
            && (1..=10_000).contains(&self.source_rate_per_sec)
            && (1..=10_000).contains(&self.source_burst)
            && (1..=10_000).contains(&self.connection_rate_per_sec)
            && (1..=10_000).contains(&self.connection_burst)
            && (1..=10_000).contains(&self.auth_fail_threshold)
            && self.auth_fail_window >= Duration::from_secs(1)
            && self.auth_fail_window <= Duration::from_secs(3600)
            && self.auth_fail_penalty >= Duration::from_secs(1)
            && self.auth_fail_penalty <= Duration::from_secs(86_400)
            && (16..=65_536).contains(&self.source_table_size)
            && (1..=100_000).contains(&self.max_pending)
            && (1..=100_000).contains(&self.max_pending_per_connection)
            && (1..=10_000).contains(&self.route_rate_per_min)
            && (1..=10_000).contains(&self.route_burst);
        if ok {
            Ok(())
        } else {
            Err(ConfigError::Invalid("inbound limit"))
        }
    }
}

/// The longest a delivery body may be kept: 24 hours. A buyer's order must not sit in
/// `automation.db` longer; the setting can only lower it (HK-I10, MD-21).
pub const MAX_BODY_RETENTION: Duration = Duration::from_secs(24 * 3600);

/// The longest wait between two sweeps: one hour. A body is removed by the first sweep after
/// its retention ends, so it lives at most the retention plus one sweep interval (25 hours at
/// the settings' maxima).
pub const MAX_SWEEP_INTERVAL: Duration = Duration::from_secs(3600);

/// How long the store keeps what it holds (HK-I10, WH-10).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Retention {
    /// How long after receipt a delivery body may stay, `pending` or not: after it the body
    /// is gone (a `pending` row is dropped as expired, once a hand-off pass has run, see
    /// [`RefeedGate`](super::RefeedGate)). Default 24 hours, range 1 to 24 hours.
    pub body_retention: Duration,
    /// How long a dedupe key is kept. Default 7 days, range 1 to 30 days.
    pub dedupe_ttl: Duration,
    /// How often the listener sweeps the store. Default 10 minutes, range 1 second to 1 hour.
    pub sweep_interval: Duration,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            body_retention: Duration::from_secs(24 * 3600),
            dedupe_ttl: Duration::from_secs(7 * 24 * 3600),
            sweep_interval: Duration::from_secs(600),
        }
    }
}

impl Retention {
    /// Checks the ranges.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`].
    pub fn validate(&self) -> Result<(), ConfigError> {
        let hour = Duration::from_secs(3600);
        let ok = (hour..=MAX_BODY_RETENTION).contains(&self.body_retention)
            && (24 * hour..=30 * 24 * hour).contains(&self.dedupe_ttl)
            && (Duration::from_secs(1)..=MAX_SWEEP_INTERVAL).contains(&self.sweep_interval);
        if ok {
            Ok(())
        } else {
            Err(ConfigError::Invalid("retention"))
        }
    }
}

/// The unguessable path token of a route without a verifiable signature (HK-I13).
///
/// Only a SHA-256 digest of the token is kept, and the comparison is constant time over
/// digests, so neither the length nor the content of the token leaks through timing. The
/// token is shown once at setup ([`PathToken::generate`]) and afterwards only as a
/// four-character fingerprint (HK-L3). It is defence in depth, never authentication, and never
/// keys dedupe.
#[derive(Clone, PartialEq, Eq)]
pub struct PathToken {
    digest: [u8; 32],
    fingerprint: String,
}

impl PathToken {
    /// Parses a token: 22 to 64 characters of the base64url alphabet.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] (never the text).
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        // At least 10 different characters: a repeated or patterned string is not 128 bits.
        let distinct = text
            .bytes()
            .collect::<std::collections::HashSet<u8>>()
            .len();
        if !is_token_text(text) || distinct < MIN_DISTINCT_CHARS {
            return Err(ConfigError::Invalid("path token"));
        }
        let digest: [u8; 32] = Sha256::digest(text.as_bytes()).into();
        Ok(Self {
            fingerprint: hex4(&digest),
            digest,
        })
    }

    /// Makes a new random token of 128 bits (22 characters). Returns the text, to be shown
    /// once, and the token.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when the system has no randomness.
    pub fn generate() -> Result<(String, Self), ConfigError> {
        let mut raw = [0_u8; 16];
        getrandom::fill(&mut raw).map_err(|_| ConfigError::Invalid("random source"))?;
        let text = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        let token = Self::parse(&text)?;
        Ok((text, token))
    }

    /// The first four hex characters of the SHA-256 of the token: the only form in which the
    /// token appears in status output.
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Whether `supplied` is the token. Constant time over the SHA-256 digests.
    #[must_use]
    pub(crate) fn matches(&self, supplied: &str) -> bool {
        let d: [u8; 32] = Sha256::digest(supplied.as_bytes()).into();
        d.ct_eq(&self.digest).into()
    }

    /// The same comparison against nothing: used for a route that does not exist, so the
    /// work does not depend on existence.
    pub(crate) fn dummy_compare(supplied: &str) {
        let d: [u8; 32] = Sha256::digest(supplied.as_bytes()).into();
        let _ = std::hint::black_box(d.ct_eq(&[0_u8; 32]));
    }
}

impl fmt::Debug for PathToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PathToken({})", self.fingerprint)
    }
}

/// Whether `s` has the shape of a path token (also used on the request path).
pub(crate) fn is_token_text(s: &str) -> bool {
    (MIN_TOKEN_CHARS..=MAX_TOKEN_CHARS).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn hex4(digest: &[u8; 32]) -> String {
    use fmt::Write as _;
    let mut out = String::with_capacity(4);
    for b in &digest[..2] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// How a route is authenticated.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum RouteAuth {
    /// A signature over the raw body (WH-01 to WH-09).
    Signed {
        /// The scheme.
        verify: VerifyConfig,
        /// The secret reference (owned by this connection, HK-S1).
        secret: SecretRef,
    },
    /// No verifiable signature: a hint (WH-18). The path token filters, nothing more.
    Hint {
        /// The path token at `/hooks/{connection}/{token}`.
        token: PathToken,
    },
}

/// One route, one per connection (HK-I1).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RouteConfig {
    /// The connection; the path is `/hooks/{connection}`.
    pub connection: ConnectionId,
    /// How deliveries are authenticated.
    pub auth: RouteAuth,
    /// The header that carries the topic (read only after verification), for example
    /// `X-Shopify-Topic`. `None` for the generic `X-Reyin-Topic`.
    pub topic_header: Option<String>,
    /// Whether a missing topic header is a failure (a preset topic header is required; the
    /// generic one is optional with the default topic `event`).
    pub topic_required: bool,
    /// The media types accepted for the body. Default `application/json`.
    pub content_types: Vec<String>,
    /// More headers kept in the delivery row (the delivery id header and the source header
    /// of a preset). Signature and credential headers can never be named here.
    pub keep_headers: Vec<String>,
}

/// The topic header of generic connections.
pub const GENERIC_TOPIC_HEADER: &str = "x-reyin-topic";
/// The topic used when a generic connection sends none.
pub const DEFAULT_TOPIC: &str = "event";

impl RouteConfig {
    /// A signed route with the generic topic header.
    #[must_use]
    pub fn signed(connection: ConnectionId, verify: VerifyConfig, secret: SecretRef) -> Self {
        Self {
            connection,
            auth: RouteAuth::Signed { verify, secret },
            topic_header: None,
            topic_required: false,
            content_types: vec!["application/json".to_owned()],
            keep_headers: Vec::new(),
        }
    }

    /// A hint route behind a path token.
    #[must_use]
    pub fn hint(connection: ConnectionId, token: PathToken) -> Self {
        Self {
            connection,
            auth: RouteAuth::Hint { token },
            topic_header: None,
            topic_required: false,
            content_types: vec!["application/json".to_owned()],
            keep_headers: Vec::new(),
        }
    }

    /// A signed route from a platform preset: its scheme, topic header (required), delivery
    /// id header and source header.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when the connection and secret do not fit the scheme (a
    /// WooCommerce connection needs an explicit secret).
    pub fn from_preset(
        connection: ConnectionId,
        preset: &PlatformPreset,
        secret: SecretRef,
    ) -> Result<Self, ConfigError> {
        preset
            .verify_config()
            .check_connection(Some(&secret))
            .map_err(|_| ConfigError::Invalid("route secret"))?;
        let mut route = Self::signed(connection, preset.verify_config().clone(), secret);
        route.topic_header = preset.topic_header().map(str::to_ascii_lowercase);
        route.topic_required = route.topic_header.is_some();
        for h in [preset.delivery_id_header(), preset.source_header()]
            .into_iter()
            .flatten()
        {
            route.keep_headers.push(h.to_ascii_lowercase());
        }
        Ok(route)
    }

    /// The name of the topic header (lower case).
    pub(crate) fn topic_header_name(&self) -> &str {
        self.topic_header.as_deref().unwrap_or(GENERIC_TOPIC_HEADER)
    }

    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
        for h in self.topic_header.iter().chain(self.keep_headers.iter()) {
            if !valid_header_name(h) || forbidden_kept_header(h) {
                return Err(ConfigError::Invalid("route header"));
            }
        }
        if self.content_types.is_empty()
            || self.content_types.len() > 8
            || !self.content_types.iter().all(|c| valid_media_type(c))
        {
            return Err(ConfigError::Invalid("content type"));
        }
        match &self.auth {
            RouteAuth::Signed { verify, secret } => verify
                .check_connection(Some(secret))
                .map_err(|_| ConfigError::Invalid("route secret")),
            RouteAuth::Hint { .. } => Ok(()),
        }
    }
}

fn valid_header_name(h: &str) -> bool {
    !h.is_empty() && h.len() <= 64 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A header that carries a signature or a credential is never kept in a row.
fn forbidden_kept_header(h: &str) -> bool {
    let l = h.to_ascii_lowercase();
    [
        "signature",
        "hmac",
        "authorization",
        "token",
        "secret",
        "cookie",
        "key",
    ]
    .iter()
    .any(|w| l.contains(w))
}

fn valid_media_type(c: &str) -> bool {
    let Some((t, s)) = c.split_once('/') else {
        return false;
    };
    let tok = |x: &str| {
        !x.is_empty()
            && x.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.')
            })
    };
    tok(t) && tok(s)
}

/// The configuration of the listener (`reyind.toml`, spec section 3.4).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct InboundConfig {
    /// Where to listen. Default `127.0.0.1:8633`.
    pub listen: Listen,
    /// Required for a non-loopback TCP address (together with TLS).
    pub allow_non_loopback: bool,
    /// How the listener is reached.
    pub exposure: Exposure,
    /// The TLS certificate and key. Required on a non-loopback address.
    pub tls: Option<TlsPaths>,
    /// The `Host` values accepted (a request with another `Host` gets 403). Empty means the
    /// loopback names of a loopback TCP listener; every other case needs a list.
    pub allowed_hosts: Vec<String>,
    /// Peers whose source header is believed (HK-I8).
    pub trusted_proxies: Vec<IpNet>,
    /// The header that carries the client address when a trusted proxy forwards.
    pub source_ip_header: Option<String>,
    /// The limits.
    pub limits: InboundLimits,
    /// Retention of bodies and dedupe keys.
    pub retention: Retention,
    /// The `Retry-After` of a 503. Default 30 s.
    pub retry_after: Duration,
    /// The refresh interval of the secret cache (HK-I12). Default 60 s.
    pub secret_refresh: Duration,
    /// The routes, one per connection.
    pub routes: Vec<RouteConfig>,
}

impl Default for InboundConfig {
    fn default() -> Self {
        Self {
            listen: Listen::default(),
            allow_non_loopback: false,
            exposure: Exposure::Local,
            tls: None,
            allowed_hosts: Vec::new(),
            trusted_proxies: Vec::new(),
            source_ip_header: None,
            limits: InboundLimits::default(),
            retention: Retention::default(),
            retry_after: Duration::from_secs(30),
            secret_refresh: Duration::from_secs(60),
            routes: Vec::new(),
        }
    }
}

impl InboundConfig {
    /// Applies an address given by an environment variable or a flag. The text goes through
    /// [`Listen::parse`]; the safety check itself runs in [`crate::inbound::InboundListener::bind`]
    /// for every source alike (HK-I14).
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when the text is not a literal address or `unix:<path>`.
    pub fn override_listen(&mut self, text: &str) -> Result<(), ConfigError> {
        self.listen = Listen::parse(text)?;
        Ok(())
    }

    /// Applies [`ENV_LISTEN`] from an environment given as a lookup function.
    ///
    /// # Errors
    ///
    /// As [`InboundConfig::override_listen`].
    pub fn apply_env(&mut self, get: impl Fn(&str) -> Option<String>) -> Result<(), ConfigError> {
        if let Some(text) = get(ENV_LISTEN) {
            self.override_listen(&text)?;
        }
        Ok(())
    }

    /// Validates the parts that do not depend on a socket: limits, retention, routes, the
    /// tunnel rule (HK-I8) and the host list.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] naming the kind of value.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.limits.validate()?;
        self.retention.validate()?;
        if self.retry_after < Duration::from_secs(1) || self.retry_after > Duration::from_secs(3600)
        {
            return Err(ConfigError::Invalid("retry after"));
        }
        if self.routes.len() > 256 {
            return Err(ConfigError::Invalid("route count"));
        }
        let mut seen = std::collections::HashSet::new();
        for r in &self.routes {
            r.validate()?;
            if !seen.insert(r.connection.clone()) {
                return Err(ConfigError::Invalid("duplicate route"));
            }
        }
        if self.exposure == Exposure::Tunnel {
            let header_ok = self
                .source_ip_header
                .as_deref()
                .is_some_and(valid_header_name);
            if self.trusted_proxies.is_empty() || !header_ok {
                return Err(ConfigError::Invalid(
                    "a tunnel needs trusted proxies and a source header",
                ));
            }
            // The tunnel's own peer is loopback: it must be a trusted proxy, or every client
            // would share one source and an attacker could lock all senders out.
            if let Listen::Tcp(addr) = &self.listen {
                let own: IpAddr = if addr.is_ipv4() {
                    IpAddr::V4(Ipv4Addr::LOCALHOST)
                } else {
                    IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
                };
                if !self.trusted_proxies.iter().any(|n| n.contains(&own)) {
                    return Err(ConfigError::Invalid(
                        "a tunnel's loopback peer must be in the trusted proxies",
                    ));
                }
            }
        } else if let Some(h) = &self.source_ip_header
            && !valid_header_name(h)
        {
            return Err(ConfigError::Invalid("source header"));
        }
        if self.trusted_proxies.len() > 64 {
            return Err(ConfigError::Invalid("trusted proxies"));
        }
        if self.allowed_hosts.len() > 64 || !self.allowed_hosts.iter().all(|h| valid_host(h)) {
            return Err(ConfigError::Invalid("allowed host"));
        }
        match (&self.listen, self.exposure) {
            (Listen::Unix(_), Exposure::Direct) => {
                return Err(ConfigError::Invalid("a direct listener needs TCP"));
            }
            (Listen::Unix(_), _) if self.tls.is_some() => {
                return Err(ConfigError::Invalid("TLS needs a TCP listener"));
            }
            (Listen::Unix(_), _) if self.allowed_hosts.is_empty() => {
                return Err(ConfigError::Invalid("a Unix listener needs allowed hosts"));
            }
            (Listen::Tcp(addr), exposure) => {
                let loopback = addr.ip().to_canonical().is_loopback();
                if !loopback && exposure != Exposure::Direct {
                    return Err(ConfigError::Invalid(
                        "a remote address needs direct exposure",
                    ));
                }
                if exposure == Exposure::Direct && loopback {
                    return Err(ConfigError::Invalid(
                        "direct exposure needs a remote address",
                    ));
                }
                if self.allowed_hosts.is_empty() && !loopback {
                    return Err(ConfigError::Invalid("allowed hosts"));
                }
            }
            _ => {}
        }
        if self.exposure != Exposure::Tunnel && !self.trusted_proxies.is_empty() {
            // Trusted proxies only mean something behind a tunnel (HK-I8).
            return Err(ConfigError::Invalid("trusted proxies need a tunnel"));
        }
        Ok(())
    }
}

/// A `Host` list entry: a name or address, optionally with a port.
fn valid_host(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 255
        && h.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_loopback_8633() {
        let c = InboundConfig::default();
        assert_eq!(
            c.listen,
            Listen::Tcp(SocketAddr::from(([127, 0, 0, 1], 8633)))
        );
        c.validate().unwrap();
    }

    #[test]
    fn listen_text_forms() {
        assert!(matches!(Listen::parse("127.0.0.1:1"), Ok(Listen::Tcp(_))));
        assert!(matches!(Listen::parse("[::]:1"), Ok(Listen::Tcp(_))));
        assert!(matches!(
            Listen::parse("unix:/run/x.sock"),
            Ok(Listen::Unix(_))
        ));
        for bad in [
            "",
            "localhost:8633",
            "0.0.0.0",
            "unix:",
            "1.2.3.4:99999",
            "a\nb",
        ] {
            assert!(Listen::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn token_grammar_and_fingerprint() {
        let (text, t) = PathToken::generate().unwrap();
        assert_eq!(text.len(), 22);
        assert!(t.matches(&text));
        assert!(!t.matches("x"));
        assert_eq!(t.fingerprint().len(), 4);
        assert!(!format!("{t:?}").contains(&text));
        for bad in [
            "",
            "short",
            &"a".repeat(65),
            &"a".repeat(30),
            "abababababababababababab",
            "012345678012345678012345",
            "has space has space has space",
            "ab/cd",
        ] {
            assert!(PathToken::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn limits_ceilings() {
        let mut l = InboundLimits::default();
        l.validate().unwrap();
        l.max_body_bytes = MAX_BODY_CEILING + 1;
        assert!(l.validate().is_err());
        let l = InboundLimits {
            max_headers: 129,
            ..InboundLimits::default()
        };
        assert!(l.validate().is_err());
        let l = InboundLimits {
            max_connections: 0,
            ..InboundLimits::default()
        };
        assert!(l.validate().is_err());
    }

    #[test]
    fn delivery_retention_above_24h_rejected() {
        let at = |secs: u64| Retention {
            body_retention: Duration::from_secs(secs),
            ..Retention::default()
        };
        // Inside the range: 1 hour to 24 hours.
        for ok in [3600, 12 * 3600, 24 * 3600] {
            at(ok).validate().unwrap();
        }
        // One second over 24 hours, the old 72 hour ceiling and far beyond are refused, and so
        // are values under an hour.
        for bad in [24 * 3600 + 1, 25 * 3600, 72 * 3600, u64::MAX / 2, 3599, 0] {
            assert!(at(bad).validate().is_err(), "{bad}");
        }
        assert_eq!(MAX_BODY_RETENTION, Duration::from_secs(86_400));
        assert!(Retention::default().body_retention <= MAX_BODY_RETENTION);
    }

    #[test]
    fn sweep_interval_is_capped_at_an_hour() {
        let at = |secs: u64| Retention {
            sweep_interval: Duration::from_secs(secs),
            ..Retention::default()
        };
        at(3600).validate().unwrap();
        for bad in [3601, 86_400, 0] {
            assert!(at(bad).validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn retention_ranges() {
        let mut r = Retention::default();
        r.validate().unwrap();
        r.body_retention = Duration::from_secs(24 * 3600 + 1);
        assert!(r.validate().is_err());
        let r = Retention {
            dedupe_ttl: Duration::from_secs(31 * 24 * 3600),
            ..Retention::default()
        };
        assert!(r.validate().is_err());
    }
}
