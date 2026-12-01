//! The egress guard: which destinations an automation request may reach (HK-E1 to HK-E8).
//!
//! Everything here is a pure decision (plus one resolver trait); the client in
//! [`crate::client`] calls it and performs the I/O. The rules, in the order they run:
//!
//! 1. [`check_url`] parses the final URL with the strict grammar of
//!    [`reyin_channel::EndpointPolicy`] (the one URL parser of the workspace: ASCII only, no
//!    user information, no fragment, no legacy numeric hosts, no trailing dot, no IPv6 zone, at
//!    most 2048 bytes) and then requires `https` and a clean path.
//! 2. [`check_destination`] matches the host and port against the connection's allow list and the
//!    global allow list. Default deny. An IP-literal host needs an explicit [`AllowEntry::net`].
//! 3. [`vet`] checks every address the resolver returned and keeps only globally reachable ones
//!    (or an address inside a connection's explicit local exception). The client connects to one
//!    of the kept addresses and resolves nothing else (pinning).
//!
//! Address classification is allow-by-classification, not a deny list: an IPv6 address is
//! accepted only inside the global unicast block `2000::/3` (minus the special-purpose
//! ranges) or as an IPv4-mapped or NAT64 form whose embedded IPv4 address is globally
//! reachable; an IPv4 address is accepted unless it lies in a special-purpose range that the
//! IANA registry marks as not globally reachable. Embedded IPv4 addresses are extracted and
//! re-checked for the mapped, compatible, 6to4, Teredo and NAT64 forms.
//!
//! Registry reading: IANA IPv4 and IPv6 special-purpose address registries (iana.org/assignments/
//! iana-ipv4-special-registry and iana-ipv6-special-registry), as listed by the specification
//! at its dated reading. Two choices are stricter than the registry: the whole of `2001::/23` is
//! refused (it holds Teredo, benchmarking, ORCHID and the anycast service ranges, none of which
//! is an automation API) and `168.63.129.16` (a cloud host-agent address on a public prefix) is
//! refused as a metadata address.

use std::collections::BTreeSet;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use ipnet::IpNet;
use reyin_channel::{ChannelError, Endpoint, EndpointPolicy, Host, Scheme};
use reyin_flow::BoxFuture;

use crate::config::ConfigError;

/// The longest URL, in bytes (HK-E3).
pub const MAX_URL_BYTES: usize = 2048;

/// The most addresses one resolution may yield to the connector.
pub const MAX_VETTED_ADDRESSES: usize = 8;

/// Why the egress policy refused a request. Fixed sentences: never the URL, host or address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PolicyViolation {
    /// The scheme is not `https`.
    #[error("scheme not allowed (https only)")]
    SchemeNotAllowed,
    /// The host matches no allow-list entry.
    #[error("host not allowed")]
    HostNotAllowed,
    /// The host is allowed but not on this port.
    #[error("port not allowed")]
    PortNotAllowed,
    /// Every address of the host is outside the globally reachable ranges.
    #[error("destination address not allowed")]
    DeniedAddress,
    /// The host is an IP literal that the connection does not list.
    #[error("IP-literal host not allowed")]
    IpLiteral,
    /// The URL carries user information.
    #[error("user information in the URL is refused")]
    UserinfoInUrl,
    /// The URL is malformed, too long, has a fragment or an unsafe path.
    #[error("URL not accepted")]
    InvalidUrl,
    /// The server answered with a redirect and redirects are off.
    #[error("redirect not allowed")]
    RedirectNotAllowed,
    /// More redirect hops than the connection allows.
    #[error("too many redirects")]
    TooManyRedirects,
    /// The response content type is not in the request's list.
    #[error("response content type not allowed")]
    ContentTypeNotAllowed,
    /// A header the request may not set (reserved or credential header).
    #[error("header not allowed")]
    ReservedHeader,
    /// The credential belongs to another connection.
    #[error("credential not owned by this connection")]
    CredentialNotOwned,
    /// The request body is over the cap.
    #[error("request body too large")]
    BodyTooLarge,
}

// ---- address classification (HK-E6) ---------------------------------------------------------

