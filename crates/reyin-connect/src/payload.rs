//! Encrypted job payloads and end-to-end jobs.

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use ed25519_dalek::{Signature, Signer, VerifyingKey};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519Public, StaticSecret};

use crate::codec::{CodecError, canonical};
use crate::keys::DeviceKeys;
use ciborium::Value;

/// Payload/e2e failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PayloadError {
    /// Low-order or wrong key exchange.
    #[error("key exchange failed")]
    KeyExchange,
    /// Decryption failed.
    #[error("decryption failed")]
    Decrypt,
    /// Hash mismatch.
    #[error("payload hash mismatch")]
    Hash,
    /// Bad signature or unknown sender.
    #[error("bad signature")]
    Signature,
    /// Expired or too far ahead.
    #[error("job expired")]
    Expired,
    /// Replayed job id.
    #[error("job has already been seen")]
    Replay,
    /// Codec failure.
    #[error("codec: {0}")]
    Codec(CodecError),
    /// Malformed end-to-end job map.
    #[error("malformed job")]
    Malformed,
}

/// Decrypt a relay payload for this connector.
pub fn open_payload(
    keys: &DeviceKeys,
    connector_id: &str,
    dispatch: &[u8; 16],
    ephemeral: &[u8; 32],
    sealed_key: &[u8],
    sealed_payload: &[u8],
    payload_sha256: &[u8; 32],
) -> Result<Vec<u8>, PayloadError> {
    let shared = keys
        .x25519_secret()
        .diffie_hellman(&X25519Public::from(*ephemeral));
    if shared.as_bytes().iter().all(|byte| *byte == 0) {
        return Err(PayloadError::KeyExchange);
    }
    let info = canonical(
        "reyin connect payload v1",
        Value::Array(vec![
            Value::Bytes(ephemeral.to_vec()),
            Value::Bytes(keys.x25519_public().to_vec()),
            Value::Text(connector_id.to_string()),
        ]),
    )
    .map_err(PayloadError::Codec)?;
    let hk = Hkdf::<Sha256>::new(Some(dispatch), shared.as_bytes());
    let mut derived = [0u8; 32];
    hk.expand(&info, &mut derived)
        .map_err(|_| PayloadError::KeyExchange)?;

    if sealed_key.len() < 32 + 24 + 16 {
        return Err(PayloadError::Decrypt);
    }
    // The wrapped-dispatch-key blob starts with the ephemeral public key. It
    // must be the same key the signed offer carries: otherwise the relay could
    // mix an ephemeral from one dispatch with the signed field of another.
    if &sealed_key[..32] != ephemeral.as_slice() {
        return Err(PayloadError::KeyExchange);
    }
    let nonce2 = &sealed_key[32..56];
    let key_ct = &sealed_key[56..];
    let key_cipher =
        XChaCha20Poly1305::new_from_slice(&derived).map_err(|_| PayloadError::Decrypt)?;
    let dispatch_key = key_cipher
        .decrypt(
            XNonce::from_slice(nonce2),
            Payload {
                msg: key_ct,
                aad: dispatch,
            },
        )
        .map_err(|_| PayloadError::Decrypt)?;
    if dispatch_key.len() != 32 || sealed_payload.len() < 24 + 16 {
        return Err(PayloadError::Decrypt);
    }
    let payload_cipher =
        XChaCha20Poly1305::new_from_slice(&dispatch_key).map_err(|_| PayloadError::Decrypt)?;
    let aad = canonical(
        "reyin connect payload aad v1",
        Value::Array(vec![
            Value::Bytes(dispatch.to_vec()),
            Value::Text(connector_id.to_string()),
        ]),
    )
    .map_err(PayloadError::Codec)?;
    let (nonce, ct) = sealed_payload.split_at(24);
    let plaintext = payload_cipher
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: &aad })
        .map_err(|_| PayloadError::Decrypt)?;
    let digest = Sha256::digest(&plaintext);
    if digest.as_slice() != payload_sha256 {
        return Err(PayloadError::Hash);
    }
    Ok(plaintext)
}

