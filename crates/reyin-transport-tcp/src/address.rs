//! Parsing and formatting of `tcp:` device addresses.

use std::io;

use reyin_model::transport::TransportError;

/// Split the address field of a TCP [`reyin_model::transport::DeviceAddress`] into
/// host and optional port.
///
/// Accepted forms: `host`, `host:port`, `[ipv6]` and `[ipv6]:port`. An unbracketed
/// IPv6 literal with more than one colon is treated as a host without a port.
pub(crate) fn parse_address(address: &str) -> Result<(String, Option<u16>), TransportError> {
    let rest = address
        .strip_prefix("tcp:")
        .unwrap_or(address)
        .trim()
        .to_string();
    if rest.is_empty() {
        return Err(invalid("TCP address is empty"));
    }

    if let Some(inner) = rest.strip_prefix('[') {
        let (host, after) = inner
            .split_once(']')
            .ok_or_else(|| invalid("unterminated bracketed IPv6 host"))?;
        validate_host(host)?;
        let port = match after {
            "" => None,
            suffix => {
                let digits = suffix
                    .strip_prefix(':')
                    .ok_or_else(|| invalid("unexpected text after bracketed host"))?;
                Some(parse_port(digits)?)
            }
        };
        return Ok((host.to_string(), port));
    }

    match rest.rsplit_once(':') {
        // Exactly one colon: a port must be present and numeric.
        Some((host, digits)) if rest.matches(':').count() == 1 => {
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid("TCP port is not a number in 0..=65535"));
            }
            validate_host(host)?;
            Ok((host.to_string(), Some(parse_port(digits)?)))
        }
        // No port (plain host, or IPv6 literal without brackets).
        _ => {
            validate_host(&rest)?;
            Ok((rest, None))
        }
    }
}

/// Render a host and port the way [`parse_address`] accepts.
pub(crate) fn format_address(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn parse_port(digits: &str) -> Result<u16, TransportError> {
    let port: u16 = digits
        .parse()
        .map_err(|_| invalid("TCP port is not a number in 0..=65535"))?;
    if port == 0 {
        return Err(invalid("TCP port 0 is not a valid destination"));
    }
    Ok(port)
}

fn validate_host(host: &str) -> Result<(), TransportError> {
    if host.is_empty() {
        return Err(invalid("TCP host is empty"));
    }
    if host.bytes().any(|b| b.is_ascii_control()) {
        return Err(invalid("TCP host contains control characters"));
    }
    Ok(())
}

fn invalid(message: &str) -> TransportError {
    TransportError::Io(io::Error::new(io::ErrorKind::InvalidInput, message))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn parses_host_with_and_without_port() {
        assert_eq!(
            parse_address("10.0.0.5:9100").unwrap(),
            ("10.0.0.5".to_string(), Some(9100))
        );
        assert_eq!(
            parse_address("printer.local").unwrap(),
            ("printer.local".to_string(), None)
        );
        assert_eq!(
            parse_address("tcp:printer.local:9101").unwrap(),
            ("printer.local".to_string(), Some(9101))
        );
    }

    #[test]
    fn parses_bracketed_ipv6() {
        assert_eq!(
            parse_address("[fe80::1]:9100").unwrap(),
            ("fe80::1".to_string(), Some(9100))
        );
        assert_eq!(
            parse_address("[fe80::1]").unwrap(),
            ("fe80::1".to_string(), None)
        );
        assert_eq!(
            parse_address("fe80::1").unwrap(),
            ("fe80::1".to_string(), None)
        );
    }

    #[test]
    fn rejects_malformed_addresses() {
        for bad in [
            "",
            "   ",
            ":9100",
            "host:0",
            "host:65536",
            "host:notaport",
            "host:9100junk",
            "[fe80::1",
            "[fe80::1]9100",
            "ho\u{7f}st",
        ] {
            assert!(
                parse_address(bad).is_err(),
                "expected parse failure for {bad:?}"
            );
        }
    }

    #[test]
    fn format_round_trips_through_parse() {
        for (host, port, rendered) in [
            ("10.0.0.5", 9100, "10.0.0.5:9100"),
            ("printer.local", 9100, "printer.local:9100"),
            ("fe80::1", 9100, "[fe80::1]:9100"),
        ] {
            assert_eq!(format_address(host, port), rendered);
            assert_eq!(
                parse_address(rendered).unwrap(),
                (host.to_string(), Some(port))
            );
        }
    }
}