/// IPv4 special-purpose ranges that are not globally reachable (plus the metadata address
/// `168.63.129.16`). `(address, prefix length)`.
const DENIED_V4: &[([u8; 4], u8)] = &[
    ([0, 0, 0, 0], 8),        // "this network"
    ([10, 0, 0, 0], 8),       // private
    ([100, 64, 0, 0], 10),    // shared address space (CGNAT; includes 100.100.100.200)
    ([127, 0, 0, 0], 8),      // loopback
    ([169, 254, 0, 0], 16),   // link-local (includes 169.254.169.254)
    ([172, 16, 0, 0], 12),    // private
    ([192, 0, 0, 0], 24),     // IETF protocol assignments
    ([192, 0, 2, 0], 24),     // documentation
    ([192, 88, 99, 0], 24),   // deprecated 6to4 relay anycast
    ([192, 168, 0, 0], 16),   // private
    ([198, 18, 0, 0], 15),    // benchmarking
    ([198, 51, 100, 0], 24),  // documentation
    ([203, 0, 113, 0], 24),   // documentation
    ([224, 0, 0, 0], 4),      // multicast
    ([240, 0, 0, 0], 4),      // reserved (includes 255.255.255.255)
    ([168, 63, 129, 16], 32), // cloud host-agent (metadata) address on a public prefix
];

/// IPv6 ranges inside the global unicast block `2000::/3` that are not globally reachable.
const DENIED_V6_IN_GLOBAL: &[(Ipv6Addr, u8)] = &[
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23), // IETF assignments: Teredo, benchmarking, ORCHID, anycast
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32), // documentation
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16), // 6to4
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20), // documentation (RFC 9637)
    (Ipv6Addr::new(0x5f00, 0, 0, 0, 0, 0, 0, 0), 16), // SRv6 segment identifiers (RFC 9602)
];

fn in_v4(ip: Ipv4Addr, net: [u8; 4], prefix: u8) -> bool {
    let mask = u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0);
    (u32::from(ip) & mask) == (u32::from(Ipv4Addr::from(net)) & mask)
}

fn in_v6(ip: Ipv6Addr, net: Ipv6Addr, prefix: u8) -> bool {
    let mask = u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0);
    (u128::from(ip) & mask) == (u128::from(net) & mask)
}

/// Whether an IPv4 address is globally reachable (not in a special-purpose range).
#[must_use]
pub fn is_global_ipv4(ip: Ipv4Addr) -> bool {
    !DENIED_V4
        .iter()
        .any(|&(net, prefix)| in_v4(ip, net, prefix))
}

/// The IPv4 address embedded in an IPv6 address, for the forms that carry one: IPv4-mapped
/// (`::ffff:0:0/96`), IPv4-compatible (`::/96`), NAT64 (`64:ff9b::/96`), 6to4 (`2002::/16`, the
/// address in bits 16 to 47) and Teredo (`2001::/32`, the client address in the last 32 bits,
/// inverted).
#[must_use]
pub fn embedded_ipv4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = ip.segments();
    let low = || {
        let o = ip.octets();
        Ipv4Addr::new(o[12], o[13], o[14], o[15])
    };
    if in_v6(ip, Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0, 0), 96)
        || in_v6(ip, Ipv6Addr::UNSPECIFIED, 96)
        || in_v6(ip, Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96)
    {
        return Some(low());
    }
    if s[0] == 0x2002 {
        let o = ip.octets();
        return Some(Ipv4Addr::new(o[2], o[3], o[4], o[5]));
    }
    if s[0] == 0x2001 && s[1] == 0 {
        let o = ip.octets();
        return Some(Ipv4Addr::new(!o[12], !o[13], !o[14], !o[15]));
    }
    None
}

/// Whether an IPv6 address is globally reachable.
#[must_use]
pub fn is_global_ipv6(ip: Ipv6Addr) -> bool {
    // An embedded IPv4 address must itself be globally reachable, whatever the form.
    if let Some(v4) = embedded_ipv4(ip)
        && !is_global_ipv4(v4)
    {
        return false;
    }
    // IPv4-mapped and NAT64 (global when the embedded address is) are the only forms outside
    // the global unicast block that are accepted.
    if in_v6(ip, Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0, 0), 96)
        || in_v6(ip, Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96)
    {
        return true;
    }
    if !in_v6(ip, Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3) {
        return false;
    }
    !DENIED_V6_IN_GLOBAL
        .iter()
        .any(|&(net, prefix)| in_v6(ip, net, prefix))
}

