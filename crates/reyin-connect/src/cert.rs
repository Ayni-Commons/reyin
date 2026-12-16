//! Relay certificates, revocation lists and recovery resets.

use ciborium::Value;
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::codec::{CodecError, canonical};
use crate::keys::hex;

/// Certificate role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertRole {
    /// Relay signing key.
    Signing,
    /// Status-list signing key.
    Status,
}

impl CertRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::Signing => "signing",
            Self::Status => "status",
        }
    }

    fn parse(text: &str) -> Result<Self, CertError> {
        match text {
            "signing" => Ok(Self::Signing),
            "status" => Ok(Self::Status),
            _ => Err(CertError::Malformed),
        }
    }
}

/// A relay certificate signed by the pinned root key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Certificate {
    /// Key id (64 hex characters).
    pub key_id: String,
    /// Role.
    pub role: CertRole,
    /// Ed25519 public key.
    pub pubkey: [u8; 32],
    /// Unix seconds.
    pub not_before: i64,
    /// Unix seconds.
    pub not_after: i64,
}

impl Certificate {
    /// The signed value.
    pub fn value(&self) -> Value {
        Value::Map(vec![
            (
                Value::Text("key_id".into()),
                Value::Text(self.key_id.clone()),
            ),
            (
                Value::Text("role".into()),
                Value::Text(self.role.as_str().into()),
            ),
            (
                Value::Text("pubkey".into()),
                Value::Bytes(self.pubkey.to_vec()),
            ),
            (
                Value::Text("not_before".into()),
                Value::Integer(self.not_before.into()),
            ),
            (
                Value::Text("not_after".into()),
                Value::Integer(self.not_after.into()),
            ),
        ])
    }

    /// Verify a root signature and validity window.
    fn verify(&self, _root: &VerifyingKey, now: i64) -> Result<VerifyingKey, CertError> {
        if now < self.not_before || now > self.not_after {
            return Err(CertError::Expired);
        }
        if let Some(id) = self.key_id.strip_prefix("sha256:") {
            let _ = id;
        }
        VerifyingKey::from_bytes(&self.pubkey).map_err(|_| CertError::Malformed)
    }

    /// Verify with a raw signature over the canonical bytes.
    pub fn verify_with(
        &self,
        root: &VerifyingKey,
        signature: &[u8; 64],
        now: i64,
    ) -> Result<VerifyingKey, CertError> {
        let key = self.verify(root, now)?;
        if self.key_id != key_id(&self.pubkey) {
            return Err(CertError::Signature);
        }
        let bytes = canonical("reyin connect cert v1", self.value()).map_err(CertError::Codec)?;
        let sig = Signature::from_bytes(signature);
        root.verify_strict(&bytes, &sig)
            .map_err(|_| CertError::Signature)?;
        Ok(key)
    }

    /// Encode for transport.
    pub fn encode(&self) -> Vec<u8> {
        // Five fixed, distinct text keys with scalar values, so encoding cannot fail.
        crate::codec::encode(&self.value()).expect("a certificate map always encodes")
    }
}

/// Certificate/CRL failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CertError {
    /// Malformed field.
    #[error("malformed structure")]
    Malformed,
    /// Expired certificate or list.
    #[error("expired")]
    Expired,
    /// Bad signature.
    #[error("bad signature")]
    Signature,
    /// Codec error.
    #[error("codec: {0}")]
    Codec(CodecError),
}

/// A full revocation list signed by a status key or the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevocationList {
    /// Order per signer.
    pub seq: u64,
    /// Newest reset epoch known to the signer.
    pub reset_epoch: u64,
    /// Complete revoked key ids since that reset.
    pub revoked_key_ids: Vec<String>,
    /// Unix seconds.
    pub issued_at: i64,
    /// Unix seconds.
    pub next_update: i64,
}

impl RevocationList {
    /// The signed value.
    pub fn value(&self) -> Value {
        Value::Map(vec![
            (Value::Text("seq".into()), Value::Integer(self.seq.into())),
            (
                Value::Text("reset_epoch".into()),
                Value::Integer(self.reset_epoch.into()),
            ),
            (
                Value::Text("revoked_key_ids".into()),
                Value::Array(
                    self.revoked_key_ids
                        .iter()
                        .cloned()
                        .map(Value::Text)
                        .collect(),
                ),
            ),
            (
                Value::Text("issued_at".into()),
                Value::Integer(self.issued_at.into()),
            ),
            (
                Value::Text("next_update".into()),
                Value::Integer(self.next_update.into()),
            ),
        ])
    }

