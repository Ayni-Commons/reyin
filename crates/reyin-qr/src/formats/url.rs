//! URL payloads (RFC 3986).

use crate::payload::{FieldIssue, Payload};
pub(crate) fn serialize(url: &str) -> String {
    // Normalizing through the url crate punycodes IDN hosts; if the input does not
    // parse, return it as typed (validation flags it).
    match url::Url::parse(url) {
        Ok(parsed) => parsed.to_string(),
        Err(_) => url.to_string(),
    }
}

pub(crate) fn check(url: &str) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    match url::Url::parse(url) {
        Ok(parsed) => {
            let scheme = parsed.scheme();
            if scheme == "http" {
                issues.push(FieldIssue::warning(
                    "url",
                    "http URLs are not encrypted; prefer https",
                ));
            } else if scheme != "https" {
                issues.push(FieldIssue::warning(
                    "url",
                    format!("unusual URL scheme {scheme:?} for a QR code"),
                ));
            }
            if parsed.host_str().is_none() {
                issues.push(FieldIssue::error("url", "URL has no host"));
            }
        }
        Err(e) => issues.push(FieldIssue::error("url", format!("invalid URL: {e}"))),
    }
    issues
}

pub(crate) fn parse(s: &str) -> Option<Payload> {
    url::Url::parse(s).ok()?;
    Some(Payload::Url { url: s.to_string() })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::payload::Severity;

    #[test]
    fn idn_host_is_punycoded() {
        let payload = Payload::Url {
            url: "https://münchen.de/path".into(),
        };
        assert_eq!(payload.serialize(), "https://xn--mnchen-3ya.de/path");
    }

    #[test]
    fn http_warns() {
        let payload = Payload::Url {
            url: "http://example.com".into(),
        };
        let issues = payload.validate();
        assert!(
            issues
                .iter()
                .any(|i| i.field == "url" && i.severity == Severity::Warning)
        );
    }

    #[test]
    fn invalid_url_errors() {
        let payload = Payload::Url {
            url: "not a url".into(),
        };
        assert!(
            payload
                .validate()
                .iter()
                .any(|i| i.field == "url" && i.severity == Severity::Error)
        );
    }

    #[test]
    fn parse_round_trip() {
        let s = "https://example.com/labels?a=1&b=2";
        assert_eq!(Payload::parse(s), Some(Payload::Url { url: s.into() }));
    }
}
