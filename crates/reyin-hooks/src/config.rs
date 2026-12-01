//! Outbound configuration: loading connection egress settings and rejecting proxy keys.
//!
//! There is no proxy in this version (HK-E11). A configuration that carries a proxy key, at
//! any depth and in any spelling that contains the word `proxy`, is refused at load time
//! instead of being ignored, so nobody believes traffic goes through one.

use std::net::IpAddr;
use std::str::FromStr;

use ipnet::IpNet;
use reyin_model::ErrorCode;
use serde_json::Value;

use crate::client::{ConnectionEgress, RedirectPolicy};
use crate::egress::AllowEntry;
use crate::types::ConnectionId;

/// Why an egress configuration was refused. Fixed sentences: never the offending text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The configuration contains a proxy key; proxies are not supported (HK-E11).
    #[error("proxy settings are not supported: remove the proxy key")]
    ProxyKeyRejected,
    /// A key this version does not know.
    #[error("unknown configuration key")]
    UnknownKey,
    /// A value is out of range or malformed (names the kind of value, never the value).
    #[error("invalid configuration value ({0})")]
    Invalid(&'static str),
}

impl ConfigError {
    /// The registry code, `E_HOOK_CONFIG`.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        ErrorCode::EHookConfig
    }
}

/// Refuse any key containing `proxy` (ASCII case-insensitive), at any depth.
///
/// # Errors
///
/// [`ConfigError::ProxyKeyRejected`].
pub fn reject_proxy_keys(value: &Value) -> Result<(), ConfigError> {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                if key.to_ascii_lowercase().contains("proxy") {
                    return Err(ConfigError::ProxyKeyRejected);
                }
                reject_proxy_keys(inner)?;
            }
            Ok(())
        }
        Value::Array(items) => items.iter().try_for_each(reject_proxy_keys),
        _ => Ok(()),
    }
}

fn parse_net(text: &str) -> Result<IpNet, ConfigError> {
    if let Ok(net) = IpNet::from_str(text) {
        return Ok(net);
    }
    IpAddr::from_str(text)
        .map(IpNet::from)
        .map_err(|_| ConfigError::Invalid("address or network"))
}

fn parse_ports(value: &Value) -> Result<Vec<u16>, ConfigError> {
    value
        .as_array()
        .ok_or(ConfigError::Invalid("ports"))?
        .iter()
        .map(|p| {
            p.as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .ok_or(ConfigError::Invalid("port"))
        })
        .collect()
}

fn parse_allow_entry(value: &Value) -> Result<AllowEntry, ConfigError> {
    match value {
        Value::String(text) => parse_allow_text(text),
        Value::Object(map) => {
            let mut entry = None;
            let mut ports = None;
            if map.contains_key("host") && map.contains_key("net") {
                return Err(ConfigError::Invalid("allow entry"));
            }
            for (key, inner) in map {
                match key.as_str() {
                    "host" => {
                        let text = inner.as_str().ok_or(ConfigError::Invalid("host"))?;
                        entry = Some(AllowEntry::host(text)?);
                    }
                    "net" => {
                        let text = inner.as_str().ok_or(ConfigError::Invalid("net"))?;
                        entry = Some(AllowEntry::net(parse_net(text)?));
                    }
                    "ports" => ports = Some(parse_ports(inner)?),
                    _ => return Err(ConfigError::UnknownKey),
                }
            }
            let entry = entry.ok_or(ConfigError::Invalid("allow entry"))?;
            match ports {
                Some(ports) => entry.with_ports(&ports),
                None => Ok(entry),
            }
        }
        _ => Err(ConfigError::Invalid("allow entry")),
    }
}

fn parse_allow_text(text: &str) -> Result<AllowEntry, ConfigError> {
    if text.contains('/') || text.parse::<IpAddr>().is_ok() {
        Ok(AllowEntry::net(parse_net(text)?))
    } else {
        AllowEntry::host(text)
    }
}