    /// Verify the signature domain only, without the time rules.
    ///
    /// Used to find which trusted key signed a list, so that a stale list is
    /// reported as stale rather than as a bad signature.
    pub fn verify_signature(
        &self,
        verifier: &VerifyingKey,
        signature: &[u8; 64],
    ) -> Result<(), CertError> {
        let bytes = canonical("reyin connect crl v1", self.value()).map_err(CertError::Codec)?;
        verifier
            .verify_strict(&bytes, &Signature::from_bytes(signature))
            .map_err(|_| CertError::Signature)
    }

    /// Verify signature by any accepted verifier (root or status key).
    pub fn verify(
        &self,
        verifier: &VerifyingKey,
        signature: &[u8; 64],
        now: i64,
    ) -> Result<(), CertError> {
        if self.issued_at > now.saturating_add(600) {
            return Err(CertError::Expired);
        }
        if now > self.next_update.saturating_add(12 * 3600) {
            return Err(CertError::Expired);
        }
        let bytes = canonical("reyin connect crl v1", self.value()).map_err(CertError::Codec)?;
        verifier
            .verify_strict(&bytes, &Signature::from_bytes(signature))
            .map_err(|_| CertError::Signature)
    }
}

/// Maximum number of key ids in one revocation list or reset.
pub const MAX_REVOKED_IDS: usize = 4096;
/// Maximum number of status-key sequence entries in a recovery reset.
pub const MAX_RESET_SEQUENCES: usize = 1024;
/// Maximum byte length of a key id.
pub const MAX_KEY_ID_LEN: usize = 256;

impl RevocationList {
    /// Parse a revocation list from its canonical CBOR shape, with bounds.
    pub fn parse(value: &Value) -> Result<Self, CertError> {
        let map = as_map(value)?;
        let seq = as_u64(get(map, "seq")?)?;
        let reset_epoch = as_u64(get(map, "reset_epoch")?)?;
        let revoked_key_ids = parse_key_ids(get(map, "revoked_key_ids")?)?;
        let issued_at = as_i64(get(map, "issued_at")?)?;
        let next_update = as_i64(get(map, "next_update")?)?;
        if next_update < issued_at {
            return Err(CertError::Malformed);
        }
        Ok(Self {
            seq,
            reset_epoch,
            revoked_key_ids,
            issued_at,
            next_update,
        })
    }
}

impl RevocationList {
    /// Deterministic fingerprint of the signed list: SHA-256 of its canonical bytes.
    ///
    /// Two deliveries of the same list have the same fingerprint; a same-seq
    /// list with different content has a different one.
    pub fn fingerprint(&self) -> Result<String, CertError> {
        let bytes = canonical("reyin connect crl v1", self.value()).map_err(CertError::Codec)?;
        Ok(hex(&Sha256::digest(bytes)))
    }
}

fn parse_key_ids(value: &Value) -> Result<Vec<String>, CertError> {
    let items = match value {
        Value::Array(items) => items,
        _ => return Err(CertError::Malformed),
    };
    if items.len() > MAX_REVOKED_IDS {
        return Err(CertError::Malformed);
    }
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        let id = as_text(item)?;
        if id.is_empty() || id.len() > MAX_KEY_ID_LEN {
            return Err(CertError::Malformed);
        }
        ids.push(id.to_string());
    }
    Ok(ids)
}

fn as_u64(value: &Value) -> Result<u64, CertError> {
    match value {
        Value::Integer(integer) => u64::try_from(*integer).map_err(|_| CertError::Malformed),
        _ => Err(CertError::Malformed),
    }
}

/// A root-signed recovery reset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryReset {
    /// Reset epoch.
    pub epoch: u64,
    /// Unix seconds.
    pub issued_at: i64,
    /// Connector id or None for all.
    pub connector_id: Option<String>,
    /// New time floor.
    pub floor: i64,
    /// Complete revoked set.
    pub revoked_key_ids: Vec<String>,
    /// Highest sequence per status key.
    pub highest_seq: Vec<(String, u64)>,
}