/// Whether an address is globally reachable (HK-E6). An IPv4-mapped IPv6 address is judged as
/// the IPv4 address it names.
#[must_use]
pub fn is_globally_reachable(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => is_global_ipv4(v4),
        IpAddr::V6(v6) => is_global_ipv6(v6),
    }
}

/// Keep only the addresses the connector may use (HK-E5, HK-E6, HK-E7): globally reachable ones,
/// or ones inside `local_exceptions` (a connection's explicit private destinations).
/// IPv4-mapped forms are unmapped, duplicates dropped, at most [`MAX_VETTED_ADDRESSES`] kept.
///
/// # Errors
///
/// [`PolicyViolation::DeniedAddress`] when no address is left.
pub fn vet(
    addresses: &[IpAddr],
    local_exceptions: &[IpNet],
) -> Result<Vec<IpAddr>, PolicyViolation> {
    let mut seen = BTreeSet::new();
    let mut kept = Vec::new();
    for ip in addresses {
        let ip = ip.to_canonical();
        if kept.len() >= MAX_VETTED_ADDRESSES {
            break;
        }
        if (is_globally_reachable(ip) || local_exceptions.iter().any(|net| net.contains(&ip)))
            && seen.insert(ip)
        {
            kept.push(ip);
        }
    }
    if kept.is_empty() {
        Err(PolicyViolation::DeniedAddress)
    } else {
        Ok(kept)
    }
}

// ---- local exceptions (HK-E7) ----------------------------------------------------------------

/// The widest IPv4 local exception (prefix length) and the widest IPv6 one.
pub const MIN_LOCAL_EXCEPTION_PREFIX_V4: u8 = 16;
/// See [`MIN_LOCAL_EXCEPTION_PREFIX_V4`].
pub const MIN_LOCAL_EXCEPTION_PREFIX_V6: u8 = 48;

/// Refuse a local exception that is wider than `/16` (IPv4) or `/48` (IPv6), or whose first or
/// last address is globally reachable (so it can never switch off HK-E6 for public space;
/// `0.0.0.0/0` and `::/0` are refused by both rules).
///
/// # Errors
///
/// [`ConfigError::Invalid`].
pub fn validate_local_exception(net: &IpNet) -> Result<(), ConfigError> {
    let narrow_enough = match net {
        IpNet::V4(n) => n.prefix_len() >= MIN_LOCAL_EXCEPTION_PREFIX_V4,
        IpNet::V6(n) => n.prefix_len() >= MIN_LOCAL_EXCEPTION_PREFIX_V6,
    };
    if narrow_enough
        && !is_globally_reachable(net.network())
        && !is_globally_reachable(net.broadcast())
    {
        Ok(())
    } else {
        Err(ConfigError::Invalid("local exception"))
    }
}

/// Whether local exceptions may apply to the first request to `endpoint`: only for an IP-literal
/// host listed by the connection, or an exact (not wildcard) host name in the connection's own
/// list. A name matched by a wildcard or only by the global list never reaches a private address.
#[must_use]
pub fn allows_local_exceptions(endpoint: &Endpoint, connection_allow: &[AllowEntry]) -> bool {
    match endpoint.host() {
        Host::Ip(ip) => connection_allow.iter().any(|e| e.matches_ip(*ip)),
        Host::Name(name) => connection_allow
            .iter()
            .any(|e| matches!(&e.target, AllowTarget::Exact(n) if n == name)),
    }
}

// ---- allow list (HK-E2, HK-E4) --------------------------------------------------------------

/// What an allow-list entry matches.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AllowTarget {
    /// A host name, lowercase ASCII.
    Exact(String),
    /// `*.suffix`: one or more labels in front of the suffix.
    Suffix(String),
    /// An address or CIDR block, for IP-literal hosts only (HK-E4).
    Net(IpNet),
}

/// One allow-list entry: a target and the ports it covers (default 443).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowEntry {
    target: AllowTarget,
    ports: Vec<u16>,
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_domain(name: &str) -> bool {
    !name.is_empty() && name.len() <= 253 && name.split('.').all(valid_label)
}

