use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};

use super::*;
use crate::SecretValue;

const VECTORS: &str = include_str!("../../tests/vectors/verification.json");

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

/// Every vector of the standard, below the store policy (WH-17 allows no `hush`).
mod vectors {
    use super::*;

    const VECTOR_COUNT: usize = 49;

    #[test]
    fn every_vector_gives_the_stated_result() {
        let doc: Value = serde_json::from_str(VECTORS).unwrap();
        let cases = doc["cases"].as_array().unwrap();
        // The exact count: a vector that disappears from the file fails here.
        assert_eq!(cases.len(), VECTOR_COUNT);
        let mut via_public = 0;
        for c in cases {
            let id = c["id"].as_str().unwrap();
            let cfg = load_config(&c["scheme"]).unwrap_or_else(|e| panic!("{id}: {e}"));
            let pairs: Vec<(String, String)> = c["headers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    (
                        p[0].as_str().unwrap().to_owned(),
                        p[1].as_str().unwrap().to_owned(),
                    )
                })
                .collect();
            let refs: Vec<(&str, &str)> = pairs
                .iter()
                .map(|(a, b)| (a.as_str(), b.as_str()))
                .collect();
            let view = HeaderView::from_strs(&refs).unwrap();
            let secrets: Vec<&str> = c["secrets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap())
                .collect();
            let keys: Vec<&[u8]> = secrets.iter().map(|s| s.as_bytes()).collect();
            let body = c["body"].as_str().unwrap().as_bytes();
            let now = at(c["now"].as_u64().unwrap());
            let r = verify_keyed(&cfg, &view, body, &keys, now);
            // Where the secrets pass the store rules (6 bytes or more, WH-17), the same
            // vector must give the same result through the public `verify`. The Shopify,
            // WooCommerce and generic vectors use the published short secrets (`hush`,
            // `woo-secret`, `generic-secret`), which the store policy refuses, so only
            // Standard Webhooks vectors can run there.
            let values: Result<Vec<SecretValue>, _> = secrets
                .iter()
                .map(|s| SecretValue::from_slice(s.as_bytes()))
                .collect();
            if let Ok(values) = values
                && let Ok(set) = SecretSet::new(values)
                && cfg.check_secrets(&set).is_ok()
            {
                assert_eq!(
                    verify(&cfg, &view, body, &set, now),
                    r,
                    "{id} (public verify)"
                );
                via_public += 1;
            }
            match c["expect"].as_str().unwrap() {
                "accept" => {
                    let v = r.unwrap_or_else(|e| panic!("{id}: {e}"));
                    if let Some(m) = c.get("matched") {
                        let want = if m == "previous" {
                            SecretIndex::Previous
                        } else {
                            SecretIndex::Current
                        };
                        assert_eq!(v.matched(), want, "{id}");
                    }
                    if let Some(d) = c.get("delivery_id") {
                        assert_eq!(v.delivery_id(), d.as_str(), "{id}");
                    }
                    if let Some(s) = c.get("id_signed") {
                        assert_eq!(Some(v.id_signed()), s.as_bool(), "{id}");
                    }
                    if let Some(t) = c.get("timestamp") {
                        assert_eq!(v.timestamp(), Some(at(t.as_u64().unwrap())), "{id}");
                    }
                }
                _ => {
                    // A reject names its reason: a vector that fails for another reason fails.
                    let want = c["error"]
                        .as_str()
                        .unwrap_or_else(|| panic!("{id}: no error"));
                    assert_eq!(format!("{:?}", r.unwrap_err()), want, "{id}");
                }
            }
        }
        assert!(
            via_public >= 17,
            "only {via_public} vectors ran through verify"
        );
    }

    #[test]
    fn error_kinds_of_the_standard_vectors() {
        let cfg = VerifyConfig::new(Scheme::StandardWebhooks);
        let s1: &[&[u8]] = &[b"whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw"];
        let sig = "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=";
        let run = |ts: &str, now: u64, sig: &str| {
            let hs = [
                ("webhook-id", "m"),
                ("webhook-timestamp", ts),
                ("webhook-signature", sig),
            ];
            let view = HeaderView::from_strs(&hs).unwrap();
            verify_keyed(&cfg, &view, b"x", s1, at(now))
        };
        assert_eq!(
            run("1614265330", 1_614_265_631, sig),
            Err(VerifyError::TimestampOutOfWindow)
        );
        assert_eq!(run("0x60", 1, sig), Err(VerifyError::Malformed));
        let nine = [sig; 9].join(" ");
        assert_eq!(
            run("1614265330", 1_614_265_330, &nine),
            Err(VerifyError::TooManyCandidates)
        );
        assert_eq!(
            run("1614265330", 1_614_265_330, &format!("v1a,{}", &sig[3..])),
            Err(VerifyError::Mismatch)
        );
    }
}