/// End-to-end job sealed by a client device to a printer-host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct E2eJob {
    /// Job id.
    pub job_id: String,
    /// Printer uid.
    pub printer_uid: String,
    /// Connector id.
    pub connector_id: String,
    /// Unix seconds.
    pub expires_at: i64,
    /// Ephemeral X25519 public key.
    pub ephemeral: [u8; 32],
    /// 24-byte nonce.
    pub nonce: [u8; 24],
    /// Ciphertext.
    pub ciphertext: Vec<u8>,
    /// Client signature.
    pub signature: [u8; 64],
}

impl E2eJob {
    /// Parse an end-to-end job from its wire map, with bounds.
    pub fn parse(value: &ciborium::Value) -> Result<Self, PayloadError> {
        use crate::codec::{
            as_bytes, as_i64, as_text, bounded_text, field, fixed_bytes, map_entries,
        };
        let map = map_entries(value).ok_or(PayloadError::Malformed)?;
        let id = |key: &str| {
            bounded_text(field(map, key).ok_or(PayloadError::Malformed)?, 256)
                .ok_or(PayloadError::Malformed)
        };
        let ciphertext = as_bytes(field(map, "ciphertext").ok_or(PayloadError::Malformed)?)
            .ok_or(PayloadError::Malformed)?
            .to_vec();
        let expires_at = field(map, "expires_at")
            .and_then(as_i64)
            .ok_or(PayloadError::Malformed)?;
        if expires_at <= 0 {
            return Err(PayloadError::Malformed);
        }
        let _ = as_text;
        Ok(Self {
            job_id: id("job_id")?,
            printer_uid: id("printer_uid")?,
            connector_id: id("connector_id")?,
            expires_at,
            ephemeral: fixed_bytes::<32>(field(map, "ephemeral").ok_or(PayloadError::Malformed)?)
                .ok_or(PayloadError::Malformed)?,
            nonce: fixed_bytes::<24>(field(map, "nonce").ok_or(PayloadError::Malformed)?)
                .ok_or(PayloadError::Malformed)?,
            ciphertext,
            signature: fixed_bytes::<64>(field(map, "signature").ok_or(PayloadError::Malformed)?)
                .ok_or(PayloadError::Malformed)?,
        })
    }

    /// The wire value.
    pub fn value(&self) -> ciborium::Value {
        use ciborium::Value;
        Value::Map(vec![
            (
                Value::Text("job_id".into()),
                Value::Text(self.job_id.clone()),
            ),
            (
                Value::Text("printer_uid".into()),
                Value::Text(self.printer_uid.clone()),
            ),
            (
                Value::Text("connector_id".into()),
                Value::Text(self.connector_id.clone()),
            ),
            (
                Value::Text("expires_at".into()),
                Value::Integer(self.expires_at.into()),
            ),
            (
                Value::Text("ephemeral".into()),
                Value::Bytes(self.ephemeral.to_vec()),
            ),
            (
                Value::Text("nonce".into()),
                Value::Bytes(self.nonce.to_vec()),
            ),
            (
                Value::Text("ciphertext".into()),
                Value::Bytes(self.ciphertext.clone()),
            ),
            (
                Value::Text("signature".into()),
                Value::Bytes(self.signature.to_vec()),
            ),
        ])
    }
}

