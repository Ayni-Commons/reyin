//! One-time relay enrolment tokens and proofs of possession.

use ed25519_dalek::{Signature, Signer, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::codec::{CodecError, canonical};
use crate::keys::{DeviceKeys, hex};
use ciborium::Value;

/// Enrolment failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EnrolError {
    /// Token format is invalid.
    #[error("invalid enrolment token")]
    Malformed,
    /// Token fingerprint does not match the pinned root.
    #[error("token fingerprint does not match the pinned relay root")]
    Fingerprint,
    /// Proof signature is invalid.
    #[error("invalid enrolment proof")]
    Proof,
    /// Codec failure.
    #[error("codec: {0}")]
    Codec(CodecError),
}

/// Parsed one-time enrolment token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrolToken {
    /// 32-byte opaque token.
    pub token: [u8; 32],
    /// First 8 bytes of SHA-256 of the pinned relay root key.
    pub root_fingerprint: [u8; 8],
}

impl EnrolToken {
    /// Parse the textual form: reyin-enrol:v1:<64 hex token>:<16 hex root fp>.
    pub fn parse(text: &str) -> Result<Self, EnrolError> {
        let rest = text
            .strip_prefix("reyin-enrol:v1:")
            .ok_or(EnrolError::Malformed)?;
        let (token, fingerprint) = rest.split_once(':').ok_or(EnrolError::Malformed)?;
        Ok(Self {
            token: parse_hex(token)?,
            root_fingerprint: parse_hex8(fingerprint)?,
        })
    }

    /// Format back to text.
    pub fn as_text(&self) -> String {
        format!(
            "reyin-enrol:v1:{}:{}",
            hex(&self.token),
            hex(&self.root_fingerprint)
        )
    }

    /// Check the pinned relay root fingerprint.
    pub fn check_root(&self, root: &VerifyingKey) -> Result<(), EnrolError> {
        let digest = Sha256::digest(root.as_bytes());
        if digest[..8] != self.root_fingerprint {
            return Err(EnrolError::Fingerprint);
        }
        Ok(())
    }

    /// The token hash used in the proof.
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(self.token).into()
    }
}

/// Proof of possession sent to the relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrolProof {
    /// Token hash.
    pub token_hash: [u8; 32],
    /// Ed25519 public key.
    pub ed25519: [u8; 32],
    /// X25519 public key.
    pub x25519: [u8; 32],
    /// Signature over the canonical proof value.
    pub signature: [u8; 64],
}

impl EnrolProof {
    /// Create a proof for a token.
    pub fn create(token: &EnrolToken, keys: &DeviceKeys) -> Result<Self, EnrolError> {
        let ed25519 = keys.ed25519_public();
        let x25519 = keys.x25519_public();
        let signed = canonical(
            "reyin connect enrol v1",
            Value::Array(vec![
                Value::Bytes(token.hash().to_vec()),
                Value::Bytes(ed25519.to_vec()),
                Value::Bytes(x25519.to_vec()),
            ]),
        )
        .map_err(EnrolError::Codec)?;
        let signature = keys.signing().sign(&signed).to_bytes();
        Ok(Self {
            token_hash: token.hash(),
            ed25519,
            x25519,
            signature,
        })
    }

    /// Verify a proof against the token and the connector keys.
    pub fn verify(&self, token: &EnrolToken) -> Result<(), EnrolError> {
        if self.token_hash != token.hash() {
            return Err(EnrolError::Proof);
        }
        let signed = canonical(
            "reyin connect enrol v1",
            Value::Array(vec![
                Value::Bytes(self.token_hash.to_vec()),
                Value::Bytes(self.ed25519.to_vec()),
                Value::Bytes(self.x25519.to_vec()),
            ]),
        )
        .map_err(EnrolError::Codec)?;
        VerifyingKey::from_bytes(&self.ed25519)
            .map_err(|_| EnrolError::Proof)?
            .verify_strict(&signed, &Signature::from_bytes(&self.signature))
            .map_err(|_| EnrolError::Proof)
    }
}

fn parse_hex(text: &str) -> Result<[u8; 32], EnrolError> {
    let mut out = [0u8; 32];
    if text.len() != 64 {
        return Err(EnrolError::Malformed);
    }
    for (index, chunk) in text.as_bytes().chunks(2).enumerate() {
        let part = std::str::from_utf8(chunk).map_err(|_| EnrolError::Malformed)?;
        out[index] = u8::from_str_radix(part, 16).map_err(|_| EnrolError::Malformed)?;
    }
    Ok(out)
}

fn parse_hex8(text: &str) -> Result<[u8; 8], EnrolError> {
    let mut out = [0u8; 8];
    if text.len() != 16 {
        return Err(EnrolError::Malformed);
    }
    for (index, chunk) in text.as_bytes().chunks(2).enumerate() {
        let part = std::str::from_utf8(chunk).map_err(|_| EnrolError::Malformed)?;
        out[index] = u8::from_str_radix(part, 16).map_err(|_| EnrolError::Malformed)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use ed25519_dalek::SigningKey;

    #[test]
    fn enrolment_round_trips_and_checks_fingerprint() {
        let root = SigningKey::from_bytes(&[5u8; 32]);
        let digest = Sha256::digest(root.verifying_key().as_bytes());
        let mut token = [0u8; 32];
        token[0] = 9;
        let text = format!("reyin-enrol:v1:{}:{}", hex(&token), hex(&digest[..8]));
        let parsed = EnrolToken::parse(&text).unwrap();
        assert_eq!(parsed.token, token);
        parsed.check_root(&root.verifying_key()).unwrap();
        let other = SigningKey::from_bytes(&[6u8; 32]);
        assert_eq!(
            parsed.check_root(&other.verifying_key()),
            Err(EnrolError::Fingerprint)
        );
        let keys = DeviceKeys::random();
        let proof = EnrolProof::create(&parsed, &keys).unwrap();
        proof.verify(&parsed).unwrap();
        assert_eq!(proof.token_hash, parsed.hash());
    }
}