#[test]
fn raw_bytes_unchanged() {
    // The same text with a different line ending is a different body and fails.
    let cfg = VerifyConfig::new(Scheme::Shopify);
    let sig = "D0UMXmhjwBRi4y66TmhJrDlhQABD7zI2fm3p6/QLMo8=";
    let hs = [("X-Shopify-Hmac-Sha256", sig)];
    let view = HeaderView::from_strs(&hs).unwrap();
    let body = br#"{"id":820982911946154508,"email":"jon@example.com"}"#;
    assert!(verify_keyed(&cfg, &view, body, &[b"hush"], at(0)).is_ok());
    let mut crlf = body.to_vec();
    crlf.extend_from_slice(b"\r\n");
    assert!(verify_keyed(&cfg, &view, &crlf, &[b"hush"], at(0)).is_err());
}

#[test]
fn all_candidates_evaluated() {
    // The first candidate matches the first key; every pair is still compared.
    let tags = vec![vec![1_u8; 32], vec![2_u8; 32]];
    let cands: Vec<Vec<u8>> = vec![vec![1; 32], vec![3; 32], vec![4; 32], vec![2; 32]];
    let mut n = 0;
    assert_eq!(match_tags(&tags, &cands, &mut n), Some(0));
    assert_eq!(n, 8);
    let mut n = 0;
    assert_eq!(match_tags(&tags, &[vec![9; 32]], &mut n), None);
    assert_eq!(n, 2);
}

#[test]
fn no_string_compare() {
    let src = include_str!("../verify.rs");
    let production = src.split("#[cfg(test)]").next().unwrap();
    for pat in [
        "tag ==",
        "== tag",
        "sig ==",
        "== sig",
        "digest ==",
        "== digest",
        "mac ==",
        "== mac",
        "candidate ==",
        "== cand",
    ] {
        // `== signature_key` compares a field name, not a signature: only a whole word counts.
        for (at, _) in production.match_indices(pat) {
            let boundary = |c: char| !(c.is_alphanumeric() || c == '_');
            let edge = if pat.starts_with("==") {
                production[at + pat.len()..].chars().next()
            } else {
                production[..at].chars().next_back()
            };
            assert!(
                !edge.is_none_or(boundary),
                "comparison on a signature type: {pat}"
            );
        }
    }
}

#[test]
fn unsigned_timestamp_ignored() {
    let cfg = VerifyConfig::new(Scheme::Shopify);
    let sig = "Knm8rWjeSXNIt2H0AOMT7DQ8/YSy8sQi/pEjbuUmGMs=";
    for ts in ["1999-01-01T00:00:00Z", "garbage", "9".repeat(40).as_str()] {
        let hs = [
            ("X-Shopify-Hmac-Sha256", sig),
            ("X-Shopify-Triggered-At", ts),
        ];
        let view = HeaderView::from_strs(&hs).unwrap();
        assert!(verify_keyed(&cfg, &view, b"", &[b"hush"], at(4_000_000_000)).is_ok());
    }
}

#[test]
fn rotation_unknown_secret_rejected() {
    let cfg = VerifyConfig::new(Scheme::Shopify);
    let hs = [(
        "X-Shopify-Hmac-Sha256",
        "Knm8rWjeSXNIt2H0AOMT7DQ8/YSy8sQi/pEjbuUmGMs=",
    )];
    let view = HeaderView::from_strs(&hs).unwrap();
    assert_eq!(
        verify_keyed(&cfg, &view, b"", &[b"nope1", b"nope2"], at(0)),
        Err(VerifyError::Mismatch)
    );
    let v = verify_keyed(&cfg, &view, b"", &[b"nope1", b"hush"], at(0)).unwrap();
    assert_eq!(v.matched(), SecretIndex::Previous);
    assert_eq!(
        verify_keyed(&cfg, &view, b"", &[], at(0)),
        Err(VerifyError::Unsupported)
    );
    assert_eq!(
        verify_keyed(&cfg, &view, b"", &[b"a", b"b", b"c"], at(0)),
        Err(VerifyError::Unsupported)
    );
}