/// Seal a document to a connector from a client device.
#[allow(clippy::too_many_arguments)]
pub fn seal_e2e(
    client: &ed25519_dalek::SigningKey,
    connector_x25519: &[u8; 32],
    connector_id: &str,
    printer_uid: &str,
    job_id: &str,
    document: &[u8],
    expires_at: i64,
) -> Result<E2eJob, PayloadError> {
    let mut eph_bytes = [0u8; 32];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut eph_bytes);
    let ephemeral = StaticSecret::from(eph_bytes);
    let shared = ephemeral.diffie_hellman(&X25519Public::from(*connector_x25519));
    if shared.as_bytes().iter().all(|byte| *byte == 0) {
        return Err(PayloadError::KeyExchange);
    }
    let eph_public = X25519Public::from(&ephemeral).to_bytes();
    let info = canonical(
        "reyin connect e2e v1",
        Value::Array(vec![
            Value::Bytes(eph_public.to_vec()),
            Value::Bytes(connector_x25519.to_vec()),
            Value::Text(connector_id.to_string()),
        ]),
    )
    .map_err(PayloadError::Codec)?;
    let hk = Hkdf::<Sha256>::new(Some(job_id.as_bytes()), shared.as_bytes());
    let mut key = [0u8; 32];
    hk.expand(&info, &mut key)
        .map_err(|_| PayloadError::KeyExchange)?;
    let mut nonce = [0u8; 24];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce);
    let aad = canonical(
        "reyin connect e2e aad v1",
        Value::Array(vec![
            Value::Text(job_id.to_string()),
            Value::Text(printer_uid.to_string()),
            Value::Text(connector_id.to_string()),
            Value::Integer(expires_at.into()),
        ]),
    )
    .map_err(PayloadError::Codec)?;
    let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| PayloadError::Decrypt)?;
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: document,
                aad: &aad,
            },
        )
        .map_err(|_| PayloadError::Decrypt)?;
    let digest = Sha256::digest(&ciphertext);
    let signed = canonical(
        "reyin connect e2e sig v1",
        Value::Array(vec![
            Value::Text(connector_id.to_string()),
            Value::Text(job_id.to_string()),
            Value::Text(printer_uid.to_string()),
            Value::Integer(expires_at.into()),
            Value::Bytes(eph_public.to_vec()),
            Value::Bytes(nonce.to_vec()),
            Value::Bytes(digest.to_vec()),
        ]),
    )
    .map_err(PayloadError::Codec)?;
    let signature = client.sign(&signed).to_bytes();
    Ok(E2eJob {
        job_id: job_id.to_string(),
        printer_uid: printer_uid.to_string(),
        connector_id: connector_id.to_string(),
        expires_at,
        ephemeral: eph_public,
        nonce,
        ciphertext,
        signature,
    })
}

/// Verify and open an end-to-end job.
pub fn open_e2e(
    keys: &DeviceKeys,
    connector_id: &str,
    job: &E2eJob,
    sender: &VerifyingKey,
    now: i64,
) -> Result<Vec<u8>, PayloadError> {
    if job.connector_id != connector_id {
        return Err(PayloadError::Signature);
    }
    if job.expires_at <= now || job.expires_at > now.saturating_add(24 * 3600) {
        return Err(PayloadError::Expired);
    }
    let digest = Sha256::digest(&job.ciphertext);
    let signed = canonical(
        "reyin connect e2e sig v1",
        Value::Array(vec![
            Value::Text(job.connector_id.clone()),
            Value::Text(job.job_id.clone()),
            Value::Text(job.printer_uid.clone()),
            Value::Integer(job.expires_at.into()),
            Value::Bytes(job.ephemeral.to_vec()),
            Value::Bytes(job.nonce.to_vec()),
            Value::Bytes(digest.to_vec()),
        ]),
    )
    .map_err(PayloadError::Codec)?;
    sender
        .verify_strict(&signed, &Signature::from_bytes(&job.signature))
        .map_err(|_| PayloadError::Signature)?;
    let shared = keys
        .x25519_secret()
        .diffie_hellman(&X25519Public::from(job.ephemeral));
    if shared.as_bytes().iter().all(|byte| *byte == 0) {
        return Err(PayloadError::KeyExchange);
    }
    let info = canonical(
        "reyin connect e2e v1",
        Value::Array(vec![
            Value::Bytes(job.ephemeral.to_vec()),
            Value::Bytes(keys.x25519_public().to_vec()),
            Value::Text(connector_id.to_string()),
        ]),
    )
    .map_err(PayloadError::Codec)?;
    let hk = Hkdf::<Sha256>::new(Some(job.job_id.as_bytes()), shared.as_bytes());
    let mut key = [0u8; 32];
    hk.expand(&info, &mut key)
        .map_err(|_| PayloadError::KeyExchange)?;
    let aad = canonical(
        "reyin connect e2e aad v1",
        Value::Array(vec![
            Value::Text(job.job_id.clone()),
            Value::Text(job.printer_uid.clone()),
            Value::Text(job.connector_id.clone()),
            Value::Integer(job.expires_at.into()),
        ]),
    )
    .map_err(PayloadError::Codec)?;
    let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| PayloadError::Decrypt)?;
    cipher
        .decrypt(
            XNonce::from_slice(&job.nonce),
            Payload {
                msg: &job.ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| PayloadError::Decrypt)
}

