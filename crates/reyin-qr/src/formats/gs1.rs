//! GS1 Digital Link payloads (GS1 Digital Link Standard: URI Syntax).

use time::Date;

use crate::formats::percent_decode;
use crate::formats::percent_encode_strict;
use crate::payload::{FieldIssue, Payload};

pub(crate) fn serialize(
    gtin: &str,
    lot: Option<&String>,
    expiry: Option<Date>,
    serial: Option<&String>,
    domain: &str,
) -> String {
    let mut out = format!("https://{domain}/01/{gtin}");
    if let Some(lot) = lot.filter(|l| !l.is_empty()) {
        out.push_str(&format!("/10/{}", percent_encode_strict(lot)));
    }
    let mut params = Vec::new();
    if let Some(expiry) = expiry {
        params.push(format!(
            "17={:02}{:02}{:02}",
            expiry.year().rem_euclid(100),
            u8::from(expiry.month()),
            expiry.day()
        ));
    }
    if let Some(serial) = serial.filter(|s| !s.is_empty()) {
        params.push(format!("21={}", percent_encode_strict(serial)));
    }
    if !params.is_empty() {
        out.push('?');
        out.push_str(&params.join("&"));
    }
    out
}

/// GS1 check digit: weighted mod-10 over the digits to the left of the check digit,
/// weights 3,1,3,1… from the right (GS1 General Specifications, "Check digit
/// calculation").
pub(crate) fn valid_gtin(gtin: &str) -> bool {
    let digits: Vec<u8> = gtin
        .bytes()
        .filter_map(|b| b.is_ascii_digit().then_some(b - b'0'))
        .collect();
    if digits.len() != 14 || digits.len() != gtin.len() {
        return false;
    }
    let sum: u32 = digits[..13]
        .iter()
        .rev()
        .enumerate()
        .map(|(i, d)| u32::from(*d) * if i % 2 == 0 { 3 } else { 1 })
        .sum();
    (10 - (sum % 10)) % 10 == u32::from(digits[13])
}

pub(crate) fn check(
    gtin: &str,
    lot: Option<&String>,
    expiry: Option<Date>,
    serial: Option<&String>,
    domain: &str,
) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    if !gtin.bytes().all(|b| b.is_ascii_digit()) {
        issues.push(FieldIssue::error("gs1.gtin", "GTIN must be digits only"));
    } else if gtin.len() != 14 {
        issues.push(FieldIssue::error(
            "gs1.gtin",
            format!("GTIN is {} digits, 14 expected", gtin.len()),
        ));
    } else if !valid_gtin(gtin) {
        issues.push(FieldIssue::error(
            "gs1.gtin",
            "GTIN check digit does not match",
        ));
    }
    if domain.is_empty()
        || !domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
    {
        issues.push(FieldIssue::error(
            "gs1.domain",
            "not a valid resolver domain",
        ));
    }
    // AI value length limits (GS1 General Specifications).
    if let Some(lot) = lot.filter(|l| !l.is_empty())
        && lot.chars().count() > 20
    {
        issues.push(FieldIssue::error(
            "gs1.lot",
            "lot (AI 10) is at most 20 characters",
        ));
    }
    if let Some(serial) = serial.filter(|s| !s.is_empty())
        && serial.chars().count() > 20
    {
        issues.push(FieldIssue::error(
            "gs1.serial",
            "serial (AI 21) is at most 20 characters",
        ));
    }
    let _ = expiry;
    issues
}

pub(crate) fn parse(s: &str) -> Option<Payload> {
    let parsed = url::Url::parse(s).ok()?;
    let domain = parsed.host_str()?.to_string();
    let mut segments = parsed.path_segments()?;
    let mut gtin = None;
    let mut lot = None;
    while let Some(seg) = segments.next() {
        match seg {
            "01" => gtin = segments.next().map(percent_decode),
            "10" => lot = segments.next().map(percent_decode),
            _ => {}
        }
    }
    let gtin = gtin?;
    if !valid_gtin(&gtin) {
        return None;
    }
    let mut expiry = None;
    let mut serial = None;
    for (key, value) in parsed.query_pairs() {
        match key.as_ref() {
            "17" => {
                // AI(17) is YYMMDD; the century is not carried. Reyin anchors
                // 00-99 to 2000-2099 (expiry dates are forward-looking).
                let digits = value.as_bytes();
                if digits.len() != 6 || !digits.iter().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let yy: i32 = value[0..2].parse().ok()?;
                let mm: u8 = value[2..4].parse().ok()?;
                let dd: u8 = value[4..6].parse().ok()?;
                let month = time::Month::try_from(mm).ok()?;
                expiry = Some(time::Date::from_calendar_date(2000 + yy, month, dd).ok()?);
            }
            "21" => serial = Some(value.into_owned()),
            _ => {}
        }
    }
    Some(Payload::Gs1DigitalLink {
        gtin,
        lot,
        expiry,
        serial,
        domain,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use time::Month;

    /// Valid GTIN-14s: GS1's published example 10614141000415 and an EAN-13 padded
    /// with a leading zero (4006381333931 -> 04006381333931).
    const GTIN: &str = "04006381333931";

    #[test]
    fn check_digit_validation() {
        assert!(valid_gtin(GTIN));
        assert!(valid_gtin("10614141000415"));
        assert!(!valid_gtin("04006381333932")); // broken check digit
        assert!(!valid_gtin("123"));
    }

    #[test]
    fn golden_and_round_trip() {
        let payload = Payload::Gs1DigitalLink {
            gtin: GTIN.into(),
            lot: Some("BATCH-42".into()),
            expiry: Some(Date::from_calendar_date(2027, Month::November, 30).unwrap()),
            serial: Some("SN 123/45".into()),
            domain: "id.example.com".into(),
        };
        assert_eq!(
            payload.serialize(),
            "https://id.example.com/01/04006381333931/10/BATCH-42?17=271130&21=SN%20123%2F45"
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn minimal_without_optionals() {
        let payload = Payload::Gs1DigitalLink {
            gtin: GTIN.into(),
            lot: None,
            expiry: None,
            serial: None,
            domain: "id.example.com".into(),
        };
        assert_eq!(
            payload.serialize(),
            "https://id.example.com/01/04006381333931"
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }
}