impl AllowEntry {
    /// An entry for a host name (`api.example.com`) or a wildcard (`*.example.com`). Names are
    /// lowercase ASCII (an international name is written in its punycode form); an IP literal,
    /// a trailing dot and a wildcard over a single label (`*.com`) are refused.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when the pattern does not follow the grammar.
    pub fn host(pattern: &str) -> Result<Self, ConfigError> {
        let target = if let Some(suffix) = pattern.strip_prefix("*.") {
            if !valid_domain(suffix) || !suffix.contains('.') {
                return Err(ConfigError::Invalid("wildcard allow entry"));
            }
            AllowTarget::Suffix(suffix.to_owned())
        } else {
            if !valid_domain(pattern) {
                return Err(ConfigError::Invalid("allow entry host"));
            }
            // An all-numeric last label would make it an IP spelling in some parsers.
            if pattern
                .rsplit('.')
                .next()
                .is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()))
            {
                return Err(ConfigError::Invalid("allow entry host"));
            }
            AllowTarget::Exact(pattern.to_owned())
        };
        Ok(Self {
            target,
            ports: vec![443],
        })
    }

    /// An entry that lists an IP address or CIDR block explicitly (HK-E4). It makes IP-literal
    /// hosts inside the block eligible; the address must still be globally reachable unless the
    /// connection also lists it as a local exception.
    #[must_use]
    pub fn net(net: IpNet) -> Self {
        Self {
            target: AllowTarget::Net(net),
            ports: vec![443],
        }
    }

    /// Replace the ports (1 to 16 ports, none zero).
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] for an empty list, more than 16 ports or port 0.
    pub fn with_ports(mut self, ports: &[u16]) -> Result<Self, ConfigError> {
        if ports.is_empty() || ports.len() > 16 || ports.contains(&0) {
            return Err(ConfigError::Invalid("allow entry ports"));
        }
        self.ports = ports.to_vec();
        Ok(self)
    }

    fn matches_host(&self, host: &str) -> bool {
        match &self.target {
            AllowTarget::Exact(name) => name == host,
            AllowTarget::Suffix(suffix) => host
                .strip_suffix(suffix.as_str())
                .and_then(|rest| rest.strip_suffix('.'))
                .is_some_and(|prefix| !prefix.is_empty()),
            AllowTarget::Net(_) => false,
        }
    }

    fn matches_ip(&self, ip: IpAddr) -> bool {
        matches!(&self.target, AllowTarget::Net(net) if net.contains(&ip))
    }
}

/// Decide whether `endpoint` may be reached: the host (or literal address) and the port must
/// match an entry of `connection_allow`, or of `global_allow` for a name. Returns whether the
/// match came from the connection's own list (credentials go only to those hosts, HK-E19).
///
/// # Errors
///
/// [`PolicyViolation::HostNotAllowed`], [`PolicyViolation::PortNotAllowed`] or
/// [`PolicyViolation::IpLiteral`].
pub fn check_destination(
    endpoint: &Endpoint,
    connection_allow: &[AllowEntry],
    global_allow: &[AllowEntry],
) -> Result<bool, PolicyViolation> {
    let port = endpoint.port();
    let mut port_refused = false;
    match endpoint.host() {
        Host::Ip(ip) => {
            // Only the connection's own explicit address entries count (HK-E4).
            for entry in connection_allow.iter().filter(|e| e.matches_ip(*ip)) {
                if entry.ports.contains(&port) {
                    return Ok(true);
                }
                port_refused = true;
            }
            Err(if port_refused {
                PolicyViolation::PortNotAllowed
            } else {
                PolicyViolation::IpLiteral
            })
        }
        Host::Name(name) => {
            let mut matched_connection = false;
            let mut allowed = false;
            for (own, list) in [(true, connection_allow), (false, global_allow)] {
                for entry in list.iter().filter(|e| e.matches_host(name)) {
                    if entry.ports.contains(&port) {
                        allowed = true;
                        matched_connection |= own;
                    } else {
                        port_refused = true;
                    }
                }
            }
            if allowed {
                Ok(matched_connection)
            } else if port_refused {
                Err(PolicyViolation::PortNotAllowed)
            } else {
                Err(PolicyViolation::HostNotAllowed)
            }
        }
    }
}

