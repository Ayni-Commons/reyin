//! App store payloads.
//!
//! A QR code holds one string, so serialization emits the fallback (smart) URL; the
//! store IDs are metadata for labels that carry one code per store (see
//! `docs/standards/qr-payload-formats.md`).

use crate::payload::FieldIssue;

pub(crate) fn serialize(
    _ios: Option<&String>,
    _android: Option<&String>,
    fallback: &str,
) -> String {
    fallback.to_string()
}

pub(crate) fn check(
    ios: Option<&String>,
    android: Option<&String>,
    fallback: &str,
) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    match url::Url::parse(fallback) {
        Ok(parsed) => {
            if parsed.scheme() != "https" {
                issues.push(FieldIssue::warning(
                    "appstore.fallback",
                    "smart URLs should be https",
                ));
            }
        }
        Err(e) => issues.push(FieldIssue::error(
            "appstore.fallback",
            format!("invalid URL: {e}"),
        )),
    }
    if let Some(ios) = ios.filter(|i| !i.is_empty())
        && !ios.bytes().all(|b| b.is_ascii_digit())
    {
        issues.push(FieldIssue::error(
            "appstore.ios",
            "iTunes app ids are numeric",
        ));
    }
    if let Some(android) = android.filter(|a| !a.is_empty()) {
        // Android package names: dot-separated Java-style identifiers.
        let valid = android.split('.').all(|part| {
            !part.is_empty()
                && part.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
        if !valid {
            issues.push(FieldIssue::error(
                "appstore.android",
                "not a valid Android package name",
            ));
        }
    }
    issues
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::payload::Payload;

    #[test]
    fn serializes_to_fallback_url() {
        let payload = Payload::AppStore {
            ios: Some("123456789".into()),
            android: Some("com.example.app".into()),
            fallback: "https://example.com/get-the-app".into(),
        };
        assert_eq!(payload.serialize(), "https://example.com/get-the-app");
        assert!(payload.validate().is_empty());
    }

    #[test]
    fn invalid_package_name_is_an_error() {
        let payload = Payload::AppStore {
            ios: None,
            android: Some("not a package".into()),
            fallback: "https://example.com/app".into(),
        };
        assert!(
            payload
                .validate()
                .iter()
                .any(|i| i.field == "appstore.android")
        );
    }
}