/// Relay-side: seal a payload to a connector (used by the fake relay and tests).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn seal_payload(
    connector_x25519: &[u8; 32],
    connector_id: &str,
    dispatch: &[u8; 16],
    plaintext: &[u8],
) -> Result<([u8; 32], Vec<u8>, Vec<u8>, [u8; 32]), PayloadError> {
    let mut eph_bytes = [0u8; 32];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut eph_bytes);
    let ephemeral = StaticSecret::from(eph_bytes);
    let shared = ephemeral.diffie_hellman(&X25519Public::from(*connector_x25519));
    if shared.as_bytes().iter().all(|byte| *byte == 0) {
        return Err(PayloadError::KeyExchange);
    }
    let eph_public = X25519Public::from(&ephemeral).to_bytes();
    let info = canonical(
        "reyin connect payload v1",
        Value::Array(vec![
            Value::Bytes(eph_public.to_vec()),
            Value::Bytes(connector_x25519.to_vec()),
            Value::Text(connector_id.to_string()),
        ]),
    )
    .map_err(PayloadError::Codec)?;
    let hk = Hkdf::<Sha256>::new(Some(dispatch), shared.as_bytes());
    let mut derived = [0u8; 32];
    hk.expand(&info, &mut derived)
        .map_err(|_| PayloadError::KeyExchange)?;
    let mut dispatch_key = [0u8; 32];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut dispatch_key);
    let mut nonce2 = [0u8; 24];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce2);
    let wrap_key =
        XChaCha20Poly1305::new_from_slice(&derived).map_err(|_| PayloadError::Decrypt)?;
    let key_ct = wrap_key
        .encrypt(
            XNonce::from_slice(&nonce2),
            Payload {
                msg: &dispatch_key,
                aad: dispatch,
            },
        )
        .map_err(|_| PayloadError::Decrypt)?;
    let mut sealed_key = Vec::with_capacity(32 + 24 + key_ct.len());
    sealed_key.extend_from_slice(&eph_public);
    sealed_key.extend_from_slice(&nonce2);
    sealed_key.extend_from_slice(&key_ct);
    let aad = canonical(
        "reyin connect payload aad v1",
        Value::Array(vec![
            Value::Bytes(dispatch.to_vec()),
            Value::Text(connector_id.to_string()),
        ]),
    )
    .map_err(PayloadError::Codec)?;
    let mut nonce = [0u8; 24];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce);
    let payload_cipher =
        XChaCha20Poly1305::new_from_slice(&dispatch_key).map_err(|_| PayloadError::Decrypt)?;
    let ct = payload_cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| PayloadError::Decrypt)?;
    let mut sealed = Vec::with_capacity(24 + ct.len());
    sealed.extend_from_slice(&nonce);
    sealed.extend_from_slice(&ct);
    let digest = Sha256::digest(plaintext);
    Ok((eph_public, sealed_key, sealed, digest.into()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn end_to_end_job_round_trips_and_rejects_tampering() {
        let keys = DeviceKeys::random();
        let client = ed25519_dalek::SigningKey::from_bytes(&[4u8; 32]);
        let job = seal_e2e(
            &client,
            &keys.x25519_public(),
            "conn",
            "printer",
            "job-1",
            b"document",
            2_000,
        )
        .unwrap();
        let opened = open_e2e(&keys, "conn", &job, &client.verifying_key(), 1_000).unwrap();
        assert_eq!(opened, b"document");
        assert_eq!(
            open_e2e(&keys, "other", &job, &client.verifying_key(), 1_000),
            Err(PayloadError::Signature)
        );
        assert_eq!(
            open_e2e(&keys, "conn", &job, &client.verifying_key(), 3_000),
            Err(PayloadError::Expired)
        );
        let mut tampered = job.clone();
        tampered.ciphertext[0] ^= 1;
        assert!(open_e2e(&keys, "conn", &tampered, &client.verifying_key(), 1_000).is_err());
    }
}
