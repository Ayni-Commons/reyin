//! Hub access tickets: EdDSA JWT verification against a JWKS.
//!
//! Verification is stateless here: it checks the signature, algorithm,
//! audience, expiry, workspace binding and subject binding, then returns the
//! claims. Single-use enforcement (the ticket ID replay ledger) belongs to the
//! consumer, because an embedded hub persists it in hub metadata while a
//! multi-tenant hub persists it in its tenant registry.
//!
//! The signing keys live behind a lock and can be replaced when a JWKS fetcher
//! refreshes the document, so key rotation does not require a restart.

use std::collections::BTreeSet;
use std::sync::RwLock;

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::SyncError;
use crate::ids::WorkspaceId;

/// Largest JWKS document accepted.
pub const MAX_JWKS_BYTES: usize = 1024 * 1024;
/// Largest JWKS signing-key set accepted.
pub const MAX_JWKS_KEYS: usize = 64;
/// Largest compact ticket accepted.
pub const MAX_TICKET_BYTES: usize = 16 * 1024;
/// Default maximum ticket lifetime (24 hours).
pub const DEFAULT_MAX_TICKET_LIFETIME_SECS: i64 = 24 * 60 * 60;
/// Smallest ticket lifetime cap a deployment may configure (60 seconds).
pub const MIN_TICKET_LIFETIME_SECS: i64 = 60;

/// Why a ticket was issued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketPurpose {
    /// A normal member connection.
    Member,
    /// A one-time workspace creation ticket.
    Create,
}

/// Verified ticket claims.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketClaims {
    /// Why the ticket was issued.
    pub purpose: TicketPurpose,
    /// The single-use ticket id.
    pub jti: String,
    /// Unix seconds when the ticket expires.
    pub expires_at: i64,
}

struct KeyEntry {
    kid: Option<String>,
    key: VerifyingKey,
}

/// Verifies hub access tickets against a JWKS.
pub struct TicketVerifier {
    audience: String,
    max_lifetime: i64,
    keys: RwLock<Vec<KeyEntry>>,
}

impl std::fmt::Debug for TicketVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TicketVerifier")
            .field("audience", &self.audience)
            .field("max_lifetime", &self.max_lifetime)
            .field(
                "keys",
                &self.keys.read().map(|keys| keys.len()).unwrap_or(0),
            )
            .finish()
    }
}

impl TicketVerifier {
    /// Build from a JWKS JSON document and the expected audience.
    pub fn from_jwks_json(jwks: &str, audience: impl Into<String>) -> Result<Self, SyncError> {
        Ok(Self {
            audience: audience.into(),
            max_lifetime: DEFAULT_MAX_TICKET_LIFETIME_SECS,
            keys: RwLock::new(parse_jwks(jwks)?),
        })
    }

    /// Set the maximum accepted ticket lifetime in seconds.
    ///
    /// Issuers must keep tickets short-lived; a ticket that is valid for longer
    /// than this after the verification time is rejected even if its signature
    /// is genuine.
    pub fn with_max_lifetime(mut self, seconds: i64) -> Self {
        self.max_lifetime = seconds.max(MIN_TICKET_LIFETIME_SECS);
        self
    }

    /// The configured maximum ticket lifetime in seconds.
    pub fn max_lifetime(&self) -> i64 {
        self.max_lifetime
    }

    /// Replace the signing keys from a fresh JWKS document (key rotation).
    ///
    /// The document is validated completely before the keys are swapped, so a
    /// malformed refresh leaves the previous key set in place.
    pub fn replace_from_jwks_json(&self, jwks: &str) -> Result<usize, SyncError> {
        let keys = parse_jwks(jwks)?;
        let count = keys.len();
        *self.keys.write().expect("ticket keys lock") = keys;
        Ok(count)
    }

    /// The configured key ids, in JWKS order.
    pub fn key_ids(&self) -> Vec<Option<String>> {
        self.keys
            .read()
            .expect("ticket keys lock")
            .iter()
            .map(|entry| entry.kid.clone())
            .collect()
    }

