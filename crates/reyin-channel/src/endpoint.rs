//! The endpoint policy: strict parsing of the URLs and addresses a caller supplies.
//!
//! Endpoint text can be attacker-controlled (a scanned pairing URI, a host
//! application setting, a configuration file). The policy therefore never
//! forwards the caller's text to a connector. It parses the text itself with a
//! small, strict grammar, decides, and returns an [`Endpoint`] whose canonical
//! URL is the only thing a connector may use. That removes parser differentials
//! (the policy and the connector disagreeing on which host is meant).
//!
//! Rules (network deployment CH-2):
//!
//! - the scheme is on an allow list (`wss`/`https` always, `ws`/`http` only at
//!   a literal loopback address); the scheme is matched ASCII case-insensitively;
//! - the whole text is ASCII, with no control character, space or backslash;
//! - there is no user information and no fragment;
//! - the host is a domain name in its ASCII (punycode) form, a canonical dotted
//!   IPv4 literal or a bracketed IPv6 literal; legacy numeric spellings
//!   (`127.1`, `0x7f.1`, `2130706433`, leading zeros), percent escapes, a
//!   trailing dot and an empty label are refused;
//! - the port is a plain decimal number from 1 to 65535;
//! - plaintext is allowed only when the host is a *literal* address that is
//!   loopback after IPv4-mapped IPv6 forms are unmapped. The name `localhost`
//!   is not an address and is refused; the policy never resolves a name.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;

use rustls_pki_types::ServerName;

use crate::error::ChannelError;

/// The longest endpoint text the policy looks at.
pub const MAX_ENDPOINT_BYTES: usize = 2048;

/// A URL scheme the policy knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    /// WebSocket over plaintext TCP (loopback only).
    Ws,
    /// WebSocket over TLS.
    Wss,
    /// HTTP over plaintext TCP (loopback only).
    Http,
    /// HTTP over TLS.
    Https,
}

impl Scheme {
    /// The lowercase scheme text.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ws => "ws",
            Self::Wss => "wss",
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    /// Whether the scheme runs over TLS.
    pub const fn is_tls(self) -> bool {
        matches!(self, Self::Wss | Self::Https)
    }

    const fn default_port(self) -> u16 {
        match self {
            Self::Ws | Self::Http => 80,
            Self::Wss | Self::Https => 443,
        }
    }
}

/// The host of an endpoint, in canonical form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    /// A domain name: lowercase ASCII, no trailing dot.
    Name(String),
    /// A literal address (IPv4-mapped IPv6 forms are unmapped).
    Ip(IpAddr),
}

/// A checked endpoint. Its fields are canonical; [`Endpoint::url`] is the text a
/// connector must use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    scheme: Scheme,
    host: Host,
    port: u16,
    path_and_query: String,
}

impl Endpoint {
    /// The scheme.
    pub const fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// The canonical host.
    pub const fn host(&self) -> &Host {
        &self.host
    }

    /// The port (explicit, defaulted from the scheme when the text had none).
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// The path and query, starting with `/`.
    pub fn path_and_query(&self) -> &str {
        &self.path_and_query
    }

    /// Whether the connection runs over TLS.
    pub const fn is_tls(&self) -> bool {
        self.scheme.is_tls()
    }

    /// Whether the host is a literal loopback address.
    pub fn is_loopback(&self) -> bool {
        matches!(&self.host, Host::Ip(ip) if ip.is_loopback())
    }

    /// The host as it appears in a URL authority (IPv6 in brackets).
    pub fn host_text(&self) -> String {
        match &self.host {
            Host::Name(name) => name.clone(),
            Host::Ip(IpAddr::V4(ip)) => ip.to_string(),
            Host::Ip(IpAddr::V6(ip)) => format!("[{ip}]"),
        }
    }

    /// `host:port`, ready for a socket call.
    pub fn authority(&self) -> String {
        format!("{}:{}", self.host_text(), self.port)
    }

    /// The canonical URL: the only text a connector may be given.
    pub fn url(&self) -> String {
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.authority(),
            self.path_and_query
        )
    }

    /// The TLS server name (also the server name indication) for this endpoint.
    pub fn server_name(&self) -> Result<ServerName<'static>, ChannelError> {
        match &self.host {
            Host::Ip(ip) => Ok(ServerName::IpAddress((*ip).into())),
            Host::Name(name) => ServerName::try_from(name.clone())
                .map_err(|_| ChannelError::BadHost("not a valid TLS server name")),
        }
    }
}

/// The endpoint policy (stateless; every function is a pure check).
#[derive(Clone, Copy, Debug)]
pub struct EndpointPolicy;