// ---- URL checks (HK-E1, HK-E3, HK-E18) -------------------------------------------------------

/// A URL that passed [`check_url`]: the canonical endpoint, always `https`.
#[derive(Clone, PartialEq, Eq)]
pub struct CheckedUrl {
    endpoint: Endpoint,
}

impl fmt::Debug for CheckedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Scheme, host and port only: the path and query may carry data.
        write!(
            f,
            "CheckedUrl({})",
            crate::redact::LoggedUrl::new(&self.endpoint.url())
        )
    }
}

impl CheckedUrl {
    /// The checked endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Parse and check a complete URL (see [`check_url`]).
    ///
    /// # Errors
    ///
    /// As [`check_url`].
    pub fn parse(url: &str) -> Result<Self, PolicyViolation> {
        check_url(url)
    }
}

/// True when `segment` is `.` or `..` in any spelling a server may normalise.
fn is_dot_segment(segment: &str) -> bool {
    let lowered = segment.to_ascii_lowercase();
    let decoded = lowered.replace("%2e", ".");
    decoded == "." || decoded == ".."
}

fn map_channel_error(error: &ChannelError) -> PolicyViolation {
    match error {
        ChannelError::UnsupportedScheme(_) | ChannelError::PlaintextRemote => {
            PolicyViolation::SchemeNotAllowed
        }
        ChannelError::UserInfo => PolicyViolation::UserinfoInUrl,
        _ => PolicyViolation::InvalidUrl,
    }
}

/// Check a final URL (after interpolation, HK-E3): `https` only, at most 2048 bytes, no user
/// information, no fragment, a non-empty canonical host, no dot segments (raw or
/// percent-encoded) and no encoded NUL or backslash in the path. The host forms the strict
/// parser refuses (decimal, octal, hex and short IPv4, a trailing dot, an IPv6 zone, non-ASCII)
/// fail here as [`PolicyViolation::InvalidUrl`].
///
/// # Errors
///
/// A [`PolicyViolation`].
pub fn check_url(url: &str) -> Result<CheckedUrl, PolicyViolation> {
    let endpoint = EndpointPolicy::check_http(url, false).map_err(|e| map_channel_error(&e))?;
    if endpoint.scheme() != Scheme::Https {
        // `http` to a literal loopback address passes the channel check; it is not enough here.
        return Err(PolicyViolation::SchemeNotAllowed);
    }
    let path_and_query = endpoint.path_and_query();
    let (path, _query) = path_and_query
        .split_once('?')
        .unwrap_or((path_and_query, ""));
    let lowered = path.to_ascii_lowercase();
    if lowered.contains("%00") || lowered.contains("%5c") || lowered.contains("%2f") {
        return Err(PolicyViolation::InvalidUrl);
    }
    if path.split('/').any(is_dot_segment) {
        return Err(PolicyViolation::InvalidUrl);
    }
    Ok(CheckedUrl { endpoint })
}