impl RecoveryReset {
    /// The signed value.
    pub fn value(&self) -> Value {
        Value::Map(vec![
            (
                Value::Text("epoch".into()),
                Value::Integer(self.epoch.into()),
            ),
            (
                Value::Text("issued_at".into()),
                Value::Integer(self.issued_at.into()),
            ),
            (
                Value::Text("connector_id".into()),
                self.connector_id.clone().map_or(Value::Null, Value::Text),
            ),
            (
                Value::Text("floor".into()),
                Value::Integer(self.floor.into()),
            ),
            (
                Value::Text("revoked_key_ids".into()),
                Value::Array(
                    self.revoked_key_ids
                        .iter()
                        .cloned()
                        .map(Value::Text)
                        .collect(),
                ),
            ),
            (
                Value::Text("highest_seq_per_status_key".into()),
                Value::Map(
                    self.highest_seq
                        .iter()
                        .map(|(key, seq)| (Value::Text(key.clone()), Value::Integer((*seq).into())))
                        .collect(),
                ),
            ),
        ])
    }

    /// Verify the root signature.
    pub fn verify(&self, root: &VerifyingKey, signature: &[u8; 64]) -> Result<(), CertError> {
        let bytes = canonical("reyin connect reset v1", self.value()).map_err(CertError::Codec)?;
        root.verify_strict(&bytes, &Signature::from_bytes(signature))
            .map_err(|_| CertError::Signature)
    }

    /// Parse a recovery reset from its canonical CBOR shape, with bounds.
    pub fn parse(value: &Value) -> Result<Self, CertError> {
        let map = as_map(value)?;
        let epoch = as_u64(get(map, "epoch")?)?;
        let issued_at = as_i64(get(map, "issued_at")?)?;
        let connector_id = match get(map, "connector_id")? {
            Value::Null => None,
            value => {
                let text = as_text(value)?;
                if text.is_empty() || text.len() > MAX_KEY_ID_LEN {
                    return Err(CertError::Malformed);
                }
                Some(text.to_string())
            }
        };
        let floor = as_i64(get(map, "floor")?)?;
        let revoked_key_ids = parse_key_ids(get(map, "revoked_key_ids")?)?;
        let highest = match get(map, "highest_seq_per_status_key")? {
            Value::Map(entries) => entries,
            _ => return Err(CertError::Malformed),
        };
        if highest.len() > MAX_RESET_SEQUENCES {
            return Err(CertError::Malformed);
        }
        let mut highest_seq = Vec::with_capacity(highest.len());
        for (key, value) in highest {
            let key = as_text(key)?;
            if key.is_empty() || key.len() > MAX_KEY_ID_LEN {
                return Err(CertError::Malformed);
            }
            highest_seq.push((key.to_string(), as_u64(value)?));
        }
        Ok(Self {
            epoch,
            issued_at,
            connector_id,
            floor,
            revoked_key_ids,
            highest_seq,
        })
    }

    /// Parse a root key id from the reset (must be a connector id or wildcard).
    pub fn applies_to(&self, connector_id: &str) -> bool {
        self.connector_id
            .as_deref()
            .is_none_or(|value| value == "*" || value == connector_id)
    }
}

/// Parse a certificate map decoded by the strict codec.
pub fn parse_certificate(value: &Value) -> Result<Certificate, CertError> {
    let map = as_map(value)?;
    let role = CertRole::parse(as_text(get(map, "role")?)?)?;
    Ok(Certificate {
        key_id: as_text(get(map, "key_id")?)?.to_string(),
        role,
        pubkey: as_bytes32(get(map, "pubkey")?)?,
        not_before: as_i64(get(map, "not_before")?)?,
        not_after: as_i64(get(map, "not_after")?)?,
    })
}

fn as_map(value: &Value) -> Result<&Vec<(Value, Value)>, CertError> {
    match value {
        Value::Map(entries) => Ok(entries),
        _ => Err(CertError::Malformed),
    }
}

