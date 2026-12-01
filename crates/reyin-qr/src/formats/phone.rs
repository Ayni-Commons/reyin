//! Phone (`tel:`, RFC 3966) and SMS (`SMSTO:`, RFC 5724) payloads.

use crate::formats::normalize_e164;
use crate::payload::{FieldIssue, Payload};

pub(crate) fn serialize(number: &str) -> String {
    format!(
        "tel:{}",
        normalize_e164(number).unwrap_or_else(|| number.to_string())
    )
}

pub(crate) fn check(number: &str) -> Vec<FieldIssue> {
    match normalize_e164(number) {
        Some(_) => Vec::new(),
        None => vec![FieldIssue::error(
            "phone.number",
            "not an E.164 number (1-15 digits, optional leading +)",
        )],
    }
}

pub(crate) fn parse(rest: &str) -> Option<Payload> {
    let number = normalize_e164(rest)?;
    Some(Payload::Phone { number })
}

pub(crate) fn serialize_sms(number: &str, message: Option<&String>) -> String {
    let number = normalize_e164(number).unwrap_or_else(|| number.to_string());
    match message.filter(|m| !m.is_empty()) {
        Some(message) => format!("SMSTO:{number}:{message}"),
        None => format!("SMSTO:{number}:"),
    }
}

pub(crate) fn check_sms(number: &str, message: Option<&String>) -> Vec<FieldIssue> {
    let mut issues = check(number);
    if message.is_some_and(|m| m.is_empty()) {
        issues.push(FieldIssue::warning("sms.message", "message is empty"));
    }
    issues
}

pub(crate) fn parse_sms(rest: &str) -> Option<Payload> {
    let (number, message) = rest.split_once(':').unwrap_or((rest, ""));
    let number = normalize_e164(number)?;
    Some(Payload::Sms {
        number,
        message: if message.is_empty() {
            None
        } else {
            Some(message.to_string())
        },
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::payload::Severity;

    #[test]
    fn phone_normalizes_to_e164() {
        let payload = Payload::Phone {
            number: "+55 (11) 98765-4321".into(),
        };
        assert_eq!(payload.serialize(), "tel:+5511987654321");
        let normalized = Payload::Phone {
            number: "+5511987654321".into(),
        };
        assert_eq!(
            Payload::parse("tel:+5511987654321").as_ref(),
            Some(&normalized)
        );
    }

    #[test]
    fn invalid_phone_is_an_error() {
        let payload = Payload::Phone {
            number: "call me maybe".into(),
        };
        assert!(
            payload
                .validate()
                .iter()
                .any(|i| i.field == "phone.number" && i.severity == Severity::Error)
        );
    }

    #[test]
    fn sms_round_trip() {
        let payload = Payload::Sms {
            number: "+15551234567".into(),
            message: Some("hello there".into()),
        };
        assert_eq!(payload.serialize(), "SMSTO:+15551234567:hello there");
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn sms_without_message() {
        let payload = Payload::Sms {
            number: "+15551234567".into(),
            message: None,
        };
        assert_eq!(payload.serialize(), "SMSTO:+15551234567:");
        assert_eq!(
            Payload::parse("SMSTO:+15551234567:").as_ref(),
            Some(&payload)
        );
    }
}
