//! Free-text and raw payloads.

use crate::payload::{FieldIssue, Payload};

pub(crate) fn serialize(text: &str) -> String {
    text.to_string()
}

pub(crate) fn check(text: &str) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    if text.is_empty() {
        issues.push(FieldIssue::warning("text", "payload is empty"));
    }
    let max = crate::fit::MAX_BYTES_L;
    if text.len() > max {
        issues.push(FieldIssue::error(
            "text",
            format!(
                "{} bytes, at most {max} fit at ECC L (version 40)",
                text.len()
            ),
        ));
    }
    issues
}

pub(crate) fn parse(s: &str) -> Option<Payload> {
    Some(Payload::Text {
        text: s.to_string(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn unrecognized_text_falls_back_to_text() {
        assert_eq!(
            Payload::parse("just some words"),
            Some(Payload::Text {
                text: "just some words".into()
            })
        );
    }

    #[test]
    fn empty_payload_warns() {
        let payload = Payload::Text { text: "".into() };
        assert!(!payload.validate().is_empty());
    }
}