#[test]
fn body_over_the_ceiling_is_refused() {
    let cfg = VerifyConfig::new(Scheme::Shopify);
    let hs = [(
        "X-Shopify-Hmac-Sha256",
        "Knm8rWjeSXNIt2H0AOMT7DQ8/YSy8sQi/pEjbuUmGMs=",
    )];
    let view = HeaderView::from_strs(&hs).unwrap();
    let big = vec![0_u8; MAX_BODY_BYTES + 1];
    assert_eq!(
        verify_keyed(&cfg, &view, &big, &[b"hush"], at(0)),
        Err(VerifyError::TooLarge)
    );
}

#[test]
fn header_limits_and_hygiene() {
    let many: Vec<(String, String)> = (0..=MAX_HEADERS)
        .map(|i| (format!("h{i}"), "v".into()))
        .collect();
    let refs: Vec<(&str, &str)> = many.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    assert_eq!(
        HeaderView::from_strs(&refs).unwrap_err(),
        HeaderError::TooMany
    );
    assert_eq!(
        HeaderView::from_strs(&[("bad name", "v")]).unwrap_err(),
        HeaderError::BadName
    );
    let long = "a".repeat(MAX_HEADER_VALUE_BYTES + 1);
    assert_eq!(
        HeaderView::from_strs(&[("h", long.as_str())]).unwrap_err(),
        HeaderError::ValueTooLong
    );
    // Non-printable bytes fail on read; other headers are not affected.
    let v = HeaderView::new([
        ("a", b"ok".as_slice()),
        ("b", b"x\x01y".as_slice()),
        ("c", "é".as_bytes()),
    ])
    .unwrap();
    assert_eq!(v.get("A").unwrap(), Some("ok"));
    assert_eq!(v.get("b"), Err(VerifyError::Malformed));
    assert_eq!(v.get("c"), Err(VerifyError::Malformed));
    assert_eq!(v.get("zz").unwrap(), None);
    // Debug never shows values.
    assert!(!format!("{v:?}").contains("ok"));
}

#[test]
fn header_limits_for_the_signature() {
    let cfg = VerifyConfig::new(Scheme::Shopify);
    let long = "A".repeat(MAX_SIGNATURE_HEADER_BYTES + 1);
    let hs = [("X-Shopify-Hmac-Sha256", long.as_str())];
    let view = HeaderView::from_strs(&hs).unwrap();
    assert_eq!(
        verify_keyed(&cfg, &view, b"", &[b"hush"], at(0)),
        Err(VerifyError::TooLarge)
    );
}

#[test]
fn base64_strict() {
    let d = |t: &str| decode_digest(Encoding::Base64, t, 32);
    let good = "D0UMXmhjwBRi4y66TmhJrDlhQABD7zI2fm3p6/QLMo8=";
    assert!(d(good).is_some());
    assert!(d(good.trim_end_matches('=')).is_none());
    assert!(d(&format!("{good}=")).is_none());
    assert!(d("D0UMXmhjwBRi4y66TmhJrDlhQABD7zI2fm3p6_QLMo8=").is_none());
    assert!(decode_digest(Encoding::Hex, "zz", 1).is_none());
    assert!(decode_digest(Encoding::Hex, "0", 1).is_none());
}

#[test]
fn generic_signed_id_is_a_signed_key() {
    use hmac::{Hmac, Mac};
    let cfg = load_config(&json!({
        "scheme":"hmac","signature_header":"x-sig","signed_parts":["id","body"],"id_header":"x-id"
    }))
    .unwrap();
    assert!(cfg.signs_id());
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(b"generic-secret").unwrap();
    m.update(b"evt-1.body");
    let hex: String = m
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let hs = [("x-sig", hex.as_str()), ("x-id", "evt-1")];
    let view = HeaderView::from_strs(&hs).unwrap();
    let v = verify_keyed(&cfg, &view, b"body", &[b"generic-secret"], at(0)).unwrap();
    assert!(v.id_signed());
    assert_eq!(v.delivery_id(), Some("evt-1"));
    // A different id header value breaks the MAC: the id is covered.
    let hs = [("x-sig", hex.as_str()), ("x-id", "evt-2")];
    let view = HeaderView::from_strs(&hs).unwrap();
    assert!(verify_keyed(&cfg, &view, b"body", &[b"generic-secret"], at(0)).is_err());
}

