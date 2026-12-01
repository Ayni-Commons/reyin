//! EPC069-12 SEPA credit transfer payloads ("GiroCode").
//!
//! Eleven positional lines: service tag, version, character set, identification,
//! BIC (optional since version 002, kept as an empty line), name, IBAN, amount,
//! purpose, structured remittance reference (line 10) and free remittance text
//! (line 11), which are alternatives. Field lengths and
//! the 331-byte limit trace to the EPC069-12 guideline.

use rust_decimal::Decimal;

use crate::payload::{FieldIssue, Payload};

pub(crate) fn serialize(
    bic: Option<&String>,
    name: &str,
    iban: &str,
    amount: Option<&Decimal>,
    purpose: Option<&String>,
    reference: Option<&String>,
    text: Option<&String>,
) -> String {
    let reference = reference.filter(|r| !r.is_empty());
    let text = text.filter(|t| !t.is_empty());
    // Line 10 holds a structured reference (RF...), line 11 free remittance text.
    // They are alternatives; if both are given, both are written and `check`
    // reports the error.
    let mut lines = vec![
        "BCD".to_string(),
        "002".to_string(),
        "1".to_string(),
        "SCT".to_string(),
        bic.filter(|b| !b.is_empty()).cloned().unwrap_or_default(),
        name.to_string(),
        iban.to_string(),
        match amount {
            Some(a) => format!("EUR{a:.2}"),
            None => String::new(),
        },
        purpose
            .filter(|p| !p.is_empty())
            .cloned()
            .unwrap_or_default(),
        reference.cloned().unwrap_or_default(),
        text.cloned().unwrap_or_default(),
    ];
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

pub(crate) fn check(
    bic: Option<&String>,
    name: &str,
    iban: &str,
    amount: Option<Decimal>,
    purpose: Option<&String>,
    reference: Option<&String>,
    text: Option<&String>,
) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    if name.is_empty() {
        issues.push(FieldIssue::error("epc.name", "name must not be empty"));
    } else if name.chars().count() > 70 {
        issues.push(FieldIssue::error(
            "epc.name",
            format!("name is {} chars, at most 70 fit", name.chars().count()),
        ));
    }
    if name.chars().any(|c| c.is_control()) {
        // The payload is a line-based layout: a control character (e.g. a
        // newline) would shift every following field into the wrong position.
        issues.push(FieldIssue::error(
            "epc.name",
            "name must not contain control characters",
        ));
    }
    match iban.parse::<iban::Iban>() {
        Ok(_) => {}
        Err(_) => issues.push(FieldIssue::error("epc.iban", "invalid IBAN")),
    }
    if let Some(bic) = bic.filter(|b| !b.is_empty()) {
        let ok = matches!(bic.len(), 8 | 11) && bic.bytes().all(|b| b.is_ascii_alphanumeric());
        if !ok {
            issues.push(FieldIssue::error(
                "epc.bic",
                "BIC is 8 or 11 alphanumeric characters",
            ));
        }
    }
    if let Some(amount) = amount {
        if amount <= Decimal::ZERO {
            issues.push(FieldIssue::error("epc.amount", "amount must be positive"));
        } else if amount.round_dp(2) != amount {
            issues.push(FieldIssue::error(
                "epc.amount",
                "amount must have at most two decimal places",
            ));
        }
    }
    if let Some(purpose) = purpose.filter(|p| !p.is_empty())
        && purpose.chars().count() != 4
    {
        issues.push(FieldIssue::error(
            "epc.purpose",
            "purpose code is exactly 4 characters",
        ));
    }
    if let Some(reference) = reference.filter(|r| !r.is_empty())
        && reference.chars().count() > 35
    {
        issues.push(FieldIssue::error(
            "epc.reference",
            "structured reference is at most 35 characters",
        ));
    }
    if let Some(text) = text.filter(|t| !t.is_empty())
        && text.chars().count() > 140
    {
        issues.push(FieldIssue::error(
            "epc.text",
            "remittance text is at most 140 characters",
        ));
    }
    // The payload is line based: a newline in any field shifts the lines after it.
    for (field, value) in [
        ("epc.bic", bic),
        ("epc.purpose", purpose),
        ("epc.reference", reference),
        ("epc.text", text),
    ] {
        if value.is_some_and(|v| v.chars().any(|c| c.is_control())) {
            issues.push(FieldIssue::error(
                field,
                "must not contain control characters",
            ));
        }
    }
    if reference.is_some() && text.is_some() {
        issues.push(FieldIssue::error(
            "epc.text",
            "use either a structured reference or a remittance text, not both",
        ));
    }
    // The whole payload must stay within the 331-byte EPC limit (charset 1 = UTF-8,
    // so bytes == chars for the ASCII skeleton; count actual bytes to be safe).
    let payload = Payload::Epc {
        bic: bic.cloned(),
        name: name.to_string(),
        iban: iban.to_string(),
        amount,
        purpose: purpose.cloned(),
        reference: reference.cloned(),
        text: text.cloned(),
    };
    let len = payload.serialize().len();
    if len > 331 {
        issues.push(FieldIssue::error(
            "epc",
            format!("payload is {len} bytes, at most 331 fit"),
        ));
    }
    issues
}