impl EndpointPolicy {
    /// Check a WebSocket URL: `wss`, or `ws` at a literal loopback address.
    ///
    /// `pinned` states that the caller holds a certificate pin for this URL; a
    /// pin never combines with a plaintext URL, so `ws` with a pin is an error
    /// even at a loopback address.
    pub fn check_websocket(url: &str, pinned: bool) -> Result<Endpoint, ChannelError> {
        let endpoint = parse(url)?;
        if !matches!(endpoint.scheme, Scheme::Ws | Scheme::Wss) {
            return Err(ChannelError::UnsupportedScheme("expected ws or wss"));
        }
        Self::decide(endpoint, pinned)
    }

    /// Check an HTTP URL: `https`, or `http` at a literal loopback address.
    pub fn check_http(url: &str, pinned: bool) -> Result<Endpoint, ChannelError> {
        let endpoint = parse(url)?;
        if !matches!(endpoint.scheme, Scheme::Http | Scheme::Https) {
            return Err(ChannelError::UnsupportedScheme("expected http or https"));
        }
        Self::decide(endpoint, pinned)
    }

    fn decide(endpoint: Endpoint, pinned: bool) -> Result<Endpoint, ChannelError> {
        if endpoint.is_tls() {
            return Ok(endpoint);
        }
        if pinned {
            return Err(ChannelError::PinWithPlaintext);
        }
        if endpoint.is_loopback() {
            Ok(endpoint)
        } else {
            Err(ChannelError::PlaintextRemote)
        }
    }

    /// Check a listener address. A loopback address needs nothing more; any
    /// other address (including the wildcards `0.0.0.0` and `::`) is allowed
    /// only when `tls_configured` is true (CH-11).
    pub fn check_bind(address: SocketAddr, tls_configured: bool) -> Result<(), ChannelError> {
        if canonical_ip(address.ip()).is_loopback() || tls_configured {
            Ok(())
        } else {
            Err(ChannelError::PlaintextRemote)
        }
    }

    /// [`EndpointPolicy::check_bind`] for address text (a literal `ip:port` only,
    /// never a name).
    pub fn check_bind_text(text: &str, tls_configured: bool) -> Result<SocketAddr, ChannelError> {
        if text.len() > MAX_ENDPOINT_BYTES || !text.is_ascii() {
            return Err(ChannelError::Malformed("bind address"));
        }
        let address = SocketAddr::from_str(text)
            .map_err(|_| ChannelError::Malformed("bind address is not a literal ip:port"))?;
        Self::check_bind(address, tls_configured)?;
        Ok(address)
    }
}

/// Unmap an IPv4-mapped IPv6 address to IPv4; every other address is unchanged.
fn canonical_ip(ip: IpAddr) -> IpAddr {
    crate::destination::unmap_v4(ip)
}

/// Parse the endpoint text with the strict grammar of the module docs. Does not
/// decide plaintext policy.
fn parse(url: &str) -> Result<Endpoint, ChannelError> {
    if url.len() > MAX_ENDPOINT_BYTES {
        return Err(ChannelError::Malformed("too long"));
    }
    if !url.is_ascii() {
        return Err(ChannelError::BadHost(
            "non-ASCII text (use the punycode form of an international name)",
        ));
    }
    if url
        .bytes()
        .any(|byte| byte <= 0x20 || byte == 0x7f || byte == b'\\')
    {
        return Err(ChannelError::Malformed(
            "control character, space or backslash",
        ));
    }
    let Some((scheme_text, rest)) = url.split_once("://") else {
        return Err(ChannelError::Malformed("no scheme separator"));
    };
    let scheme = scheme_from(scheme_text)?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    if tail.contains('#') {
        return Err(ChannelError::Malformed("fragment"));
    }
    if authority.contains('@') {
        return Err(ChannelError::UserInfo);
    }
    if authority.is_empty() {
        return Err(ChannelError::Malformed("empty authority"));
    }
    let (host_text, port_text) = split_authority(authority)?;
    let host = parse_host(host_text)?;
    let port = match port_text {
        Some(text) => parse_port(text)?,
        None => scheme.default_port(),
    };
    let path_and_query = if tail.is_empty() {
        "/".to_string()
    } else if tail.starts_with('?') {
        format!("/{tail}")
    } else {
        tail.to_string()
    };
    Ok(Endpoint {
        scheme,
        host,
        port,
        path_and_query,
    })
}

fn scheme_from(text: &str) -> Result<Scheme, ChannelError> {
    match text.to_ascii_lowercase().as_str() {
        "ws" => Ok(Scheme::Ws),
        "wss" => Ok(Scheme::Wss),
        "http" => Ok(Scheme::Http),
        "https" => Ok(Scheme::Https),
        _ => Err(ChannelError::UnsupportedScheme(
            "only ws, wss, http and https are known",
        )),
    }
}