    /// Verify one ticket for a device key at the given time.
    ///
    /// expected_workspace is the workspace the connection targets: member
    /// tickets must name it, while creation tickets must not (they only create).
    pub fn verify(
        &self,
        jwt: &str,
        device_ed25519: &[u8; 32],
        now: i64,
        expected_workspace: Option<WorkspaceId>,
    ) -> Result<TicketClaims, SyncError> {
        if jwt.len() > MAX_TICKET_BYTES {
            return Err(SyncError::Auth("ticket is too large".into()));
        }
        let mut parts = jwt.split('.');
        let (Some(header), Some(payload), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(SyncError::Auth("malformed ticket".into()));
        };
        let signed = format!("{header}.{payload}");
        let header_json: Value = serde_json::from_slice(&base64url_decode(header)?)
            .map_err(|_| SyncError::Auth("ticket header is not JSON".into()))?;
        if header_json.get("alg").and_then(Value::as_str) != Some("EdDSA") {
            return Err(SyncError::Auth("ticket alg must be EdDSA".into()));
        }
        let kid = header_json.get("kid").and_then(Value::as_str);
        let keys = self.keys.read().expect("ticket keys lock");
        let entry = match kid {
            Some(kid) => keys
                .iter()
                .find(|entry| entry.kid.as_deref() == Some(kid))
                .ok_or_else(|| SyncError::Auth("unknown ticket key id".into()))?,
            None if keys.len() == 1 => keys
                .first()
                .ok_or_else(|| SyncError::Auth("no ticket key".into()))?,
            None => return Err(SyncError::Auth("ticket has no kid".into())),
        };
        let signature = base64url_decode(signature)?;
        let signature = Signature::from_slice(&signature)
            .map_err(|_| SyncError::Auth("bad ticket signature encoding".into()))?;
        entry
            .key
            .verify(signed.as_bytes(), &signature)
            .map_err(|_| SyncError::Auth("ticket signature is invalid".into()))?;
        drop(keys);

        let claims: Value = serde_json::from_slice(&base64url_decode(payload)?)
            .map_err(|_| SyncError::Auth("ticket payload is not JSON".into()))?;
        let exp = claims
            .get("exp")
            .and_then(Value::as_i64)
            .ok_or_else(|| SyncError::Auth("ticket has no exp".into()))?;
        if exp <= now {
            return Err(SyncError::Auth("ticket is expired".into()));
        }
        if self.max_lifetime > 0 && exp.saturating_sub(now) > self.max_lifetime {
            return Err(SyncError::Auth(format!(
                "ticket lifetime exceeds the {} second maximum",
                self.max_lifetime
            )));
        }
        if let Some(nbf) = claims.get("nbf").and_then(Value::as_i64)
            && nbf > now
        {
            return Err(SyncError::Auth("ticket is not valid yet".into()));
        }
        let aud_ok = match claims.get("aud") {
            Some(Value::String(aud)) => aud == &self.audience,
            Some(Value::Array(values)) => values
                .iter()
                .any(|value| value.as_str() == Some(self.audience.as_str())),
            _ => false,
        };
        if !aud_ok {
            return Err(SyncError::Auth("ticket audience mismatch".into()));
        }
        let purpose = match claims.get("purpose").and_then(Value::as_str) {
            Some("create") => TicketPurpose::Create,
            _ => TicketPurpose::Member,
        };
        let ws = claims.get("ws").and_then(Value::as_str);
        match (purpose, expected_workspace, ws) {
            (TicketPurpose::Create, None, None) => {}
            (TicketPurpose::Create, Some(_), _) => {
                return Err(SyncError::Auth(
                    "creation tickets are only valid for workspace creation".into(),
                ));
            }
            (TicketPurpose::Create, None, Some(_)) => {
                return Err(SyncError::Auth(
                    "creation ticket must not name a workspace".into(),
                ));
            }
            (TicketPurpose::Member, Some(expected), Some(ws)) => {
                let parsed: WorkspaceId = ws
                    .parse()
                    .map_err(|_| SyncError::Auth("ticket ws is not a ULID".into()))?;
                if parsed != expected {
                    return Err(SyncError::Auth("ticket workspace mismatch".into()));
                }
            }
            (TicketPurpose::Member, Some(_), None) => {
                return Err(SyncError::Auth("ticket has no ws".into()));
            }
            (TicketPurpose::Member, None, _) => {
                return Err(SyncError::Auth(
                    "member tickets require a target workspace".into(),
                ));
            }
        }
        let sub = claims
            .get("sub")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::Auth("ticket has no sub".into()))?;
        let digest = Sha256::digest(device_ed25519);
        if sub != hex(&digest) {
            return Err(SyncError::Auth(
                "ticket is not bound to this device key".into(),
            ));
        }
        let jti = claims
            .get("jti")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::Auth("ticket has no jti".into()))?;
        if jti.is_empty() || jti.len() > 256 {
            return Err(SyncError::Auth("ticket jti is invalid".into()));
        }
        Ok(TicketClaims {
            purpose,
            jti: jti.to_string(),
            expires_at: exp,
        })
    }
}