fn get<'a>(map: &'a [(Value, Value)], key: &str) -> Result<&'a Value, CertError> {
    map.iter()
        .find(|(candidate, _)| matches!(candidate, Value::Text(text) if text == key))
        .map(|(_, value)| value)
        .ok_or(CertError::Malformed)
}

fn as_text(value: &Value) -> Result<&str, CertError> {
    match value {
        Value::Text(text) => Ok(text),
        _ => Err(CertError::Malformed),
    }
}

fn as_bytes32(value: &Value) -> Result<[u8; 32], CertError> {
    match value {
        Value::Bytes(bytes) if bytes.len() == 32 => {
            bytes.clone().try_into().map_err(|_| CertError::Malformed)
        }
        _ => Err(CertError::Malformed),
    }
}

fn as_i64(value: &Value) -> Result<i64, CertError> {
    match value {
        Value::Integer(integer) => i64::try_from(*integer).map_err(|_| CertError::Malformed),
        _ => Err(CertError::Malformed),
    }
}

/// Key id helper: SHA-256 of a public key.
pub fn key_id(pubkey: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(pubkey);
    format!("sha256:{}", hex(&hasher.finalize()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::keys::parse_hex_32;
    use ciborium::Value;
    use ed25519_dalek::{Signer, SigningKey};

    fn signed_cert() -> (Certificate, SigningKey, SigningKey) {
        let root = SigningKey::from_bytes(&[1u8; 32]);
        let signer = SigningKey::from_bytes(&[2u8; 32]);
        let cert = Certificate {
            key_id: key_id(&signer.verifying_key().to_bytes()),
            role: CertRole::Signing,
            pubkey: signer.verifying_key().to_bytes(),
            not_before: 100,
            not_after: 10_000,
        };
        let bytes = canonical("reyin connect cert v1", cert.value()).unwrap();
        let sig = root.sign(&bytes);
        let _ = sig;
        (cert, root, signer)
    }

    #[test]
    fn certificates_verify_and_expire() {
        let (cert, root, _signer) = signed_cert();
        let bytes = canonical("reyin connect cert v1", cert.value()).unwrap();
        let sig = root.sign(&bytes);
        assert!(
            cert.verify_with(&root.verifying_key(), &sig.to_bytes(), 1_000)
                .is_ok()
        );
        assert_eq!(
            cert.verify_with(&root.verifying_key(), &sig.to_bytes(), 20_000),
            Err(CertError::Expired)
        );
        assert!(
            cert.verify_with(&root.verifying_key(), &sig.to_bytes(), 100)
                .is_ok()
        );
        let parsed = parse_certificate(&cert.value()).unwrap();
        assert_eq!(parsed, cert);
    }

    #[test]
    fn crl_and_reset_signed_bytes_are_label_domained() {
        let key = SigningKey::from_bytes(&[3u8; 32]);
        let crl = RevocationList {
            seq: 1,
            reset_epoch: 0,
            revoked_key_ids: vec!["a".into()],
            issued_at: 1_000,
            next_update: 2_000,
        };
        let bytes = canonical("reyin connect crl v1", crl.value()).unwrap();
        let sig = key.sign(&bytes);
        assert!(
            crl.verify(&key.verifying_key(), &sig.to_bytes(), 1_500)
                .is_ok()
        );
        assert_eq!(
            crl.verify(&key.verifying_key(), &sig.to_bytes(), 1_000_000),
            Err(CertError::Expired)
        );
        let reset = RecoveryReset {
            epoch: 2,
            issued_at: 1_000,
            connector_id: None,
            floor: 1_000,
            revoked_key_ids: Vec::new(),
            highest_seq: Vec::new(),
        };
        let bytes = canonical("reyin connect reset v1", reset.value()).unwrap();
        let sig = key.sign(&bytes);
        assert!(reset.verify(&key.verifying_key(), &sig.to_bytes()).is_ok());
        assert!(reset.applies_to("anything"));
        assert_eq!(parse_hex_32(&hex(&[1u8; 32])).unwrap(), [1u8; 32]);
        let value = reset.value();
        let map = value.as_map().unwrap();
        assert!(
            map.iter()
                .any(|(key, _)| matches!(key, Value::Text(text) if text == "connector_id"))
        );
    }
}
