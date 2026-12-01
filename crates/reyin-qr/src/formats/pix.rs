//! Pix payloads (Banco Central do Brasil EMV QRCPS merchant-presented mode).
//!
//! TLV layout and field lengths trace to the BCB "Manual de Padrões para Iniciação
//! do Pix" (v1.??, EMVCo QRCPS); the CRC traces to EMVCo's CRC-16/CCITT-FALSE
//! (poly 0x1021, init 0xFFFF, no reflection, xorout 0 — `crc`'s catalogue name is
//! `CRC_16_IBM_3740`, reveng catalogue entry for CRC-16/CCITT-FALSE).

use rust_decimal::Decimal;

use crate::payload::{FieldIssue, Payload};

/// CRC-16/CCITT-FALSE (reveng catalogue name `CRC-16/IBM-3740`).
const PIX_CRC: crc::Crc<u16> = crc::Crc::<u16>::new(&crc::CRC_16_IBM_3740);

fn tlv(id: &str, value: &str) -> String {
    format!("{id}{:02}{value}", value.chars().count())
}

fn crc16(data: &[u8]) -> u16 {
    PIX_CRC.checksum(data)
}

pub(crate) fn serialize(
    key: &str,
    name: &str,
    city: &str,
    amount: Option<&Decimal>,
    txid: Option<&String>,
    description: Option<&String>,
) -> String {
    let mut merchant = tlv("00", "br.gov.bcb.pix") + &tlv("01", &normalize_key(key));
    if let Some(description) = description.filter(|d| !d.is_empty()) {
        merchant.push_str(&tlv("02", description));
    }
    let mut s = tlv("00", "01") + &tlv("26", &merchant) + &tlv("52", "0000") + &tlv("53", "986");
    if let Some(amount) = amount {
        s.push_str(&tlv("54", &format_amount(*amount)));
    }
    s.push_str(&tlv("58", "BR"));
    s.push_str(&tlv("59", name));
    s.push_str(&tlv("60", city));
    let txid = txid.map(String::as_str).unwrap_or("***");
    s.push_str(&tlv("62", &tlv("05", txid)));
    s.push_str("6304");
    let crc = crc16(s.as_bytes());
    format!("{s}{crc:04X}")
}

/// The key as it goes into the code: a CPF or CNPJ typed with punctuation
/// (`123.456.789-09`, `12.345.678/0001-95`) is written as digits only, as the
/// BCB manual requires; every other key is written as given, without
/// surrounding spaces.
fn normalize_key(key: &str) -> String {
    let key = key.trim();
    let digits: String = key.chars().filter(char::is_ascii_digit).collect();
    let only_punctuation = key
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '/' | ' '));
    if only_punctuation
        && ((digits.len() == 11 && valid_cpf(&digits))
            || (digits.len() == 14 && valid_cnpj(&digits)))
    {
        digits
    } else {
        key.to_string()
    }
}

/// Amounts are written without thousands separators and with a dot as the decimal
/// separator (EMV QRCPS: n4, up to 13 chars).
fn format_amount(amount: Decimal) -> String {
    let rounded = amount.round_dp(2);
    format!("{rounded:.2}")
}

