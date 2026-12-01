//! Secrets: the length rule, the redacting `Debug`, wiping, the fake store, and a scan of
//! every printable form of the types against needles built from the actual value.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use reyin_flow::testing::{FakeSecrets, block_on};
use reyin_flow::{SecretError, SecretRef, SecretStore, SecretValue, StoreError, limits};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

const CANARY: &[u8] = b"CANARY-7e1d9b04-not-a-real-secret";

fn hex(b: &[u8], upper: bool) -> String {
    b.iter()
        .map(|x| {
            if upper {
                format!("{x:02X}")
            } else {
                format!("{x:02x}")
            }
        })
        .collect()
}

fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Needles built from the actual value: the text, its encodings and its plain digests.
fn needles(v: &[u8]) -> Vec<String> {
    let sha = Sha256::digest(v);
    vec![
        String::from_utf8_lossy(v).into_owned(),
        hex(v, false),
        hex(v, true),
        base64(v),
        hex(&sha, false),
        hex(&sha, true),
        base64(&sha),
        hex(&v.iter().rev().copied().collect::<Vec<_>>(), false),
    ]
}

fn leaks(text: &str, v: &[u8]) -> bool {
    needles(v).iter().any(|n| text.contains(n.as_str()))
}

#[test]
fn secret_length_rule() {
    assert_eq!(
        SecretValue::new(vec![b'a'; 5]).unwrap_err(),
        SecretError::TooShort
    );
    assert!(SecretValue::new(vec![b'a'; limits::MIN_SECRET_BYTES]).is_ok());
    assert!(SecretValue::new(vec![b'a'; limits::MAX_SECRET_BYTES]).is_ok());
    assert_eq!(
        SecretValue::new(vec![b'a'; limits::MAX_SECRET_BYTES + 1]).unwrap_err(),
        SecretError::TooLong
    );
    assert_eq!(
        SecretValue::from_slice(b"").unwrap_err(),
        SecretError::TooShort
    );
    // The limit is checked before the slice is copied.
    let big = vec![0u8; limits::MAX_SECRET_BYTES + 1];
    assert_eq!(
        SecretValue::from_slice(&big).unwrap_err(),
        SecretError::TooLong
    );
}

#[test]
fn secret_debug_is_redacted() {
    let v = SecretValue::from_slice(CANARY).unwrap();
    assert_eq!(format!("{v:?}"), "<redacted>");
    assert_eq!(format!("{v:#?}"), "<redacted>");
    assert_eq!(format!("{:?}", Some(&v)), "Some(<redacted>)");
}

fn assert_zeroize_on_drop<T: ZeroizeOnDrop + Zeroize>() {}

#[test]
fn secrets_zeroized_on_drop() {
    assert_zeroize_on_drop::<SecretValue>();
    let mut v = SecretValue::from_slice(CANARY).unwrap();
    assert_eq!(v.len(), CANARY.len());
    v.zeroize();
    assert!(v.is_empty());
    assert!(v.expose().is_empty());
}

#[test]
fn secret_ref_grammar() {
    assert!(SecretRef::parse("shopify-main.webhook").is_some());
    assert!(SecretRef::parse("").is_none());
    assert!(SecretRef::parse("Upper").is_none());
    assert!(SecretRef::parse("has space").is_none());
    assert!(SecretRef::parse(&"a".repeat(limits::MAX_SECRET_REF + 1)).is_none());
    assert!(SecretRef::parse(&"a".repeat(limits::MAX_SECRET_REF)).is_some());
}

#[test]
fn fake_secrets_apply_the_rule_and_script_errors() {
    let s = FakeSecrets::new();
    assert_eq!(s.insert("short", b"12345"), Err(SecretError::TooShort));
    s.insert("shop", CANARY).unwrap();
    let r = SecretRef::parse("shop").unwrap();
    let got = block_on(s.get(&r)).unwrap();
    assert_eq!(got.expose(), CANARY);
    assert_eq!(
        block_on(s.get(&SecretRef::parse("none").unwrap())).unwrap_err(),
        SecretError::NotFound
    );
    // A transient error is reported as transient and the next call works again.
    s.fail_next(SecretError::Unavailable);
    let e = block_on(s.get(&r)).unwrap_err();
    assert!(e.is_transient());
    assert!(block_on(s.get(&r)).is_ok());
    assert!(!SecretError::NotFound.is_transient());
    assert!(!SecretError::TooShort.is_transient());
    // Only names are recorded, never values.
    assert_eq!(s.requested(), ["shop", "none", "shop", "shop"]);
}

#[test]
fn nothing_printable_holds_the_value() {
    // Positive controls: the scan sees each form of the value when it is present.
    for n in needles(CANARY) {
        assert!(
            leaks(&format!("log line {n} end"), CANARY),
            "control for {n}"
        );
    }
    assert!(!leaks("nothing to see", CANARY));

    let s = FakeSecrets::new();
    s.insert("shop", CANARY).unwrap();
    let r = SecretRef::parse("shop").unwrap();
    let v = block_on(s.get(&r)).unwrap();
    let mut text = String::new();
    text += &format!("{v:?} {v:#?} {s:?} {s:#?} {r:?}");
    for e in [
        SecretError::NotFound,
        SecretError::TooShort,
        SecretError::TooLong,
        SecretError::Denied,
        SecretError::Unavailable,
    ] {
        text += &format!("{e} {e:?}");
        let se: StoreError = StoreError::Unavailable;
        text += &format!("{se} {se:?}");
    }
    // The error of a value that the rule refuses does not echo it either.
    let refused = b"zq-9X4kWm".to_vec();
    let short = SecretValue::new(refused[..4].to_vec()).unwrap_err();
    text += &format!("{short} {short:?}");
    assert!(!leaks(&text, CANARY), "a printable form holds the secret");
    assert!(!leaks(&short.to_string(), &refused[..4]));
}