#[test]
fn bad_unsigned_id_is_dropped_not_keyed() {
    let cfg = VerifyConfig::new(Scheme::Shopify);
    let long = "x".repeat(257);
    let hs = [
        (
            "X-Shopify-Hmac-Sha256",
            "Knm8rWjeSXNIt2H0AOMT7DQ8/YSy8sQi/pEjbuUmGMs=",
        ),
        ("X-Shopify-Webhook-Id", long.as_str()),
    ];
    let view = HeaderView::from_strs(&hs).unwrap();
    let v = verify_keyed(&cfg, &view, b"", &[b"hush"], at(0)).unwrap();
    assert_eq!(v.delivery_id(), None);
    assert!(v.id_discarded());
    assert!(!v.id_signed());
}

#[test]
fn rfc3339_and_millis() {
    assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        parse_rfc3339("2023-11-14T22:13:20Z"),
        Some(1_700_000_000_000)
    );
    assert_eq!(
        parse_rfc3339("2023-11-14T23:13:20.5+01:00"),
        Some(1_700_000_000_500)
    );
    for bad in [
        "2023-13-14T22:13:20Z",
        "2023-02-30T00:00:00Z",
        "2023-11-14 22:13:20Z",
        "2023-11-14T22:13:20",
        "2023-11-14T24:00:00Z",
        "2023-11-14T22:13:20+0100",
    ] {
        assert_eq!(parse_rfc3339(bad), None, "{bad}");
    }
    assert_eq!(
        parse_timestamp(TimestampFormat::UnixMillis, "1700000000123"),
        Ok(1_700_000_000_123)
    );
    assert!(parse_timestamp(TimestampFormat::UnixSeconds, "-5").is_err());
}

// ---- configuration -------------------------------------------------------------------

mod config {
    use super::*;