pub(crate) fn check(
    key: &str,
    name: &str,
    city: &str,
    amount: Option<Decimal>,
    txid: Option<&String>,
    description: Option<&String>,
) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    if !key_is_valid(key) {
        issues.push(FieldIssue::error(
            "pix.key",
            "not a valid Pix key (CPF, CNPJ, phone, email or EVP UUID)",
        ));
    }
    if name.is_empty() {
        issues.push(FieldIssue::error("pix.name", "name must not be empty"));
    } else if name.chars().count() > 25 {
        issues.push(FieldIssue::error(
            "pix.name",
            format!("name is {} chars, at most 25 fit", name.chars().count()),
        ));
    }
    if name.chars().any(|c| !c.is_ascii() || c.is_control()) {
        issues.push(FieldIssue::warning(
            "pix.name",
            "PSPs expect unaccented names; consider removing diacritics",
        ));
    }
    if city.is_empty() {
        issues.push(FieldIssue::error("pix.city", "city must not be empty"));
    } else if city.chars().count() > 15 {
        issues.push(FieldIssue::error(
            "pix.city",
            format!("city is {} chars, at most 15 fit", city.chars().count()),
        ));
    }
    if let Some(amount) = amount {
        if amount <= Decimal::ZERO {
            issues.push(FieldIssue::error("pix.amount", "amount must be positive"));
        } else {
            if amount.round_dp(2) != amount {
                issues.push(FieldIssue::warning(
                    "pix.amount",
                    "amount has more than two decimal places and will be rounded",
                ));
            }
            // EMV QRCPS field 54 is n1-13: the serialized form (always two decimal
            // places) must fit the 13-character width.
            let width = format_amount(amount).chars().count();
            if width > 13 {
                issues.push(FieldIssue::error(
                    "pix.amount",
                    format!("amount is {width} characters, at most 13 fit"),
                ));
            }
        }
    }
    if let Some(txid) = txid {
        let len = txid.chars().count();
        if !(1..=25).contains(&len) || !txid.bytes().all(|b| b.is_ascii_alphanumeric()) {
            issues.push(FieldIssue::error(
                "pix.txid",
                "txid must be 1-25 alphanumeric characters",
            ));
        }
    }
    // The merchant account (field 26) holds the GUI, the key and the description,
    // and its own length is two digits too: together they may not pass 99 chars.
    let merchant = tlv("00", "br.gov.bcb.pix").chars().count()
        + tlv("01", &normalize_key(key)).chars().count()
        + description
            .filter(|d| !d.is_empty())
            .map_or(0, |d| tlv("02", d).chars().count());
    if merchant > 99 {
        issues.push(FieldIssue::error(
            "pix.description",
            format!("key and description take {merchant} characters together, at most 99 fit"),
        ));
    }
    // Field lengths are two decimal digits (EMV QRCPS): nothing may exceed 99 chars.
    for (field, value) in [
        ("key", key),
        ("name", name),
        ("city", city),
        ("description", description.map_or("", String::as_str)),
    ] {
        if value.chars().count() > 99 {
            issues.push(FieldIssue::error(
                format!("pix.{field}"),
                "value exceeds the 99-character TLV field limit",
            ));
        }
    }
    issues
}

/// Detect the Pix key type and validate it (BCB manual: CPF, CNPJ, phone, email or
/// EVP random key / UUID).
fn key_is_valid(key: &str) -> bool {
    // Judge the key as it will be written, so `check` and `serialize` agree.
    let key = normalize_key(key);
    let key = key.as_str();
    let digits: String = key.chars().filter(|c| c.is_ascii_digit()).collect();
    let is_phone = key.starts_with('+')
        && key[1..].bytes().all(|b| b.is_ascii_digit())
        && (8..=14).contains(&(key.len() - 1));
    (digits.len() == 11 && valid_cpf(&digits))
        || (digits.len() == 14 && valid_cnpj(&digits))
        || is_phone
        || (key.contains('@') && key.len() <= 77)
        || valid_uuid(key)
}

/// CPF check digits (Receita Federal algorithm; public specification).
fn valid_cpf(digits: &str) -> bool {
    let d: Vec<u32> = digits.bytes().map(|b| u32::from(b - b'0')).collect();
    if d.iter().all(|&x| x == d[0]) {
        return false; // known invalid pattern (all equal digits)
    }
    let calc = |weights: &[u32]| -> u32 {
        let sum: u32 = weights.iter().zip(&d).map(|(w, v)| w * v).sum();
        let r = (sum * 10) % 11;
        if r == 10 { 0 } else { r }
    };
    calc(&[10, 9, 8, 7, 6, 5, 4, 3, 2]) == d[9] && calc(&[11, 10, 9, 8, 7, 6, 5, 4, 3, 2]) == d[10]
}

/// CNPJ check digits (Receita Federal algorithm; public specification).
fn valid_cnpj(digits: &str) -> bool {
    let d: Vec<u32> = digits.bytes().map(|b| u32::from(b - b'0')).collect();
    if d.iter().all(|&x| x == d[0]) {
        return false;
    }
    let calc = |weights: &[u32]| -> u32 {
        let sum: u32 = weights.iter().zip(&d).map(|(w, v)| w * v).sum();
        let r = sum % 11;
        if r < 2 { 0 } else { 11 - r }
    };
    calc(&[5, 4, 3, 2, 9, 8, 7, 6, 5, 4, 3, 2]) == d[12]
        && calc(&[6, 5, 4, 3, 2, 9, 8, 7, 6, 5, 4, 3, 2]) == d[13]
}

fn valid_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        let ok = match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        };
        if !ok {
            return false;
        }
    }
    true
}

struct TlvIter<'a> {
    rest: &'a str,
}

impl<'a> TlvIter<'a> {
    fn new(s: &'a str) -> Self {
        Self { rest: s }
    }

