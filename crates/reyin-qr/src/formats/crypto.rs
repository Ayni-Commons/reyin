//! Cryptocurrency payment URIs (BIP-21 `bitcoin:`, EIP-681 `ethereum:`).

use rust_decimal::Decimal;

use crate::formats::percent_decode;
use crate::formats::percent_encode_strict;
use crate::payload::{CryptoScheme, FieldIssue, Payload};

pub(crate) fn serialize(
    scheme: CryptoScheme,
    address: &str,
    amount: Option<&Decimal>,
    label: Option<&String>,
) -> String {
    let mut out = match scheme {
        CryptoScheme::Bitcoin => format!("bitcoin:{address}"),
        CryptoScheme::Ethereum => format!("ethereum:{address}"),
    };
    let mut params = Vec::new();
    match (scheme, amount) {
        (CryptoScheme::Bitcoin, Some(amount)) => {
            params.push(format!("amount={amount:.8}"));
        }
        (CryptoScheme::Ethereum, Some(amount)) => {
            // EIP-681: value in wei, as a decimal integer.
            params.push(format!("value={amount:.0}"));
        }
        _ => {}
    }
    if let Some(label) = label.filter(|l| !l.is_empty())
        && scheme == CryptoScheme::Bitcoin
    {
        params.push(format!("label={}", percent_encode_strict(label)));
    }
    if !params.is_empty() {
        out.push('?');
        out.push_str(&params.join("&"));
    }
    out
}

pub(crate) fn check(
    scheme: CryptoScheme,
    address: &str,
    amount: Option<Decimal>,
    label: Option<&String>,
) -> Vec<FieldIssue> {
    let mut issues = Vec::new();
    match scheme {
        CryptoScheme::Bitcoin => {
            if !valid_bitcoin_address(address) {
                issues.push(FieldIssue::error(
                    "crypto.address",
                    "not a valid Bitcoin address (bech32 or base58check)",
                ));
            }
            if let Some(amount) = amount {
                if amount <= Decimal::ZERO {
                    issues.push(FieldIssue::error(
                        "crypto.amount",
                        "amount must be positive",
                    ));
                } else if amount.round_dp(8) != amount {
                    issues.push(FieldIssue::error(
                        "crypto.amount",
                        "Bitcoin amounts have at most 8 decimal places",
                    ));
                }
            }
        }
        CryptoScheme::Ethereum => {
            match eip55_status(address) {
                Eip55Status::Valid => {}
                Eip55Status::Invalid => issues.push(FieldIssue::error(
                    "crypto.address",
                    "not a valid EIP-55 address",
                )),
                Eip55Status::BadChecksum => issues.push(FieldIssue::warning(
                    "crypto.address",
                    "EIP-55 checksum does not match; the address may be mistyped",
                )),
            }
            if let Some(amount) = amount {
                if amount <= Decimal::ZERO {
                    issues.push(FieldIssue::error(
                        "crypto.amount",
                        "amount must be positive",
                    ));
                } else if amount != amount.trunc() {
                    issues.push(FieldIssue::error(
                        "crypto.amount",
                        "EIP-681 value is in wei and must be a whole number",
                    ));
                }
            }
            if label.is_some() {
                issues.push(FieldIssue::warning(
                    "crypto.label",
                    "labels are a BIP-21 feature; ignored for Ethereum",
                ));
            }
        }
    }
    issues
}

/// Validate a Bitcoin address: bech32/bech32m (BIP-350 for v1+ outputs) or
/// base58check with version byte 0x00 (P2PKH) or 0x05 (P2SH).
fn valid_bitcoin_address(address: &str) -> bool {
    if ["bc1", "tb1", "bcrt1"]
        .iter()
        .any(|prefix| address.to_ascii_lowercase().starts_with(prefix))
    {
        // segwit::decode verifies the bech32(m) checksum and rejects mixed case.
        let Ok((hrp, _version, program)) = bech32::segwit::decode(address) else {
            return false;
        };
        return matches!(hrp.as_str(), "bc" | "tb" | "bcrt") && !program.is_empty();
    }
    if address.len() < 26 || address.len() > 35 {
        return false;
    }
    // base58check; `with_check(None)` verifies the checksum without pinning the
    // version byte, which the decoded payload is checked for explicitly.
    bs58::decode(address)
        .with_check(None)
        .into_vec()
        .is_ok_and(|v| v.len() == 21 && matches!(v[0], 0x00 | 0x05))
}

enum Eip55Status {
    Valid,
    /// Wrong format (not 0x + 40 hex).
    Invalid,
    /// Right format, mixed case, checksum mismatch.
    BadChecksum,
}