    fn hmac(extra: Value) -> Value {
        let mut base = json!({"scheme":"hmac","signature_header":"x-sig"});
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    #[test]
    fn rejects_sha1() {
        assert_eq!(
            load_config(&hmac(json!({"algorithm":"sha1"}))),
            Err(ConfigError::UnsupportedAlgorithm)
        );
        assert_eq!(
            load_config(&hmac(json!({"algorithm":"md5"}))),
            Err(ConfigError::UnsupportedAlgorithm)
        );
    }

    #[test]
    fn rejects_unknown_algorithm_and_keys() {
        assert_eq!(
            load_config(&hmac(json!({"algorithm":"blake"}))),
            Err(ConfigError::UnsupportedAlgorithm)
        );
        assert_eq!(
            load_config(&hmac(json!({"surprise":1}))),
            Err(ConfigError::UnknownKey)
        );
        assert_eq!(
            load_config(&json!({"scheme":"shopify","signature_header":"x"})),
            Err(ConfigError::UnknownKey)
        );
        assert_eq!(
            load_config(&json!({"scheme":"nope"})),
            Err(ConfigError::UnknownScheme)
        );
        assert_eq!(load_config(&json!("shopify")), Err(ConfigError::Invalid));
    }

    #[test]
    fn tolerance_range_enforced_at_load() {
        for (secs, ok) in [(29, false), (30, true), (86_400, true), (86_401, false)] {
            let r = load_config(&json!({"scheme":"shopify","tolerance_secs":secs}));
            assert_eq!(r.is_ok(), ok, "{secs}");
        }
        assert_eq!(
            load_config(&json!({"scheme":"shopify"})).unwrap().tolerance,
            DEFAULT_TOLERANCE
        );
    }

    #[test]
    fn signed_parts_rules() {
        assert_eq!(
            load_config(&hmac(json!({"signed_parts":["id","body"]}))),
            Err(ConfigError::IdNeedsHeader)
        );
        assert_eq!(
            load_config(&hmac(json!({"signed_parts":["timestamp","body"]}))),
            Err(ConfigError::TimestampNeedsSource)
        );
        assert!(
            load_config(&hmac(
                json!({"signed_parts":["timestamp","body"],"timestamp_header":"x-ts"})
            ))
            .is_ok()
        );
        let nine = vec!["body"; 9];
        assert_eq!(
            load_config(&hmac(json!({"signed_parts":nine}))),
            Err(ConfigError::BadSignedParts)
        );
        let long = format!("literal:{}", "a".repeat(65));
        assert_eq!(
            load_config(&hmac(json!({"signed_parts":[long]}))),
            Err(ConfigError::BadSignedParts)
        );
        assert_eq!(
            load_config(&hmac(json!({"signed_parts":["nope"]}))),
            Err(ConfigError::BadSignedParts)
        );
        assert_eq!(
            load_config(&json!({"scheme":"hmac"})),
            Err(ConfigError::MissingField)
        );
    }

    #[test]
    fn short_inbound_secret_rejected() {
        let set =
            |s: &str| SecretSet::new(vec![SecretValue::from_slice(s.as_bytes()).unwrap()]).unwrap();
        let woo = VerifyConfig::new(Scheme::WooCommerce);
        assert_eq!(
            woo.check_secrets(&set("woo-secret")),
            Err(ConfigError::SecretTooShort)
        );
        assert!(woo.check_secrets(&set(&"w".repeat(32))).is_ok());
        let generic = load_config(&hmac(json!({}))).unwrap();
        assert_eq!(
            generic.check_secrets(&set(&"g".repeat(31))),
            Err(ConfigError::SecretTooShort)
        );
        assert!(generic.check_secrets(&set(&"g".repeat(32))).is_ok());
        // Decoded length counts: 32 hex characters are 16 bytes.
        let hexed = load_config(&hmac(json!({"secret_encoding":"hex"}))).unwrap();
        assert_eq!(
            hexed.check_secrets(&set(&"ab".repeat(16))),
            Err(ConfigError::SecretTooShort)
        );
        assert!(hexed.check_secrets(&set(&"ab".repeat(32))).is_ok());
        // Platform-issued secrets are accepted as given.
        assert!(
            VerifyConfig::new(Scheme::Shopify)
                .check_secrets(&set("hush-hush"))
                .is_ok()
        );
        assert!(
            VerifyConfig::new(Scheme::StandardWebhooks)
                .check_secrets(&set("whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw"))
                .is_ok()
        );
        assert_eq!(
            VerifyConfig::new(Scheme::StandardWebhooks).check_secrets(&set("no-prefix-secret")),
            Err(ConfigError::SecretUndecodable)
        );
    }

    #[test]
    fn verify_applies_the_secret_policy() {
        // A short WooCommerce secret never verifies through the public entry point.
        let cfg = VerifyConfig::new(Scheme::WooCommerce);
        let set = SecretSet::new(vec![SecretValue::from_slice(b"woo-secret").unwrap()]).unwrap();
        let hs = [(
            "X-WC-Webhook-Signature",
            "S0g5m+VMPhwuLo+x2434p+osi6bS8qxoGOYbEUDY3OQ=",
        )];
        let view = HeaderView::from_strs(&hs).unwrap();
        let body = br#"{"id":727,"status":"processing","total":"20.00"}"#;
        assert_eq!(
            verify(&cfg, &view, body, &set, at(0)),
            Err(VerifyError::Unsupported)
        );
        assert!(verify_keyed(&cfg, &view, body, &[b"woo-secret"], at(0)).is_ok());
    }

    #[test]
    fn woocommerce_requires_secret() {
        let woo = VerifyConfig::new(Scheme::WooCommerce);
        assert_eq!(
            woo.check_connection(None),
            Err(ConfigError::WooCommerceRequiresSecret)
        );
        let shop = VerifyConfig::new(Scheme::Shopify);
        assert_eq!(
            shop.check_connection(None),
            Err(ConfigError::SecretRequired)
        );
        let r = SecretRef::parse("woo_secret").unwrap();
        assert!(woo.check_connection(Some(&r)).is_ok());
    }
}

#[test]
fn errors_and_debug_carry_no_secret() {
    let canary = "CANARY_9f3c_SECRET";
    let cfg = VerifyConfig::new(Scheme::Shopify);
    let hs = [("X-Shopify-Hmac-Sha256", canary)];
    let view = HeaderView::from_strs(&hs).unwrap();
    let err =
        verify_keyed(&cfg, &view, canary.as_bytes(), &[canary.as_bytes()], at(0)).unwrap_err();
    assert!(!format!("{err} {err:?} {view:?}").contains(canary));
    let set = SecretSet::new(vec![SecretValue::from_slice(canary.as_bytes()).unwrap()]).unwrap();
    assert!(!format!("{set:?}").contains(canary));
}

// ---- load-time shapes of the generic scheme ------------------------------------------

mod signed_parts {
    use super::*;