fn parse_jwks(jwks: &str) -> Result<Vec<KeyEntry>, SyncError> {
    if jwks.len() > MAX_JWKS_BYTES {
        return Err(SyncError::InvalidData(format!(
            "JWKS is {} bytes, limit {MAX_JWKS_BYTES}",
            jwks.len()
        )));
    }
    let value: Value = serde_json::from_str(jwks)
        .map_err(|e| SyncError::InvalidData(format!("invalid JWKS: {e}")))?;
    let keys = value
        .get("keys")
        .and_then(Value::as_array)
        .ok_or_else(|| SyncError::InvalidData("JWKS has no keys array".into()))?;
    if keys.len() > MAX_JWKS_KEYS {
        return Err(SyncError::InvalidData(format!(
            "JWKS has {} keys, limit {MAX_JWKS_KEYS}",
            keys.len()
        )));
    }
    let mut entries = Vec::new();
    let mut kids = BTreeSet::new();
    for key in keys {
        if key.get("kty").and_then(Value::as_str) != Some("OKP")
            || key.get("crv").and_then(Value::as_str) != Some("Ed25519")
        {
            continue;
        }
        let Some(x) = key.get("x").and_then(Value::as_str) else {
            continue;
        };
        let kid = key.get("kid").and_then(Value::as_str).map(str::to_owned);
        if let Some(kid) = &kid
            && !kids.insert(kid.clone())
        {
            return Err(SyncError::InvalidData(format!(
                "JWKS has a duplicate key id: {kid}"
            )));
        }
        let bytes = base64url_decode(x)?;
        let bytes: [u8; 32] = bytes
            .try_into()
            .map_err(|_| SyncError::InvalidData("JWKS Ed25519 key length".into()))?;
        let verifying = VerifyingKey::from_bytes(&bytes)
            .map_err(|_| SyncError::InvalidData("invalid JWKS Ed25519 key".into()))?;
        entries.push(KeyEntry {
            kid,
            key: verifying,
        });
    }
    if entries.is_empty() {
        return Err(SyncError::Auth("JWKS has no Ed25519 keys".into()));
    }
    Ok(entries)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn base64url_decode(text: &str) -> Result<Vec<u8>, SyncError> {
    let mut output = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return Err(SyncError::Auth("invalid base64url".into())),
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    if bits > 0 && buffer != 0 {
        return Err(SyncError::Auth("non-canonical base64url".into()));
    }
    Ok(output)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;

    fn b64(data: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        let mut buffer = 0u32;
        let mut bits = 0u32;
        for byte in data {
            buffer = (buffer << 8) | u32::from(*byte);
            bits += 8;
            while bits >= 6 {
                bits -= 6;
                out.push(ALPHABET[((buffer >> bits) & 63) as usize] as char);
            }
        }
        if bits > 0 {
            buffer <<= 6 - bits;
            out.push(ALPHABET[(buffer & 63) as usize] as char);
        }
        out
    }

    fn ticket(key: &SigningKey, claims: &Value, kid: Option<&str>) -> String {
        let header = json!({"alg": "EdDSA", "typ": "JWT", "kid": kid});
        let header = b64(serde_json::to_string(&header).unwrap().as_bytes());
        let payload = b64(serde_json::to_string(claims).unwrap().as_bytes());
        let signed = format!("{header}.{payload}");
        let signature = key.sign(signed.as_bytes());
        format!("{signed}.{}", b64(&signature.to_bytes()))
    }

    fn setup() -> (SigningKey, TicketVerifier, WorkspaceId) {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let workspace = WorkspaceId::random();
        let jwks = json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "kid": "k1", "x": b64(key.verifying_key().as_bytes())}]});
        let verifier = TicketVerifier::from_jwks_json(&jwks.to_string(), "hub.example").unwrap();
        (key, verifier, workspace)
    }

    fn claims(workspace: WorkspaceId, device: &SigningKey, now: i64) -> Value {
        let digest = Sha256::digest(device.verifying_key().as_bytes());
        json!({
            "aud": "hub.example",
            "sub": hex(&digest),
            "ws": workspace.to_string(),
            "jti": "ticket-1",
            "exp": now + 600
        })
    }

    #[test]
    fn accepts_a_valid_member_ticket() {
        let (key, verifier, workspace) = setup();
        let device = SigningKey::from_bytes(&[9u8; 32]);
        let now = 1_000;
        let jwt = ticket(&key, &claims(workspace, &device, now), Some("k1"));
        let claims = verifier
            .verify(
                &jwt,
                device.verifying_key().as_bytes(),
                now,
                Some(workspace),
            )
            .unwrap();
        assert_eq!(claims.purpose, TicketPurpose::Member);
        assert_eq!(claims.jti, "ticket-1");
    }

    #[test]
    fn rejects_wrong_claims() {
        let (key, verifier, workspace) = setup();
        let device = SigningKey::from_bytes(&[9u8; 32]);
        let now = 1_000;
        let verify = |claims: Value| {
            verifier.verify(
                &ticket(&key, &claims, Some("k1")),
                device.verifying_key().as_bytes(),
                now,
                Some(workspace),
            )
        };
        let mut c = claims(workspace, &device, now);
        c["aud"] = json!("other");
        assert!(verify(c).is_err());
        let c = claims(workspace, &device, now);
        assert!(
            verifier
                .verify(
                    &ticket(&key, &c, Some("k1")),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(WorkspaceId::random())
                )
                .is_err()
        );
        let mut c = claims(workspace, &device, now);
        c["sub"] = json!("00");
        assert!(verify(c).is_err());
        let mut c = claims(workspace, &device, now);
        c["exp"] = json!(now - 1);
        assert!(verify(c).is_err());
        let c = claims(workspace, &device, now);
        let other = SigningKey::from_bytes(&[3u8; 32]);
        assert!(
            verifier
                .verify(
                    &ticket(&other, &c, Some("k1")),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_err()
        );
        let mut c = claims(workspace, &device, now);
        c.as_object_mut().unwrap().remove("ws");
        assert!(verify(c).is_err());
    }

    #[test]
    fn caps_the_ticket_lifetime() {
        let (key, verifier, workspace) = setup();
        let device = SigningKey::from_bytes(&[9u8; 32]);
        let now = 1_000;
        let mut c = claims(workspace, &device, now);
        c["exp"] = json!(now + DEFAULT_MAX_TICKET_LIFETIME_SECS + 1);
        let jwt = ticket(&key, &c, Some("k1"));
        assert!(
            verifier
                .verify(
                    &jwt,
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_err()
        );
        let short = verifier.with_max_lifetime(120);
        let mut c = claims(workspace, &device, now);
        c["exp"] = json!(now + 121);
        let jwt = ticket(&key, &c, Some("k1"));
        assert!(
            short
                .verify(
                    &jwt,
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_err()
        );
        assert!(short.max_lifetime() >= MIN_TICKET_LIFETIME_SECS);
    }

    #[test]
    fn creation_ticket_has_no_workspace() {
        let (key, verifier, _workspace) = setup();
        let device = SigningKey::from_bytes(&[9u8; 32]);
        let now = 1_000;
        let digest = Sha256::digest(device.verifying_key().as_bytes());
        let claims = json!({
            "aud": "hub.example",
            "sub": hex(&digest),
            "purpose": "create",
            "jti": "create-1",
            "exp": now + 600
        });
        let jwt = ticket(&key, &claims, Some("k1"));
        let claims = verifier
            .verify(&jwt, device.verifying_key().as_bytes(), now, None)
            .unwrap();
        assert_eq!(claims.purpose, TicketPurpose::Create);
        // A creation ticket is not valid for a member connection.
        assert!(
            verifier
                .verify(
                    &jwt,
                    device.verifying_key().as_bytes(),
                    now,
                    Some(WorkspaceId::random())
                )
                .is_err()
        );
        // A creation ticket must not carry ws.
        let raw = json!({
            "aud": "hub.example",
            "sub": hex(&Sha256::digest(device.verifying_key().as_bytes())),
            "purpose": "create",
            "jti": "create-2",
            "ws": WorkspaceId::random().to_string(),
            "exp": now + 600
        });
        assert!(
            verifier
                .verify(
                    &ticket(&key, &raw, Some("k1")),
                    device.verifying_key().as_bytes(),
                    now,
                    None
                )
                .is_err()
        );
    }

    #[test]
    fn ticket_frame_round_trips() {
        use crate::codec::Frame;
        let frame = Frame::Ticket {
            jwt: "a.b.c".to_string(),
        };
        let bytes = frame.encode().unwrap();
        assert_eq!(Frame::decode(&bytes).unwrap(), frame);
    }

    #[test]
    fn rejects_unknown_and_missing_kids_in_a_multi_key_jwks() {
        let first = SigningKey::from_bytes(&[7u8; 32]);
        let second = SigningKey::from_bytes(&[8u8; 32]);
        let workspace = WorkspaceId::random();
        let jwks = json!({"keys": [
            {"kty": "OKP", "crv": "Ed25519", "kid": "k1", "x": b64(first.verifying_key().as_bytes())},
            {"kty": "OKP", "crv": "Ed25519", "kid": "k2", "x": b64(second.verifying_key().as_bytes())}
        ]});
        let verifier = TicketVerifier::from_jwks_json(&jwks.to_string(), "hub.example").unwrap();
        let device = SigningKey::from_bytes(&[9u8; 32]);
        let now = 1_000;
        let claims = claims(workspace, &device, now);
        assert!(
            verifier
                .verify(
                    &ticket(&first, &claims, Some("missing")),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_err()
        );
        assert!(
            verifier
                .verify(
                    &ticket(&first, &claims, None),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_err()
        );
        assert!(
            verifier
                .verify(
                    &ticket(&first, &claims, Some("k1")),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_ok()
        );
    }

    #[test]
    fn rejects_algorithm_none_and_noncanonical_base64() {
        let (key, verifier, workspace) = setup();
        let device = SigningKey::from_bytes(&[9u8; 32]);
        let now = 1_000;
        let claims = claims(workspace, &device, now);
        let header = b64(serde_json::to_string(&json!({"alg": "none"}))
            .unwrap()
            .as_bytes());
        let payload = b64(serde_json::to_string(&claims).unwrap().as_bytes());
        assert!(
            verifier
                .verify(
                    &format!("{header}.{payload}."),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_err()
        );
        // canonical encodings decode; non-zero leftover bits do not.
        assert!(base64url_decode("AA").is_ok());
        assert!(base64url_decode("AB").is_err());
        let jwt = ticket(&key, &claims, Some("k1"));
        assert!(
            verifier
                .verify(
                    &jwt,
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_ok()
        );
    }

    #[test]
    fn rejects_a_ticket_that_is_not_valid_yet() {
        let (key, verifier, workspace) = setup();
        let device = SigningKey::from_bytes(&[9u8; 32]);
        let now = 1_000;
        let mut claims = claims(workspace, &device, now);
        claims["nbf"] = json!(2_000i64);
        let jwt = ticket(&key, &claims, Some("k1"));
        assert!(
            verifier
                .verify(
                    &jwt,
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_err()
        );
        claims["nbf"] = json!(now);
        let jwt = ticket(&key, &claims, Some("k1"));
        assert!(
            verifier
                .verify(
                    &jwt,
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_ok()
        );
    }

    #[test]
    fn refreshes_keys_and_rotates_the_signing_key() {
        let first = SigningKey::from_bytes(&[7u8; 32]);
        let second = SigningKey::from_bytes(&[8u8; 32]);
        let workspace = WorkspaceId::random();
        let jwks = |key: &SigningKey| {
            json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "kid": "k1", "x": b64(key.verifying_key().as_bytes())}]})
                .to_string()
        };
        let verifier = TicketVerifier::from_jwks_json(&jwks(&first), "hub.example").unwrap();
        let device = SigningKey::from_bytes(&[9u8; 32]);
        let now = 1_000;
        let claims = claims(workspace, &device, now);
        assert!(
            verifier
                .verify(
                    &ticket(&first, &claims, Some("k1")),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_ok()
        );
        assert_eq!(verifier.replace_from_jwks_json(&jwks(&second)).unwrap(), 1);
        assert!(
            verifier
                .verify(
                    &ticket(&first, &claims, Some("k1")),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_err()
        );
        assert!(
            verifier
                .verify(
                    &ticket(&second, &claims, Some("k1")),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_ok()
        );
        // a malformed refresh leaves the previous keys in place
        assert!(verifier.replace_from_jwks_json("{}").is_err());
        assert!(
            verifier
                .verify(
                    &ticket(&second, &claims, Some("k1")),
                    device.verifying_key().as_bytes(),
                    now,
                    Some(workspace)
                )
                .is_ok()
        );
    }

    #[test]
    fn jwks_limits_are_bounded() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let x = b64(key.verifying_key().as_bytes());
        let keys: Vec<Value> = (0..=MAX_JWKS_KEYS)
            .map(
                |index| json!({"kty": "OKP", "crv": "Ed25519", "kid": format!("k{index}"), "x": x}),
            )
            .collect();
        let jwks = json!({"keys": keys}).to_string();
        assert!(TicketVerifier::from_jwks_json(&jwks, "hub.example").is_err());
        let duplicate = json!({"keys": [
            {"kty": "OKP", "crv": "Ed25519", "kid": "k1", "x": x},
            {"kty": "OKP", "crv": "Ed25519", "kid": "k1", "x": x}
        ]})
        .to_string();
        assert!(TicketVerifier::from_jwks_json(&duplicate, "hub.example").is_err());
        let oversized = "x".repeat(MAX_JWKS_BYTES + 1);
        assert!(TicketVerifier::from_jwks_json(&oversized, "hub.example").is_err());
    }
}
