//! WhatsApp click-to-chat payloads.

use crate::formats::percent_decode;
use crate::formats::percent_encode_strict;
use crate::payload::{FieldIssue, Payload};

pub(crate) fn serialize(number: &str, message: Option<&String>) -> String {
    let digits: String = number.chars().filter(|c| c.is_ascii_digit()).collect();
    match message.filter(|m| !m.is_empty()) {
        Some(message) => {
            format!(
                "https://wa.me/{digits}?text={}",
                percent_encode_strict(message)
            )
        }
        None => format!("https://wa.me/{digits}"),
    }
}

pub(crate) fn check(number: &str, message: Option<&String>) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    let digits: String = number.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        issues.push(FieldIssue::error(
            "whatsapp.number",
            "number must contain at least one digit",
        ));
    }
    if number
        .chars()
        .any(|c| !(c.is_ascii_digit() || matches!(c, '+' | ' ' | '-' | '(' | ')')))
    {
        issues.push(FieldIssue::warning(
            "whatsapp.number",
            "only digits (and separators) are used in the link",
        ));
    }
    let _ = message;
    issues
}

pub(crate) fn parse(s: &str) -> Option<Payload> {
    let rest = s.strip_prefix("https://wa.me/")?;
    if rest.is_empty() {
        return None;
    }
    let (number, query) = rest.split_once('?').unwrap_or((rest, ""));
    if !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut message = None;
    if !query.is_empty() {
        for param in query.split('&') {
            if let Some(("text", value)) = param.split_once('=') {
                message = Some(percent_decode(value));
            }
        }
    }
    Some(Payload::Whatsapp {
        number: number.to_string(),
        message,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn golden_and_round_trip() {
        let payload = Payload::Whatsapp {
            number: "+55 11 98765-4321".into(),
            message: Some("olá mundo & friends".into()),
        };
        assert_eq!(
            payload.serialize(),
            "https://wa.me/5511987654321?text=ol%C3%A1%20mundo%20%26%20friends"
        );
        // The serializer keeps only digits; the canonical payload has digits only.
        let canonical = Payload::Whatsapp {
            number: "5511987654321".into(),
            message: Some("olá mundo & friends".into()),
        };
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&canonical)
        );
    }

    #[test]
    fn without_message() {
        let payload = Payload::Whatsapp {
            number: "15551234567".into(),
            message: None,
        };
        assert_eq!(payload.serialize(), "https://wa.me/15551234567");
        assert_eq!(
            Payload::parse("https://wa.me/15551234567").as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn non_wa_me_url_is_a_url() {
        let parsed = Payload::parse("https://wa.example.com/x");
        assert!(matches!(parsed, Some(Payload::Url { .. })));
    }
}