    fn cfg(extra: Value) -> Result<VerifyConfig, ConfigError> {
        let mut base = json!({"scheme":"hmac","signature_header":"x-sig","id_header":"x-id",
            "timestamp_header":"x-ts"});
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        load_config(&base)
    }

    /// One refusal per shape that would not cover the body (premium M1).
    #[test]
    fn signed_parts_must_cover_body_once() {
        for parts in [
            json!(["literal:x"]),
            json!(["timestamp"]),
            json!(["id"]),
            json!(["id", "timestamp"]),
            json!(["body", "body"]),
            json!(["body", "id", "id"]),
            json!(["body", "timestamp", "timestamp"]),
            json!(["body", "literal:x"]),
            json!([]),
        ] {
            assert_eq!(
                cfg(json!({ "signed_parts": parts })),
                Err(ConfigError::BadSignedParts),
                "{parts}"
            );
        }
        for parts in [
            json!(["body"]),
            json!(["id", "timestamp", "body"]),
            json!(["timestamp", "body"]),
        ] {
            assert!(cfg(json!({ "signed_parts": parts })).is_ok(), "{parts}");
        }
    }

    #[test]
    fn separator_rules() {
        assert_eq!(
            cfg(json!({"separator":""})),
            Err(ConfigError::BadSignedParts)
        );
        assert_eq!(
            cfg(json!({"separator":"x".repeat(65)})),
            Err(ConfigError::BadSignedParts)
        );
        assert!(cfg(json!({"separator":"x".repeat(64)})).is_ok());
        // A comma in a prefix could never match a header that is split at commas.
        assert_eq!(cfg(json!({"prefix":"a,b="})), Err(ConfigError::Invalid));
    }

    #[test]
    fn id_or_timestamp_containing_the_separator_is_refused() {
        use hmac::{Hmac, Mac};
        let c = cfg(json!({"signed_parts":["id","body"]})).unwrap();
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(b"generic-secret").unwrap();
        m.update(b"ab.cB");
        let hex: String = m
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        // The MAC is valid for id `ab` and body `cB` joined with `.`, but an id with the
        // separator inside would allow the shift: refused before any MAC.
        let hs = [("x-sig", hex.as_str()), ("x-id", "ab.c")];
        let view = HeaderView::from_strs(&hs).unwrap();
        assert_eq!(
            verify_keyed(&c, &view, b"B", &[b"generic-secret"], at(0)),
            Err(VerifyError::Malformed)
        );
        let c = cfg(json!({"signed_parts":["timestamp","body"],"separator":"|"})).unwrap();
        let hs = [("x-sig", hex.as_str()), ("x-ts", "1|2")];
        let view = HeaderView::from_strs(&hs).unwrap();
        assert_eq!(
            verify_keyed(&c, &view, b"B", &[b"generic-secret"], at(1)),
            Err(VerifyError::Malformed)
        );
    }

    #[test]
    fn standard_webhooks_id_with_a_dot_is_refused() {
        let cfg = VerifyConfig::new(Scheme::StandardWebhooks);
        let hs = [
            ("webhook-id", "msg.1"),
            ("webhook-timestamp", "1614265330"),
            (
                "webhook-signature",
                "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=",
            ),
        ];
        let view = HeaderView::from_strs(&hs).unwrap();
        let k: &[&[u8]] = &[b"whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw"];
        assert_eq!(
            verify_keyed(&cfg, &view, b"x", k, at(1_614_265_330)),
            Err(VerifyError::Malformed)
        );
    }
}

// ---- rules that need a direct test (each guards a fail-closed limit) ------------------

mod limits {
    use super::*;

    fn generic_kv() -> VerifyConfig {
        load_config(
            &json!({"scheme":"hmac","signature_header":"x-sig","format":"key_value",
            "timestamp_key":"t","signature_key":"v1","signed_parts":["timestamp","body"]}),
        )
        .unwrap()
    }

    fn run(cfg: &VerifyConfig, header: &str) -> Result<Verified, VerifyError> {
        let hs = [("x-sig", header)];
        let view = HeaderView::from_strs(&hs).unwrap();
        verify_keyed(cfg, &view, b"b", &[b"generic-secret"], at(100))
    }

