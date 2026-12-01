//! Connector identity keys and fingerprints.

use ed25519_dalek::{SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519Public, StaticSecret};

/// Ed25519 + X25519 connector key pair.
#[derive(Clone)]
pub struct DeviceKeys {
    ed25519: SigningKey,
    x25519: StaticSecret,
}

impl DeviceKeys {
    /// Generate fresh keys.
    pub fn random() -> Self {
        let mut seed = [0u8; 32];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut seed);
        let mut x = [0u8; 32];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut x);
        Self {
            ed25519: SigningKey::from_bytes(&seed),
            x25519: StaticSecret::from(x),
        }
    }

    /// Reconstruct from raw Ed25519 seed and X25519 secret.
    pub fn from_bytes(ed25519: [u8; 32], x25519: [u8; 32]) -> Self {
        Self {
            ed25519: SigningKey::from_bytes(&ed25519),
            x25519: StaticSecret::from(x25519),
        }
    }

    /// Ed25519 seed bytes.
    pub fn ed25519_secret_bytes(&self) -> [u8; 32] {
        self.ed25519.to_bytes()
    }

    /// X25519 secret bytes.
    pub fn x25519_secret_bytes(&self) -> [u8; 32] {
        self.x25519.to_bytes()
    }
    /// Ed25519 public key.
    pub fn ed25519_public(&self) -> [u8; 32] {
        self.ed25519.verifying_key().to_bytes()
    }

    /// X25519 public key.
    pub fn x25519_public(&self) -> [u8; 32] {
        X25519Public::from(&self.x25519).to_bytes()
    }

    /// Ed25519 signing key.
    pub fn signing(&self) -> &SigningKey {
        &self.ed25519
    }

    /// X25519 static secret.
    pub fn x25519_secret(&self) -> &StaticSecret {
        &self.x25519
    }

    /// Ed25519 verifying key.
    pub fn verifying(&self) -> VerifyingKey {
        self.ed25519.verifying_key()
    }
}

/// Lowercase hex SHA-256 fingerprint of the connector identity.
pub fn fingerprint(keys: &DeviceKeys) -> String {
    let mut hasher = Sha256::new();
    hasher.update(keys.ed25519_public());
    hex(&hasher.finalize())
}

/// Lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Decode lowercase/uppercase hex into 32 bytes.
pub fn parse_hex_32(text: &str) -> Result<[u8; 32], String> {
    if text.len() != 64 {
        return Err("expected 64 hex characters".into());
    }
    let mut out = [0u8; 32];
    for (index, chunk) in text.as_bytes().chunks(2).enumerate() {
        let part = std::str::from_utf8(chunk).map_err(|_| "invalid hex")?;
        out[index] = u8::from_str_radix(part, 16).map_err(|_| "invalid hex")?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn keys_and_fingerprint_are_stable() {
        let keys = DeviceKeys::random();
        let fp = fingerprint(&keys);
        assert_eq!(fp.len(), 64);
        assert_eq!(parse_hex_32(&fp).unwrap().len(), 32);
        assert_eq!(keys.ed25519_public(), keys.verifying().to_bytes());
    }
}
