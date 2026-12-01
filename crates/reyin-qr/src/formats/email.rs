//! Email payloads (RFC 6068 `mailto:`).

use crate::formats::percent_decode;
use crate::formats::percent_encode_strict;
use crate::payload::{FieldIssue, Payload};

pub(crate) fn serialize(to: &str, subject: Option<&String>, body: Option<&String>) -> String {
    let mut out = format!("mailto:{}", encode_recipient(to));
    let mut params = Vec::new();
    if let Some(subject) = subject {
        params.push(format!("subject={}", percent_encode_strict(subject)));
    }
    if let Some(body) = body {
        params.push(format!("body={}", percent_encode_strict(body)));
    }
    if !params.is_empty() {
        out.push('?');
        out.push_str(&params.join("&"));
    }
    out
}

/// Percent-encode the recipient, keeping the characters an address list needs
/// (`@`, `,`, `.`, `-`, `_`, `+`, `~`). Anything else, notably `?`, `&`, `%`,
/// spaces and control characters, would let merge data add its own headers.
fn encode_recipient(to: &str) -> String {
    let mut out = String::with_capacity(to.len());
    for &b in to.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'@' | b',' | b'.' | b'-' | b'_' | b'+' | b'~')
        {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) fn check(to: &str, subject: Option<&String>, body: Option<&String>) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    if to.is_empty() {
        issues.push(FieldIssue::error("email.to", "recipient must not be empty"));
    } else if !to.contains('@') {
        issues.push(FieldIssue::warning(
            "email.to",
            "does not look like an email address",
        ));
    }
    let _ = (subject, body);
    issues
}

pub(crate) fn parse(rest: &str) -> Option<Payload> {
    let (to, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut subject = None;
    let mut body = None;
    if !query.is_empty() {
        for param in query.split('&') {
            let (key, value) = param.split_once('=')?;
            match key {
                "subject" => subject = Some(percent_decode(value)),
                "body" => body = Some(percent_decode(value)),
                _ => {}
            }
        }
    }
    Some(Payload::Email {
        to: percent_decode(&to.replace('+', "%2B")),
        subject,
        body,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn recipient_cannot_inject_headers() {
        let payload = Payload::Email {
            to: "a@example.com?bcc=evil@example.com&subject=x".into(),
            subject: None,
            body: None,
        };
        let text = payload.serialize();
        assert_eq!(
            text,
            "mailto:a@example.com%3Fbcc%3Devil@example.com%26subject%3Dx"
        );
        assert!(!text.contains('?'), "{text}");
        // Several recipients and the usual address characters stay readable.
        let list = Payload::Email {
            to: "a.b+c@example.com,d@example.org".into(),
            subject: None,
            body: None,
        };
        assert_eq!(list.serialize(), "mailto:a.b+c@example.com,d@example.org");
        // A literal plus in the recipient survives a round trip.
        assert_eq!(Payload::parse(&list.serialize()).unwrap(), list);
    }

    #[test]
    fn golden_and_round_trip() {
        let payload = Payload::Email {
            to: "user@example.com".into(),
            subject: Some("Hello & welcome = friend".into()),
            body: Some("Line 1\nLine 2".into()),
        };
        assert_eq!(
            payload.serialize(),
            "mailto:user@example.com?subject=Hello%20%26%20welcome%20%3D%20friend&body=Line%201%0ALine%202"
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn to_only() {
        let payload = Payload::Email {
            to: "a@b.c".into(),
            subject: None,
            body: None,
        };
        assert_eq!(payload.serialize(), "mailto:a@b.c");
        assert_eq!(Payload::parse("mailto:a@b.c").as_ref(), Some(&payload));
    }

    #[test]
    fn missing_at_sign_warns() {
        let payload = Payload::Email {
            to: "not-an-address".into(),
            subject: None,
            body: None,
        };
        assert!(payload.validate().iter().any(|i| i.field == "email.to"));
    }
}