/// Split `host[:port]` or `[v6][:port]`; the host part keeps its brackets.
fn split_authority(authority: &str) -> Result<(&str, Option<&str>), ChannelError> {
    if authority.starts_with('[') {
        let Some(close) = authority.find(']') else {
            return Err(ChannelError::BadHost("unterminated IPv6 literal"));
        };
        let host = &authority[..=close];
        let after = &authority[close + 1..];
        return match after {
            "" => Ok((host, None)),
            _ => match after.strip_prefix(':') {
                Some(port) => Ok((host, Some(port))),
                None => Err(ChannelError::Malformed("text after the IPv6 literal")),
            },
        };
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => {
            if host.contains(':') {
                return Err(ChannelError::BadHost("IPv6 literals need brackets"));
            }
            Ok((host, Some(port)))
        }
        None => Ok((authority, None)),
    }
}

fn parse_port(text: &str) -> Result<u16, ChannelError> {
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ChannelError::BadPort);
    }
    let port: u16 = text.parse().map_err(|_| ChannelError::BadPort)?;
    // Canonical decimal only: no leading zeros; port 0 is not connectable.
    if port == 0 || port.to_string() != text {
        return Err(ChannelError::BadPort);
    }
    Ok(port)
}

fn parse_host(text: &str) -> Result<Host, ChannelError> {
    if let Some(inner) = text.strip_prefix('[') {
        let inner = inner
            .strip_suffix(']')
            .ok_or(ChannelError::BadHost("unterminated IPv6 literal"))?;
        // `Ipv6Addr::from_str` is strict: no zone id, no embedded spaces.
        let address =
            Ipv6Addr::from_str(inner).map_err(|_| ChannelError::BadHost("not an IPv6 literal"))?;
        return Ok(Host::Ip(canonical_ip(IpAddr::V6(address))));
    }
    if text.is_empty() {
        return Err(ChannelError::BadHost("empty host"));
    }
    // `Ipv4Addr::from_str` accepts only four canonical decimal parts.
    if let Ok(address) = Ipv4Addr::from_str(text) {
        return Ok(Host::Ip(IpAddr::V4(address)));
    }
    if text.len() > 253 {
        return Err(ChannelError::BadHost("name too long"));
    }
    let mut last_label = "";
    for label in text.split('.') {
        validate_label(label)?;
        last_label = label;
    }
    // A last label that is a number (decimal or `0x` hex) is a legacy IPv4
    // spelling such as `127.1` or `0x7f.0.0.1`: other parsers would read it as an
    // address, so it is refused rather than guessed.
    let lower_last = last_label.to_ascii_lowercase();
    if lower_last.bytes().all(|byte| byte.is_ascii_digit()) || lower_last.starts_with("0x") {
        return Err(ChannelError::BadHost("numeric host spelling"));
    }
    Ok(Host::Name(text.to_ascii_lowercase()))
}

fn validate_label(label: &str) -> Result<(), ChannelError> {
    if label.is_empty() {
        return Err(ChannelError::BadHost("empty label or trailing dot"));
    }
    if label.len() > 63 {
        return Err(ChannelError::BadHost("label too long"));
    }
    if label.starts_with('-') || label.ends_with('-') {
        return Err(ChannelError::BadHost("label starts or ends with a hyphen"));
    }
    if !label
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(ChannelError::BadHost("character not allowed in a name"));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn canonical_url_is_rebuilt_from_parts() {
        let endpoint =
            EndpointPolicy::check_websocket("WSS://Hub.Example:8443?x=1", false).unwrap();
        assert_eq!(endpoint.url(), "wss://hub.example:8443/?x=1");
        let endpoint = EndpointPolicy::check_websocket("ws://[::1]/sync", false).unwrap();
        assert_eq!(endpoint.url(), "ws://[::1]:80/sync");
        let endpoint =
            EndpointPolicy::check_websocket("ws://[::ffff:127.0.0.1]:9/", false).unwrap();
        assert_eq!(endpoint.url(), "ws://127.0.0.1:9/");
    }

    #[test]
    fn default_ports_follow_the_scheme() {
        assert_eq!(
            EndpointPolicy::check_http("https://example.com/a", false)
                .unwrap()
                .port(),
            443
        );
        assert_eq!(
            EndpointPolicy::check_http("http://127.0.0.1/a", false)
                .unwrap()
                .port(),
            80
        );
    }

    #[test]
    fn bind_policy() {
        let loopback: SocketAddr = "127.0.0.1:0".parse().unwrap();
        assert!(EndpointPolicy::check_bind(loopback, false).is_ok());
        let wildcard: SocketAddr = "0.0.0.0:631".parse().unwrap();
        assert!(EndpointPolicy::check_bind(wildcard, false).is_err());
        assert!(EndpointPolicy::check_bind(wildcard, true).is_ok());
        let mapped: SocketAddr = "[::ffff:127.0.0.1]:631".parse().unwrap();
        assert!(EndpointPolicy::check_bind(mapped, false).is_ok());
        let mapped: SocketAddr = "[::ffff:10.0.0.1]:631".parse().unwrap();
        assert!(EndpointPolicy::check_bind(mapped, false).is_err());
        assert!(EndpointPolicy::check_bind_text("localhost:631", false).is_err());
    }
}