fn eip55_status(address: &str) -> Eip55Status {
    let Some(hex) = address.strip_prefix("0x") else {
        return Eip55Status::Invalid;
    };
    if hex.len() != 40 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Eip55Status::Invalid;
    }
    let has_lower = hex.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = hex.bytes().any(|b| b.is_ascii_uppercase());
    if !has_lower || !has_upper {
        return Eip55Status::Valid; // all-lowercase/all-uppercase: no checksum claimed
    }
    // EIP-55: uppercase exactly where the corresponding nibble of the Keccak-256
    // hash of the lowercase address is >= 8.
    let lower = hex.to_ascii_lowercase();
    let mut hash = [0u8; 32];
    let mut hasher = tiny_keccak::Keccak::v256();
    tiny_keccak::Hasher::update(&mut hasher, lower.as_bytes());
    tiny_keccak::Hasher::finalize(hasher, &mut hash);
    let mut expected = String::with_capacity(40);
    for (i, c) in lower.bytes().enumerate() {
        let nibble = if i % 2 == 0 {
            hash[i / 2] >> 4
        } else {
            hash[i / 2] & 0x0F
        };
        if nibble >= 8 {
            expected.push(char::from(c.to_ascii_uppercase()));
        } else {
            expected.push(char::from(c));
        }
    }
    if expected == hex {
        Eip55Status::Valid
    } else {
        Eip55Status::BadChecksum
    }
}

pub(crate) fn parse(scheme: CryptoScheme, rest: &str) -> Option<Payload> {
    let (address, query) = rest.split_once('?').unwrap_or((rest, ""));
    if address.is_empty() {
        return None;
    }
    let mut amount = None;
    let mut label = None;
    if !query.is_empty() {
        for param in query.split('&') {
            let (key, value) = param.split_once('=')?;
            match (scheme, key) {
                (CryptoScheme::Bitcoin, "amount") => {
                    amount = Decimal::from_str_exact(value).ok();
                }
                (CryptoScheme::Bitcoin, "label") => {
                    label = Some(percent_decode(value));
                }
                (CryptoScheme::Ethereum, "value") => {
                    amount = Decimal::from_str_exact(value).ok();
                }
                _ => {}
            }
        }
    }
    Some(Payload::Crypto {
        scheme,
        address: address.to_string(),
        amount,
        label,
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
    fn bitcoin_golden() {
        // BIP-21 example address (valid base58check).
        let payload = Payload::Crypto {
            scheme: CryptoScheme::Bitcoin,
            address: "1BoatSLRHtKNngkdXEeobR76b53LETtpyT".into(),
            amount: Some(dec(1050, 3)),
            label: Some("coffee & cake".into()),
        };
        assert_eq!(
            payload.serialize(),
            "bitcoin:1BoatSLRHtKNngkdXEeobR76b53LETtpyT?amount=1.05000000&label=coffee%20%26%20cake"
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn ethereum_golden() {
        let payload = Payload::Crypto {
            scheme: CryptoScheme::Ethereum,
            address: "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed".into(),
            amount: Some(dec(1_000_000_000_000_000_000, 0)),
            label: None,
        };
        assert_eq!(
            payload.serialize(),
            "ethereum:0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed?value=1000000000000000000"
        );
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn bech32_addresses_validate() {
        // BIP-173 valid example (v0, 20-byte program).
        assert!(valid_bitcoin_address(
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"
        ));
        // BIP-173's famous *invalid* example (bad checksum) must not validate.
        assert!(!valid_bitcoin_address(
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kg3g4ty"
        ));
        assert!(!valid_bitcoin_address("bc1notanaddress"));
    }

    #[test]
    fn base58check_accepts_p2pkh_and_p2sh() {
        // P2PKH (version 0x00) and P2SH (version 0x05), both base58check-valid.
        assert!(valid_bitcoin_address("1BoatSLRHtKNngkdXEeobR76b53LETtpyT"));
        assert!(valid_bitcoin_address("3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy"));
        // A P2SH address must also survive a full round trip.
        let payload = Payload::Crypto {
            scheme: CryptoScheme::Bitcoin,
            address: "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy".into(),
            amount: None,
            label: None,
        };
        assert!(payload.validate().is_empty());
        assert_eq!(
            Payload::parse(&payload.serialize()).as_ref(),
            Some(&payload)
        );
    }

    #[test]
    fn eip55_checksum_is_checked() {
        // EIP-55's own example (mixed case, correct).
        assert!(matches!(
            eip55_status("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"),
            Eip55Status::Valid
        ));
        // All-lowercase: no checksum claimed, accepted.
        assert!(matches!(
            eip55_status("0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed"),
            Eip55Status::Valid
        ));
        // Mixed case with a flipped character: bad checksum, warning.
        assert!(matches!(
            eip55_status("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAeD"),
            Eip55Status::BadChecksum
        ));
        assert!(matches!(eip55_status("0x1234"), Eip55Status::Invalid));
    }

    #[test]
    fn bad_checksum_warns_not_errors() {
        let payload = Payload::Crypto {
            scheme: CryptoScheme::Ethereum,
            address: "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAeD".into(),
            amount: None,
            label: None,
        };
        assert!(
            payload
                .validate()
                .iter()
                .any(|i| i.field == "crypto.address" && i.severity == Severity::Warning)
        );
    }

    #[test]
    fn fractional_wei_is_an_error() {
        let payload = Payload::Crypto {
            scheme: CryptoScheme::Ethereum,
            address: "0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed".into(),
            amount: Some(dec(15, 1)),
            label: None,
        };
        assert!(
            payload
                .validate()
                .iter()
                .any(|i| i.field == "crypto.amount")
        );
    }
}