    const HEX: &str = "00000000000000000000000000000000000000000000000000000000000000";

    #[test]
    fn key_value_segment_limit() {
        // 17 segments, none a signature: over the 16-segment bound.
        let h = (0..17)
            .map(|i| format!("k{i}=1"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            run(&generic_kv(), &h).unwrap_err(),
            VerifyError::TooManyCandidates
        );
        // 16 segments pass the bound (and then fail for another reason).
        let h = (0..16)
            .map(|i| format!("k{i}=1"))
            .collect::<Vec<_>>()
            .join(",");
        assert_ne!(
            run(&generic_kv(), &h).unwrap_err(),
            VerifyError::TooManyCandidates
        );
    }

    #[test]
    fn key_value_signature_entry_limit() {
        let sigs = |n: usize| {
            let v: Vec<String> = (0..n).map(|_| format!("v1={HEX}00")).collect();
            format!("t=100,{}", v.join(","))
        };
        assert_eq!(
            run(&generic_kv(), &sigs(9)).unwrap_err(),
            VerifyError::TooManyCandidates
        );
        assert_eq!(
            run(&generic_kv(), &sigs(8)).unwrap_err(),
            VerifyError::Mismatch
        );
    }

    #[test]
    fn duplicate_timestamp_key_is_malformed() {
        let h = format!("t=100,t=100,v1={HEX}00");
        assert_eq!(run(&generic_kv(), &h).unwrap_err(), VerifyError::Malformed);
    }

    #[test]
    fn whsec_key_length_16_to_64() {
        use base64::Engine as _;
        let secret = |n: usize| format!("whsec_{}", STANDARD.encode(vec![7_u8; n]));
        let cfg = VerifyConfig::new(Scheme::StandardWebhooks);
        let hs = [
            ("webhook-id", "m"),
            ("webhook-timestamp", "100"),
            (
                "webhook-signature",
                "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=",
            ),
        ];
        let view = HeaderView::from_strs(&hs).unwrap();
        for (n, ok) in [(15, false), (16, true), (64, true), (65, false)] {
            let s = secret(n);
            let r = verify_keyed(&cfg, &view, b"x", &[s.as_bytes()], at(100));
            // A usable key gets as far as the comparison; an unusable one is refused.
            let want = if ok {
                VerifyError::Mismatch
            } else {
                VerifyError::Unsupported
            };
            assert_eq!(r.unwrap_err(), want, "{n} bytes");
        }
    }

    #[test]
    fn empty_webhook_id_is_malformed() {
        let cfg = VerifyConfig::new(Scheme::StandardWebhooks);
        let hs = [
            ("webhook-id", ""),
            ("webhook-timestamp", "100"),
            (
                "webhook-signature",
                "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=",
            ),
        ];
        let view = HeaderView::from_strs(&hs).unwrap();
        let k: &[&[u8]] = &[b"whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw"];
        assert_eq!(
            verify_keyed(&cfg, &view, b"x", k, at(100)).unwrap_err(),
            VerifyError::Malformed
        );
    }

    /// WH-09: an unsigned id that is repeated or not printable falls back to the digest key
    /// and does not refuse a verified delivery.
    #[test]
    fn bad_unsigned_id_header_does_not_fail_a_verified_delivery() {
        let cfg = VerifyConfig::new(Scheme::Shopify);
        let sig = "Knm8rWjeSXNIt2H0AOMT7DQ8/YSy8sQi/pEjbuUmGMs=";
        let repeated = [
            ("X-Shopify-Hmac-Sha256", sig),
            ("X-Shopify-Webhook-Id", "a"),
            ("X-Shopify-Webhook-Id", "b"),
        ];
        let ctl = HeaderView::new([
            ("X-Shopify-Hmac-Sha256", sig.as_bytes()),
            ("X-Shopify-Webhook-Id", b"a\x01b".as_slice()),
        ])
        .unwrap();
        let rep = HeaderView::from_strs(&repeated).unwrap();
        for view in [&rep, &ctl] {
            let v = verify_keyed(&cfg, view, b"", &[b"hush"], at(0)).unwrap();
            assert_eq!(v.delivery_id(), None);
            assert!(v.id_discarded());
            assert!(!v.id_signed());
        }
    }
}