pub(crate) fn parse(s: &str) -> Option<Payload> {
    // Candidates start with the service tag and version line.
    if !(s.starts_with("BCD\n002") || s.starts_with("BCD\r\n002")) {
        return None;
    }
    let lines: Vec<&str> = s.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    // Seven lines when both the BIC and the amount are absent and trailing empty
    // lines were trimmed; the IBAN (index 6) is the last required field.
    if lines.len() < 7 {
        return None;
    }
    // Pad missing trailing optional lines.
    let mut lines = lines;
    while lines.len() < 11 {
        lines.push("");
    }
    let amount = lines[7]
        .strip_prefix("EUR")
        .and_then(|v| Decimal::from_str_exact(v).ok());
    // Reference and text occupy the same position (EPC069-12 alternatives); a parsed
    // payload reports it as `reference`.
    Some(Payload::Epc {
        bic: (!lines[4].is_empty()).then(|| lines[4].to_string()),
        name: lines[5].to_string(),
        iban: lines[6].to_string(),
        amount,
        purpose: (!lines[8].is_empty()).then(|| lines[8].to_string()),
        reference: (!lines[9].is_empty()).then(|| lines[9].to_string()),
        text: (!lines[10].is_empty()).then(|| lines[10].to_string()),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::payload::Severity;

    fn dec(i: i64, scale: u32) -> Decimal {
        Decimal::new(i, scale)
    }

    #[test]
    fn golden_full() {
        let payload = Payload::Epc {
            bic: Some("COBADEFFXXX".into()),
            name: "Jane Doe".into(),
            iban: "DE89370400440532013000".into(),
            amount: Some(dec(1234, 2)),
            purpose: None,
            reference: Some("RF18539007547034".into()),
            text: None,
        };
        assert_eq!(
            payload.serialize(),
            "BCD\n002\n1\nSCT\nCOBADEFFXXX\nJane Doe\nDE89370400440532013000\n\
             EUR12.34\n\nRF18539007547034"
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn golden_minimal_trailing_lines_trimmed() {
        let payload = Payload::Epc {
            bic: None,
            name: "Ana Souza".into(),
            iban: "DE89370400440532013000".into(),
            amount: None,
            purpose: None,
            reference: None,
            text: None,
        };
        assert_eq!(
            payload.serialize(),
            "BCD\n002\n1\nSCT\n\nAna Souza\nDE89370400440532013000"
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn newlines_in_remittance_fields_are_rejected() {
        let issues = check(
            None,
            "Ana",
            "DE89370400440532013000",
            None,
            None,
            None,
            Some(&"a\nb".to_string()),
        );
        assert!(
            issues
                .iter()
                .any(|i| i.field == "epc.text" && i.severity == Severity::Error),
            "{issues:?}"
        );
    }

    #[test]
    fn reference_is_line_ten_and_text_is_line_eleven() {
        let mk = |reference: Option<&str>, text: Option<&str>| Payload::Epc {
            bic: None,
            name: "Ana".into(),
            iban: "DE89370400440532013000".into(),
            amount: None,
            purpose: None,
            reference: reference.map(Into::into),
            text: text.map(Into::into),
        };
        let lines = |p: Payload| {
            p.serialize()
                .split('\n')
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let with_text = lines(mk(None, Some("invoice 42")));
        assert_eq!(with_text.len(), 11);
        assert_eq!(
            with_text[9], "",
            "line 10 (structured reference) stays empty"
        );
        assert_eq!(with_text[10], "invoice 42", "free text is line 11");
        let with_reference = lines(mk(Some("RF18539007547034"), None));
        assert_eq!(with_reference.len(), 10);
        assert_eq!(with_reference[9], "RF18539007547034");
    }

    #[test]
    fn text_is_used_when_reference_absent() {
        let payload = Payload::Epc {
            bic: None,
            name: "Ana".into(),
            iban: "DE89370400440532013000".into(),
            amount: None,
            purpose: None,
            reference: None,
            text: Some("invoice 42".into()),
        };
        assert!(payload.serialize().ends_with("\ninvoice 42"));
        // Reference and text are alternatives at the same position: parsing reports
        // the remittance as `reference`, and re-serialization is identical.
        let parsed = Payload::parse(&payload.serialize()).unwrap();
        assert_eq!(parsed.serialize(), payload.serialize());
    }

    #[test]
    fn invalid_iban_is_an_error() {
        let payload = Payload::Epc {
            bic: None,
            name: "Ana".into(),
            iban: "DE00 0000 0000 0000 0000 00".into(),
            amount: None,
            purpose: None,
            reference: None,
            text: None,
        };
        assert!(
            payload
                .validate()
                .iter()
                .any(|i| i.field == "epc.iban" && i.severity == Severity::Error)
        );
    }

    #[test]
    fn reference_and_text_together_are_an_error() {
        let payload = Payload::Epc {
            bic: None,
            name: "Ana".into(),
            iban: "DE89370400440532013000".into(),
            amount: None,
            purpose: None,
            reference: Some("REF1".into()),
            text: Some("text".into()),
        };
        assert!(payload.validate().iter().any(|i| i.field == "epc.text"));
    }

    #[test]
    fn control_characters_in_name_are_an_error() {
        // The payload is positional lines; a newline in the name would corrupt it.
        let payload = Payload::Epc {
            bic: None,
            name: "Ana\nSouza".into(),
            iban: "DE89370400440532013000".into(),
            amount: None,
            purpose: None,
            reference: None,
            text: None,
        };
        assert!(
            payload
                .validate()
                .iter()
                .any(|i| i.field == "epc.name" && i.severity == Severity::Error)
        );
    }

    #[test]
    fn over_331_bytes_is_an_error() {
        // Valid field values never reach 331 bytes (the EPC layout caps around 200);
        // the limit still guards hostile documents, e.g. an over-long name.
        let payload = Payload::Epc {
            bic: None,
            name: "N".repeat(300),
            iban: "DE89370400440532013000".into(),
            amount: None,
            purpose: None,
            reference: None,
            text: None,
        };
        assert!(payload.serialize().len() > 331);
        assert!(payload.validate().iter().any(|i| i.field == "epc"));
    }
}