    /// Next (id, value) pair, or `None` on truncation (total parser).
    ///
    /// BCB defines TLV lengths in *characters* (see `tlv`), so the value is sliced
    /// on char boundaries, not bytes; a value shorter than `len` chars is
    /// truncation.
    fn next(&mut self) -> Option<(&'a str, &'a str)> {
        let id = self.rest.get(0..2)?;
        let len: usize = self.rest.get(2..4)?.parse().ok()?;
        let rest = self.rest.get(4..)?;
        let mut chars = rest.chars();
        for _ in 0..len {
            chars.next()?;
        }
        let value_len = rest.len() - chars.as_str().len();
        let value = &rest[..value_len];
        self.rest = &rest[value_len..];
        Some((id, value))
    }
}

pub(crate) fn parse(s: &str) -> Option<Payload> {
    // Only payloads starting with the payload-format indicator are candidates.
    if !s.starts_with("0002") {
        return None;
    }
    // CRC first: must be present and correct. The tail split must land on a
    // char boundary; with a multi-byte char in the tail ("…é004") the input
    // simply is not a Pix candidate.
    if s.len() < 4 || !s.is_char_boundary(s.len() - 4) {
        return None;
    }
    let (body, crc_str) = s.split_at(s.len() - 4);
    let expected_crc = u16::from_str_radix(crc_str, 16).ok()?;
    if crc16(body.as_bytes()) != expected_crc {
        return None;
    }
    let mut key = None;
    let mut name = None;
    let mut city = None;
    let mut amount = None;
    let mut txid = None;
    let mut description = None;
    let mut iter = TlvIter::new(body);
    while let Some((id, value)) = iter.next() {
        match id {
            "26" => {
                let mut inner = TlvIter::new(value);
                while let Some((iid, ivalue)) = inner.next() {
                    match iid {
                        "00" if ivalue == "br.gov.bcb.pix" => {}
                        "01" => key = Some(ivalue.to_string()),
                        "02" => description = Some(ivalue.to_string()),
                        _ => {}
                    }
                }
            }
            "54" => amount = Decimal::from_str_exact(value).ok(),
            "59" => name = Some(value.to_string()),
            "60" => city = Some(value.to_string()),
            "62" => {
                let mut inner = TlvIter::new(value);
                while let Some((iid, ivalue)) = inner.next() {
                    if iid == "05" {
                        txid = Some(ivalue.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    let key = key?;
    let name = name?;
    let city = city?;
    Some(Payload::Pix {
        key,
        name,
        city,
        amount,
        txid,
        description,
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

    /// Golden vectors produced independently (Python implementation of
    /// CRC-16/CCITT-FALSE over the TLV string, per EMVCo QRCPS).
    #[test]
    fn golden_with_amount_and_txid() {
        let payload = Payload::Pix {
            key: "email@example.com".into(),
            name: "JANE DOE".into(),
            city: "SAO PAULO".into(),
            amount: Some(dec(1234, 2)),
            txid: Some("LOJA0001".into()),
            description: None,
        };
        assert_eq!(
            payload.serialize(),
            "00020126390014br.gov.bcb.pix0117email@example.com520400005303986540512.34\
             5802BR5908JANE DOE6009SAO PAULO62120508LOJA00016304ED30"
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn golden_cpf_key_default_txid() {
        let payload = Payload::Pix {
            key: "52998224725".into(),
            name: "ANA".into(),
            city: "RIO DE JANEIRO".into(),
            amount: None,
            txid: None,
            description: None,
        };
        let s = payload.serialize();
        assert_eq!(
            s,
            "00020126330014br.gov.bcb.pix0111529982247255204000053039865802BR5903ANA\
             6014RIO DE JANEIRO62070503***6304B39E"
        );
        // The default txid "***" is reported faithfully on parse.
        let parsed = Payload::parse(&s).unwrap();
        assert_eq!(parsed.serialize(), s);
    }

    #[test]
    fn a_cpf_with_punctuation_is_written_as_digits() {
        let punctuated = Payload::Pix {
            key: "529.982.247-25".into(),
            name: "ANA".into(),
            city: "RIO DE JANEIRO".into(),
            amount: None,
            txid: None,
            description: None,
        };
        let plain = Payload::Pix {
            key: "52998224725".into(),
            name: "ANA".into(),
            city: "RIO DE JANEIRO".into(),
            amount: None,
            txid: None,
            description: None,
        };
        assert_eq!(punctuated.serialize(), plain.serialize());
    }

    #[test]
    fn key_and_description_together_may_not_pass_99_chars() {
        let long = "x".repeat(60);
        let issues = check("someone@example.com", "ANA", "RIO", None, None, Some(&long));
        assert!(
            issues
                .iter()
                .any(|i| i.field == "pix.description" && i.severity == Severity::Error),
            "{issues:?}"
        );
        // Under the limit there is no such error.
        let short = "pedido 42".to_string();
        assert!(
            !check(
                "someone@example.com",
                "ANA",
                "RIO",
                None,
                None,
                Some(&short)
            )
            .iter()
            .any(|i| i.field == "pix.description")
        );
    }

    #[test]
    fn crc_matches_catalogue_check_value() {
        // reveng catalogue check value for CRC-16/CCITT-FALSE over "123456789".
        assert_eq!(crc16(b"123456789"), 0x29B1);
    }

    #[test]
    fn key_validation() {
        assert!(key_is_valid("52998224725")); // valid CPF
        assert!(key_is_valid("04252011000110")); // valid CNPJ
        assert!(key_is_valid("+5511987654321")); // phone
        assert!(key_is_valid("a@b.co")); // email
        assert!(key_is_valid("123e4567-e89b-42d3-a456-426614174000")); // EVP UUID
        assert!(!key_is_valid("52998224726")); // bad CPF check digit
        assert!(!key_is_valid("11111111111")); // repeated digits
        assert!(!key_is_valid("random text"));
    }

    #[test]
    fn overlong_name_is_an_error() {
        let payload = Payload::Pix {
            key: "a@b.co".into(),
            name: "N".repeat(26),
            city: "SAO PAULO".into(),
            amount: None,
            txid: None,
            description: None,
        };
        assert!(
            payload
                .validate()
                .iter()
                .any(|i| i.field == "pix.name" && i.severity == Severity::Error)
        );
    }

    #[test]
    fn parse_rejects_bad_crc() {
        let good = "00020126330014br.gov.bcb.pix0111529982247255204000053039865802BR5903ANA\
                    6014RIO DE JANEIRO62070503***6304B39E";
        let bad = format!("{}6304B39F", &good[..good.len() - 8]);
        // A wrong CRC means it is not a Pix payload; unrecognized printable text
        // falls back to Text.
        assert!(!matches!(Payload::parse(&bad), Some(Payload::Pix { .. })));
    }

    #[test]
    fn parse_rejects_multibyte_crc_tail() {
        // The 4-byte CRC tail would start inside the multi-byte 'é', so the
        // split point is not a char boundary; parsing must return None rather
        // than panic.
        assert!(!matches!(
            Payload::parse("0002é004"),
            Some(Payload::Pix { .. })
        ));
    }

    #[test]
    fn txid_limits() {
        let payload = Payload::Pix {
            key: "a@b.co".into(),
            name: "ANA".into(),
            city: "SAO PAULO".into(),
            amount: None,
            txid: Some("not valid!".into()),
            description: None,
        };
        assert!(payload.validate().iter().any(|i| i.field == "pix.txid"));
    }

    #[test]
    fn amount_two_decimals() {
        assert_eq!(format_amount(dec(12, 0)), "12.00");
        assert_eq!(format_amount(dec(123, 1)), "12.30");
        assert_eq!(format_amount(dec(1, 1)), "0.10");
    }

    #[test]
    fn non_ascii_fields_round_trip() {
        // TLV lengths count characters, not bytes: `59 04 JOSÉ` is four characters.
        // A byte-slicing parser desynchronizes here and yields no fields.
        let payload = Payload::Pix {
            key: "email@example.com".into(),
            name: "JOSÉ".into(),
            city: "SÃO PAULO".into(),
            amount: None,
            // Serialization writes the default txid "***"; parsing reports it
            // faithfully (see `golden_cpf_key_default_txid`).
            txid: Some("***".into()),
            description: None,
        };
        let s = payload.serialize();
        assert!(s.contains("5904JOSÉ"), "{s}");
        assert_eq!(Payload::parse(&s).as_ref(), Some(&payload));
    }

    #[test]
    fn overwide_amount_is_an_error() {
        // 999999999999.99 has 15 characters; EMV QRCPS field 54 is n1-13.
        let payload = Payload::Pix {
            key: "a@b.co".into(),
            name: "ANA".into(),
            city: "SAO PAULO".into(),
            amount: Some(dec(99_999_999_999_999, 2)),
            txid: None,
            description: None,
        };
        assert!(
            payload
                .validate()
                .iter()
                .any(|i| i.field == "pix.amount" && i.severity == Severity::Error)
        );
        // The widest amount that still fits.
        let payload = Payload::Pix {
            key: "a@b.co".into(),
            name: "ANA".into(),
            city: "SAO PAULO".into(),
            amount: Some(dec(999_999_999_999, 2)), // 9999999999.99 -> 13 chars
            txid: None,
            description: None,
        };
        assert!(
            !payload
                .validate()
                .iter()
                .any(|i| i.field == "pix.amount" && i.severity == Severity::Error)
        );
    }
}
