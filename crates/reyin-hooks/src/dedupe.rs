//! The dedupe key of a verified delivery (HK-I11, WH-09).
//!
//! The key is `<connection>:id:<delivery id>` only when the scheme's signed content covers
//! the id ([`Verified::id_signed`]). Otherwise (Shopify, WooCommerce, generic HMAC without a
//! signed id) it is `<connection>:digest:<hex SHA-256 of the verified raw body>`, and the
//! unsigned id is logged by the host, never keyed: a replayer holding one captured valid
//! delivery cannot get a fresh key by changing an unsigned header.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::types::ConnectionId;
use crate::verify::Verified;

/// A dedupe key, namespaced by connection.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct DedupeKey {
    text: String,
    digest: bool,
}

impl DedupeKey {
    /// Makes the key of a delivery that passed [`crate::verify::verify`].
    #[must_use]
    pub fn for_delivery(connection: &ConnectionId, verified: &Verified, body: &[u8]) -> Self {
        match (verified.id_signed(), verified.delivery_id()) {
            (true, Some(id)) => Self {
                text: format!("{connection}:id:{id}"),
                digest: false,
            },
            _ => Self {
                text: format!("{connection}:digest:{}", body_digest_hex(body)),
                digest: true,
            },
        }
    }

    /// The key text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether the key is the body-digest form.
    #[must_use]
    pub fn is_digest(&self) -> bool {
        self.digest
    }
}

impl fmt::Debug for DedupeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DedupeKey({})", self.text)
    }
}