/// Percent-encode one URL component: everything except the unreserved characters
/// (`A-Z a-z 0-9 - . _ ~`) becomes `%XX`. So `/`, `?`, `#`, `@`, `%` and space can never change
/// the structure of the URL.
pub(crate) fn percent_encode(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Builds a URL from parts (HK-E18): every interpolated value is encoded as exactly one path
/// segment or one query value, and the result passes [`check_url`]. A value that would need an
/// encoded slash (`%2F`) or backslash, or that is `.`, `..` or empty, is refused instead of being
/// passed on, so no value can reach a different path.
///
/// ```
/// use reyin_hooks::egress::UrlBuilder;
///
/// let url = UrlBuilder::new("api.example.com")
///     .path_segment("orders")
///     .path_segment("x?y#z@evil")
///     .query_pair("status", "a&b=c")
///     .build()
///     .unwrap();
/// assert_eq!(
///     url.endpoint().path_and_query(),
///     "/orders/x%3Fy%23z%40evil?status=a%26b%3Dc"
/// );
/// ```
#[derive(Clone, Debug)]
pub struct UrlBuilder {
    host: String,
    port: Option<u16>,
    segments: Vec<String>,
    query: Vec<(String, String)>,
    refused: bool,
}

impl UrlBuilder {
    /// Start a URL for `host` (a name or a literal address; the check runs in
    /// [`UrlBuilder::build`]).
    #[must_use]
    pub fn new(host: &str) -> Self {
        Self {
            host: host.to_owned(),
            port: None,
            segments: Vec::new(),
            query: Vec::new(),
            refused: false,
        }
    }

    /// Set the port (default 443).
    #[must_use]
    pub fn port(mut self, port: u16) -> Self {
        self.port = Some(port);
        self
    }

    /// Append one path segment. An empty segment, `.` and `..` are refused when the URL is
    /// built (a value that is one of them could change the path).
    #[must_use]
    pub fn path_segment(mut self, segment: &str) -> Self {
        if segment.is_empty() || segment == "." || segment == ".." {
            self.refused = true;
        }
        self.segments.push(percent_encode(segment));
        self
    }

    /// Append one query parameter; name and value are encoded separately.
    #[must_use]
    pub fn query_pair(mut self, name: &str, value: &str) -> Self {
        self.query
            .push((percent_encode(name), percent_encode(value)));
        self
    }

    /// Build and check the URL.
    ///
    /// # Errors
    ///
    /// [`PolicyViolation::InvalidUrl`] for a refused segment or anything [`check_url`] refuses.
    pub fn build(self) -> Result<CheckedUrl, PolicyViolation> {
        // The host is a bare name or literal: nothing that could start a path, query,
        // fragment or user information.
        let host_ok = !self.host.is_empty()
            && self.host.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
            });
        if self.refused || !host_ok {
            return Err(PolicyViolation::InvalidUrl);
        }
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host
        };
        let mut url = format!("https://{host}");
        if let Some(port) = self.port {
            url.push_str(&format!(":{port}"));
        }
        if self.segments.is_empty() {
            url.push('/');
        }
        for segment in &self.segments {
            url.push('/');
            url.push_str(segment);
        }
        for (index, (name, value)) in self.query.iter().enumerate() {
            url.push(if index == 0 { '?' } else { '&' });
            url.push_str(name);
            url.push('=');
            url.push_str(value);
        }
        check_url(&url)
    }
}

// ---- resolver (HK-E5, HK-E26) -----------------------------------------------------------------

/// The host's name resolver. The client calls it once per connection attempt and vets the
/// answer; a test supplies a stub.
pub trait Resolver: Send + Sync {
    /// Resolve `host` to addresses. No caching is required (and none is wanted by the client).
    fn resolve<'a>(&'a self, host: &'a str) -> BoxFuture<'a, std::io::Result<Vec<IpAddr>>>;
}

/// The operating-system resolver (`getaddrinfo` through tokio). It reads no proxy setting.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve<'a>(&'a self, host: &'a str) -> BoxFuture<'a, std::io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            let found = tokio::net::lookup_host((host, 0)).await?;
            Ok(found.map(|a: SocketAddr| a.ip()).collect())
        })
    }
}

/// Why a vetted resolution failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// The policy refused every address.
    Policy(PolicyViolation),
    /// The resolver failed or returned nothing.
    Failed,
}

/// A resolver that returns only vetted addresses (the first half of pinning, HK-E5).
#[derive(Clone)]
pub struct VettingResolver {
    inner: Arc<dyn Resolver>,
}

impl fmt::Debug for VettingResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VettingResolver")
    }
}

impl VettingResolver {
    /// Wrap a resolver.
    #[must_use]
    pub fn new(inner: Arc<dyn Resolver>) -> Self {
        Self { inner }
    }

    /// Resolve `host` once and return the vetted addresses.
    ///
    /// # Errors
    ///
    /// [`ResolveError`].
    pub async fn resolve_vetted(
        &self,
        host: &Host,
        local_exceptions: &[IpNet],
    ) -> Result<Vec<IpAddr>, ResolveError> {
        let answer = match host {
            // A literal needs no lookup; it is vetted like any answer.
            Host::Ip(ip) => vec![*ip],
            Host::Name(name) => self
                .inner
                .resolve(name)
                .await
                .map_err(|_| ResolveError::Failed)?,
        };
        if answer.is_empty() {
            return Err(ResolveError::Failed);
        }
        vet(&answer, local_exceptions).map_err(ResolveError::Policy)
    }
}

#[cfg(test)]
mod tests;