/// Parse the egress settings of one connection from JSON:
/// `{ "allow": [...], "local_exceptions": [...], "redirects": 0..=3 }`. An allow entry is a
/// string (a host, `*.suffix`, an address or a CIDR) or `{ "host" | "net", "ports": [...] }`.
/// The credential slot is not read from here: it comes from the preset and is attached with
/// [`ConnectionEgress::with_auth`].
///
/// # Errors
///
/// [`ConfigError`]; a proxy key anywhere is [`ConfigError::ProxyKeyRejected`].
pub fn parse_connection_egress(
    id: ConnectionId,
    value: &Value,
) -> Result<ConnectionEgress, ConfigError> {
    reject_proxy_keys(value)?;
    let map = value
        .as_object()
        .ok_or(ConfigError::Invalid("connection"))?;
    let mut out = ConnectionEgress::new(id);
    for (key, inner) in map {
        match key.as_str() {
            "allow" => {
                let items = inner.as_array().ok_or(ConfigError::Invalid("allow"))?;
                if items.len() > 64 {
                    return Err(ConfigError::Invalid("allow"));
                }
                out.allow = items
                    .iter()
                    .map(parse_allow_entry)
                    .collect::<Result<_, _>>()?;
            }
            "local_exceptions" => {
                let items = inner
                    .as_array()
                    .ok_or(ConfigError::Invalid("local_exceptions"))?;
                if items.len() > 64 {
                    return Err(ConfigError::Invalid("local_exceptions"));
                }
                out.local_exceptions = items
                    .iter()
                    .map(|v| parse_net(v.as_str().ok_or(ConfigError::Invalid("address"))?))
                    .collect::<Result<Vec<_>, _>>()?;
                out.local_exceptions
                    .iter()
                    .try_for_each(crate::egress::validate_local_exception)?;
            }
            "redirects" => {
                let hops = inner
                    .as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .filter(|n| *n <= RedirectPolicy::MAX_HOPS)
                    .ok_or(ConfigError::Invalid("redirects"))?;
                out.redirects = if hops == 0 {
                    RedirectPolicy::Off
                } else {
                    RedirectPolicy::Follow { max_hops: hops }
                };
            }
            _ => return Err(ConfigError::UnknownKey),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn id() -> ConnectionId {
        ConnectionId::parse("shop").unwrap()
    }

    #[test]
    fn proxy_key_rejected() {
        for key in [
            "proxy",
            "Proxy",
            "http_proxy",
            "HTTPS_PROXY",
            "all_proxy",
            "no_proxy",
            "proxy_url",
            "web-proxy",
        ] {
            let top = json!({ key: "http://127.0.0.1:3128" });
            assert_eq!(
                parse_connection_egress(id(), &top).unwrap_err(),
                ConfigError::ProxyKeyRejected,
                "{key}"
            );
            let nested = json!({ "allow": [{ "host": "a.example.com", key: 1 }] });
            assert_eq!(
                parse_connection_egress(id(), &nested).unwrap_err(),
                ConfigError::ProxyKeyRejected,
                "{key} nested"
            );
        }
        assert_eq!(ConfigError::ProxyKeyRejected.code(), ErrorCode::EHookConfig);
    }

    #[test]
    fn valid_config_parses_and_unknown_keys_fail() {
        let ok = json!({
            "allow": ["api.example.com", "*.example.org", {"host": "x.example.com", "ports": [8443]}, "203.0.113.0/24"],
            "local_exceptions": ["10.1.2.3", "192.168.0.0/16"],
            "redirects": 2
        });
        let parsed = parse_connection_egress(id(), &ok).unwrap();
        assert_eq!(parsed.allow.len(), 4);
        assert_eq!(parsed.redirects, RedirectPolicy::Follow { max_hops: 2 });
        assert_eq!(
            parse_connection_egress(id(), &json!({"retries": 3})).unwrap_err(),
            ConfigError::UnknownKey
        );
        assert!(parse_connection_egress(id(), &json!({"redirects": 4})).is_err());
        for wide in [
            "0.0.0.0/0",
            "::/0",
            "10.0.0.0/8",
            "8.8.8.0/24",
            "fc00::/7",
            "2606:4700::/32",
        ] {
            assert!(
                parse_connection_egress(id(), &json!({"local_exceptions": [wide]})).is_err(),
                "{wide}"
            );
        }
        assert!(
            parse_connection_egress(
                id(),
                &json!({"allow": [{"host": "a.example.com", "net": "10.0.0.1"}]})
            )
            .is_err()
        );
        assert!(parse_connection_egress(id(), &json!({"allow": ["*.com"]})).is_err());
        assert!(parse_connection_egress(id(), &json!({"allow": ["Exa mple.com"]})).is_err());
        assert!(
            parse_connection_egress(
                id(),
                &json!({"allow": [{"host": "a.example.com", "ports": [0]}]})
            )
            .is_err()
        );
    }
}