/// Lower-case hex SHA-256 of `body`.
#[must_use]
pub fn body_digest_hex(body: &[u8]) -> String {
    use fmt::Write as _;
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(body) {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::SecretSet;
    use crate::SecretValue;
    use crate::verify::{HeaderView, Scheme, VerifyConfig, verify};

    fn shopify_headers(sig: &str, id: &str) -> Vec<(String, String)> {
        vec![
            ("X-Shopify-Hmac-Sha256".into(), sig.into()),
            ("X-Shopify-Webhook-Id".into(), id.into()),
        ]
    }

    fn sig_for(secret: &[u8], body: &[u8]) -> String {
        use base64::Engine as _;
        use hmac::{Hmac, Mac};
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret).unwrap();
        m.update(body);
        base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
    }

    fn key_for(id: &str) -> DedupeKey {
        let secret = b"a-shopify-client-secret";
        let body = br#"{"id":1}"#;
        let set = SecretSet::new(vec![SecretValue::from_slice(secret).unwrap()]).unwrap();
        let hs = shopify_headers(&sig_for(secret, body), id);
        let pairs: Vec<(&str, &str)> = hs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let view = HeaderView::from_strs(&pairs).unwrap();
        let cfg = VerifyConfig::new(Scheme::Shopify);
        let v = verify(&cfg, &view, body, &set, UNIX_EPOCH + Duration::from_secs(1)).unwrap();
        assert_eq!(v.delivery_id(), Some(id));
        assert!(!v.id_signed());
        DedupeKey::for_delivery(&ConnectionId::parse("shop").unwrap(), &v, body)
    }

    /// DD-3: the same verified body with fresh unsigned ids is one key.
    #[test]
    fn unsigned_id_cannot_bypass() {
        let (a, b, a2) = (key_for("A"), key_for("B"), key_for("A"));
        assert_eq!(a, b);
        assert_eq!(a, a2);
        assert!(a.is_digest());
        assert!(!a.as_str().contains(":id:"));
    }

    #[test]
    fn keys_are_namespaced_by_connection() {
        let body = b"x";
        let set = SecretSet::new(vec![SecretValue::from_slice(b"secret-secret").unwrap()]).unwrap();
        let hs = shopify_headers(&sig_for(b"secret-secret", body), "1");
        let pairs: Vec<(&str, &str)> = hs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let view = HeaderView::from_strs(&pairs).unwrap();
        let v = verify(
            &VerifyConfig::new(Scheme::Shopify),
            &view,
            body,
            &set,
            UNIX_EPOCH,
        )
        .unwrap();
        let k1 = DedupeKey::for_delivery(&ConnectionId::parse("a").unwrap(), &v, body);
        let k2 = DedupeKey::for_delivery(&ConnectionId::parse("b").unwrap(), &v, body);
        assert_ne!(k1, k2);
    }

    fn sw_key(connection: &str, id: &str, body: &[u8]) -> DedupeKey {
        use base64::Engine as _;
        use hmac::{Hmac, Mac};
        let secret = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
        let key = base64::engine::general_purpose::STANDARD
            .decode(&secret[6..])
            .unwrap();
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&key).unwrap();
        m.update(format!("{id}.1614265330.").as_bytes());
        m.update(body);
        let sig = format!(
            "v1,{}",
            base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
        );
        let set =
            SecretSet::new(vec![SecretValue::from_slice(secret.as_bytes()).unwrap()]).unwrap();
        let hs = [
            ("webhook-id", id),
            ("webhook-timestamp", "1614265330"),
            ("webhook-signature", sig.as_str()),
        ];
        let view = HeaderView::from_strs(&hs).unwrap();
        let v = verify(
            &VerifyConfig::new(Scheme::StandardWebhooks),
            &view,
            body,
            &set,
            UNIX_EPOCH + Duration::from_secs(1_614_265_330),
        )
        .unwrap();
        DedupeKey::for_delivery(&ConnectionId::parse(connection).unwrap(), &v, body)
    }

    /// DD-1 and DD-3b: a signed id is the key (id form), whatever else is the same.
    #[test]
    fn signed_id_keys() {
        let body = br#"{"test": 2432232314}"#;
        let a = sw_key("etsy", "msg_p5jXN8AQM9LWM0D4loKWxJek", body);
        let again = sw_key("etsy", "msg_p5jXN8AQM9LWM0D4loKWxJek", body);
        assert_eq!(a, again);
        assert!(!a.is_digest());
        assert_eq!(a.as_str(), "etsy:id:msg_p5jXN8AQM9LWM0D4loKWxJek");
        // A different signed id is a different key, even for the same body.
        let b = sw_key("etsy", "msg_other", body);
        assert_ne!(a, b);
        // Same id on another connection: namespaced.
        assert_ne!(a, sw_key("other", "msg_p5jXN8AQM9LWM0D4loKWxJek", body));
        // The same id with a different body is still one key (the first body wins, F4 section 6).
        assert_eq!(a, sw_key("etsy", "msg_p5jXN8AQM9LWM0D4loKWxJek", b"{}"));
    }

    #[test]
    fn signed_id_over_256_bytes_falls_back_to_digest() {
        let body = b"{}";
        let long = format!("m{}", "x".repeat(256));
        let k = sw_key("etsy", &long, body);
        assert!(k.is_digest());
        assert_eq!(k.as_str(), format!("etsy:digest:{}", body_digest_hex(body)));
    }

    #[test]
    fn digest_form_is_decided_by_the_variant_not_by_text() {
        // A signed id that contains `:digest:` is still an id key.
        let k = sw_key("etsy", "x:digest:y", b"{}");
        assert!(!k.is_digest());
    }

    #[test]
    fn generic_signed_id_is_keyed() {
        use crate::verify::load_config;
        use hmac::{Hmac, Mac};
        let cfg = load_config(&serde_json::json!({
            "scheme":"hmac","signature_header":"x-sig","signed_parts":["id","body"],"id_header":"x-id"
        }))
        .unwrap();
        let secret = "g".repeat(32);
        let set =
            SecretSet::new(vec![SecretValue::from_slice(secret.as_bytes()).unwrap()]).unwrap();
        let key = |id: &str| {
            let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).unwrap();
            m.update(format!("{id}.body").as_bytes());
            let hex: String = m
                .finalize()
                .into_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let hs = [("x-sig", hex.as_str()), ("x-id", id)];
            let view = HeaderView::from_strs(&hs).unwrap();
            let v = verify(&cfg, &view, b"body", &set, UNIX_EPOCH).unwrap();
            DedupeKey::for_delivery(&ConnectionId::parse("g").unwrap(), &v, b"body")
        };
        assert_eq!(key("e1"), key("e1"));
        assert_ne!(key("e1"), key("e2"));
        assert_eq!(key("e1").as_str(), "g:id:e1");
    }

    /// WC-2: a WooCommerce delivery re-sent is one digest key, with or without an id header.
    #[test]
    fn woocommerce_digest_key() {
        let secret = "w".repeat(32);
        let body = br#"{"id":727}"#;
        let sig = sig_for(secret.as_bytes(), body);
        let set =
            SecretSet::new(vec![SecretValue::from_slice(secret.as_bytes()).unwrap()]).unwrap();
        let hs = [("X-WC-Webhook-Signature", sig.as_str())];
        let view = HeaderView::from_strs(&hs).unwrap();
        let cfg = VerifyConfig::new(Scheme::WooCommerce);
        let conn = ConnectionId::parse("woo").unwrap();
        let k = |view: &HeaderView<'_>| {
            let v = verify(&cfg, view, body, &set, UNIX_EPOCH).unwrap();
            DedupeKey::for_delivery(&conn, &v, body)
        };
        let first = k(&view);
        assert!(first.is_digest());
        assert_eq!(first, k(&view));
        assert_eq!(
            first.as_str(),
            format!("woo:digest:{}", body_digest_hex(body))
        );
        let hs2 = [
            ("X-WC-Webhook-Signature", sig.as_str()),
            ("X-WC-Webhook-Delivery-ID", "9"),
        ];
        assert_eq!(first, k(&HeaderView::from_strs(&hs2).unwrap()));
    }
}
