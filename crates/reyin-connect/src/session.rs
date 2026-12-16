//! Signed relay session: welcome, certificates, revocation freshness and messages.

use ciborium::Value;
use ed25519_dalek::{Signature, Signer, VerifyingKey};

use crate::cert::{CertError, Certificate, RecoveryReset, RevocationList};
use crate::codec::{CodecError, canonical};
use crate::keys::DeviceKeys;
use crate::message::CrlPush;
use crate::policy::ServerPolicy;
use crate::state::{ConnectorState, SequenceRefusal, StateError};

/// Session failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    /// Certificate or CRL rejected.
    #[error("certificate: {0}")]
    Cert(#[from] CertError),
    /// State rule rejected.
    #[error("state: {0}")]
    State(#[from] StateError),
    /// Codec failure.
    #[error("codec: {0}")]
    Codec(#[from] CodecError),
    /// Signature missing or bad.
    #[error("bad signature")]
    Signature,
    /// Wrong connector or account.
    #[error("wrong connector or account")]
    Identity,
    /// Expired message.
    #[error("expired message")]
    Expired,
    /// Replayed sequence.
    #[error("replayed sequence")]
    Replay,
    /// Sequence or `seq_base` more than 2^32 above the stored floor.
    #[error("sequence jumps too far above the stored floor")]
    SequenceJump,
    /// Malformed message.
    #[error("malformed message")]
    Malformed,
    /// Stale status list.
    #[error("status list is stale")]
    StaleStatus,
}

impl From<SequenceRefusal> for SessionError {
    fn from(refusal: SequenceRefusal) -> Self {
        match refusal {
            SequenceRefusal::Replay => Self::Replay,
            SequenceRefusal::Jump => Self::SequenceJump,
        }
    }
}

/// A certificate and its root signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedCertificate {
    /// The certificate.
    pub cert: Certificate,
    /// Root signature.
    pub signature: [u8; 64],
}

/// Signed relay welcome.
#[derive(Clone, Debug)]
pub struct Welcome {
    /// Signing key id used for the welcome signature.
    pub signer_key_id: String,
    /// Challenge nonce from the connector.
    pub nonce_c: [u8; 32],
    /// Connector id.
    pub connector_id: String,
    /// Account id.
    pub account: String,
    /// Session id.
    pub session: String,
    /// Heartbeat seconds.
    pub heartbeat_s: i64,
    /// Certificates.
    pub certs: Vec<SignedCertificate>,
    /// Current revocation list.
    pub crl: RevocationList,
    /// Status-key signature over the CRL.
    pub crl_signature: [u8; 64],
    /// Newest reset, if any.
    pub newest_reset: Option<(RecoveryReset, [u8; 64])>,
    /// Server policy.
    pub policy: ServerPolicy,
    /// Sequence base.
    pub seq_base: u64,
    /// Unix seconds.
    pub issued_at: i64,
}

impl Welcome {
    /// The signed value.
    pub fn value(&self) -> Value {
        Value::Array(vec![
            Value::Bytes(self.nonce_c.to_vec()),
            Value::Text(self.connector_id.clone()),
            Value::Text(self.account.clone()),
            Value::Text(self.session.clone()),
            Value::Integer(self.heartbeat_s.into()),
            Value::Array(self.certs.iter().map(cert_value).collect()),
            Value::Map(vec![
                (Value::Text("crl".into()), self.crl.value()),
                (
                    Value::Text("sig".into()),
                    Value::Bytes(self.crl_signature.to_vec()),
                ),
            ]),
            self.newest_reset
                .as_ref()
                .map_or(Value::Null, |(reset, sig)| {
                    Value::Array(vec![reset.value(), Value::Bytes(sig.to_vec())])
                }),
            self.policy.value(),
            Value::Integer(self.seq_base.into()),
        ])
    }

    /// Sign the welcome with a signing key.
    ///
    /// Fails if the value cannot be encoded canonically (for example a
    /// policy map with duplicate keys); empty bytes are never signed.
    pub fn sign(&self, key: &ed25519_dalek::SigningKey) -> Result<[u8; 64], CodecError> {
        let bytes = canonical("reyin connect welcome v1", self.value())?;
        Ok(key.sign(&bytes).to_bytes())
    }
}

fn cert_value(entry: &SignedCertificate) -> Value {
    Value::Map(vec![
        (Value::Text("cert".into()), entry.cert.value()),
        (
            Value::Text("sig".into()),
            Value::Bytes(entry.signature.to_vec()),
        ),
    ])
}

/// A signed server message envelope.
#[derive(Clone, Debug, PartialEq)]
pub struct Envelope {
    /// Connector id.
    pub connector_id: String,
    /// Account id.
    pub account: String,
    /// Message type.
    pub kind: String,
    /// Signing key id.
    pub key_id: String,
    /// Sequence number.
    pub seq: u64,
    /// Expiry (Unix seconds).
    pub exp: i64,
    /// Body.
    pub body: Value,
    /// Signature.
    pub signature: [u8; 64],
}

impl Envelope {
    /// The signed value.
    pub fn value(&self) -> Value {
        Value::Array(vec![
            Value::Text(self.connector_id.clone()),
            Value::Text(self.account.clone()),
            Value::Text(self.kind.clone()),
            Value::Text(self.key_id.clone()),
            Value::Integer(self.seq.into()),
            Value::Integer(self.exp.into()),
            self.body.clone(),
        ])
    }

    /// Sign this envelope.
    ///
    /// Fails if the body cannot be encoded canonically (for example duplicate
    /// map keys); empty bytes are never signed.
    pub fn signature(&self, key: &ed25519_dalek::SigningKey) -> Result<[u8; 64], CodecError> {
        let bytes = canonical("reyin connect msg v1", self.value())?;
        Ok(key.sign(&bytes).to_bytes())
    }
}

/// Maximum age of a held revocation list before signed messages stop being
/// accepted, in seconds (84 h).
pub const CRL_MAX_AGE_S: i64 = 84 * 3600;
/// Grace after next_update before a list is considered stale, in seconds (12 h).
pub const CRL_NEXT_UPDATE_GRACE_S: i64 = 12 * 3600;
/// Maximum signed-message lifetime, in seconds.
pub const MESSAGE_MAX_LIFETIME_S: i64 = 300;

/// A certificate trusted for this session, with its validity window.
#[derive(Clone, Copy, Debug)]
struct TrustedCert {
    key: VerifyingKey,
    not_before: i64,
    not_after: i64,
}

impl TrustedCert {
    /// The key, when the certificate is inside its validity window at this time.
    fn at(&self, now: i64) -> Option<VerifyingKey> {
        (now >= self.not_before && now <= self.not_after).then_some(self.key)
    }
}

/// An authenticated session.
pub struct Session {
    /// Connector id.
    pub connector_id: String,
    /// Account.
    pub account: String,
    /// Session id.
    pub session: String,
    /// Heartbeat.
    pub heartbeat_s: i64,
    /// Effective server policy.
    pub policy: ServerPolicy,
    /// State.
    pub state: ConnectorState,
    signing_certs: std::collections::BTreeMap<String, TrustedCert>,
    status_certs: std::collections::BTreeMap<String, TrustedCert>,
    root: VerifyingKey,
}

impl Session {
    /// Create a session with pinned root.
    pub fn new(root: VerifyingKey, connector_id: &str, state: ConnectorState) -> Self {
        Self {
            connector_id: connector_id.to_string(),
            account: String::new(),
            session: String::new(),
            heartbeat_s: 0,
            policy: ServerPolicy {
                exposed: Vec::new(),
                allow_raw: false,
                allow_native: false,
                allow_remote_settings: false,
                max_payload_mib: 0,
                require_confirm_reprint: true,
            },
            state,
            signing_certs: std::collections::BTreeMap::new(),
            status_certs: std::collections::BTreeMap::new(),
            root,
        }
    }

    /// Apply a signed welcome: verify certificates, CRL freshness and nonce binding.
    pub fn apply_welcome(
        &mut self,
        welcome: &Welcome,
        signature: &[u8; 64],
        expected_nonce: &[u8; 32],
        now: i64,
    ) -> Result<(), SessionError> {
        if welcome.connector_id != self.connector_id || &welcome.nonce_c != expected_nonce {
            return Err(SessionError::Identity);
        }
        self.signing_certs.clear();
        self.status_certs.clear();
        for entry in &welcome.certs {
            let key = entry
                .cert
                .verify_with(&self.root, &entry.signature, now)
                .map_err(SessionError::Cert)?;
            self.state.known_key_ids.insert(entry.cert.key_id.clone());
            if self.state.is_revoked(&entry.cert.key_id) {
                continue;
            }
            let trusted = TrustedCert {
                key,
                not_before: entry.cert.not_before,
                not_after: entry.cert.not_after,
            };
            match entry.cert.role {
                crate::cert::CertRole::Signing => {
                    self.signing_certs
                        .insert(entry.cert.key_id.clone(), trusted);
                }
                crate::cert::CertRole::Status => {
                    self.status_certs.insert(entry.cert.key_id.clone(), trusted);
                }
            }
        }
        let signer = self
            .signing_certs
            .get(&welcome.signer_key_id)
            .and_then(|cert| cert.at(now))
            .ok_or(SessionError::Signature)?;
        let bytes = canonical("reyin connect welcome v1", welcome.value())?;
        signer
            .verify_strict(&bytes, &Signature::from_bytes(signature))
            .map_err(|_| SessionError::Signature)?;

        // The newest root-signed reset is verified and recorded before the
        // revocation list: a list carrying the reset epoch must be accepted on
        // the same welcome that introduces the epoch. A reset aimed at another
        // connector is stored (so its epoch is known) but not applied.
        let mut reset_applied = false;
        if let Some((reset, sig)) = &welcome.newest_reset {
            reset.verify(&self.root, sig).map_err(SessionError::Cert)?;
            if reset.applies_to(&self.connector_id) {
                reset_applied = self.state.apply_reset(reset);
            }
            if reset.epoch > self.state.seen_reset_epoch {
                self.state.seen_reset_epoch = reset.epoch;
            }
            self.retain_trusted_certificates();
        }
        let status_key_id = self
            .trusted_crl_signer(&welcome.crl, &welcome.crl_signature, now)?
            .ok_or(SessionError::StaleStatus)?;
        if welcome.crl.issued_at > now.saturating_add(600)
            || welcome
                .crl
                .next_update
                .saturating_add(CRL_NEXT_UPDATE_GRACE_S)
                < now
        {
            return Err(SessionError::StaleStatus);
        }
        self.state
            .apply_crl(&welcome.crl, &status_key_id, now, now)
            .map_err(|_| SessionError::StaleStatus)?;
        // A list delivered in the welcome can revoke a signing or status key.
        // Drop those keys now: the session must not keep trusting a key that
        // this same welcome revoked.
        self.retain_trusted_certificates();
        // A welcome that applies a reset must be signed by a key that reset
        // (and its list) left trusted: otherwise a thief carrying the genuine
        // reset that revokes its key could consume the epoch and use the
        // lifted 2^32 bound below. The caller persists state only on success.
        if reset_applied && !self.signing_certs.contains_key(&welcome.signer_key_id) {
            return Err(SessionError::Signature);
        }
        // One strictly increasing sequence per connector; the welcome's
        // seq_base is a floor the relay promises, so messages below it are
        // replays even when signed by a newly rotated key.
        self.state
            .accept_seq_base(&welcome.signer_key_id, welcome.seq_base, reset_applied)?;
        self.account = welcome.account.clone();
        self.session = welcome.session.clone();
        self.heartbeat_s = welcome.heartbeat_s;
        self.policy = welcome.policy.clone();
        Ok(())
    }

    /// Replace the server policy after a signed policy push.
    pub fn set_policy(&mut self, policy: ServerPolicy) {
        self.policy = policy;
    }

    /// Apply a signed status.crl push.
    ///
    /// The list must be signed by a trusted, unrevoked status key or by the
    /// root key, and it must pass the same freshness and cumulative-revocation
    /// rules as a list delivered in the welcome.
    pub fn apply_crl_push(&mut self, push: &CrlPush, now: i64) -> Result<(), SessionError> {
        let signer = self
            .trusted_crl_signer(&push.crl, &push.signature, now)?
            .ok_or(SessionError::Signature)?;
        if push.crl.issued_at > now.saturating_add(600)
            || push.crl.next_update.saturating_add(CRL_NEXT_UPDATE_GRACE_S) < now
        {
            return Err(SessionError::StaleStatus);
        }
        self.state
            .apply_crl(&push.crl, &signer, now, now)
            .map_err(SessionError::State)?;
        self.retain_trusted_certificates();
        Ok(())
    }

    /// Whether the held revocation list is fresh enough to accept messages.
    pub fn status_is_fresh(&self, now: i64) -> bool {
        self.state.crl_received_at != 0
            && now.saturating_sub(self.state.crl_received_at) <= CRL_MAX_AGE_S
            && now
                <= self
                    .state
                    .crl_next_update
                    .saturating_add(CRL_NEXT_UPDATE_GRACE_S)
    }

    /// Find the key id that signed a list: a trusted status key, or root.
    fn trusted_crl_signer(
        &self,
        crl: &RevocationList,
        signature: &[u8; 64],
        now: i64,
    ) -> Result<Option<String>, SessionError> {
        if crl.verify_signature(&self.root, signature).is_ok() {
            return Ok(Some("root".to_string()));
        }
        for (key_id, cert) in &self.status_certs {
            if self.state.is_revoked(key_id) {
                continue;
            }
            let Some(verifier) = cert.at(now) else {
                continue;
            };
            if crl.verify_signature(&verifier, signature).is_ok() {
                return Ok(Some(key_id.clone()));
            }
        }
        Ok(None)
    }

    fn retain_trusted_certificates(&mut self) {
        let revoked = &self.state.revoked_key_ids;
        self.signing_certs
            .retain(|key_id, _| !revoked.contains(key_id));
        self.status_certs
            .retain(|key_id, _| !revoked.contains(key_id));
    }

    /// Verify and accept one signed server message.
    pub fn accept(&mut self, envelope: &Envelope, now: i64) -> Result<Value, SessionError> {
        if envelope.connector_id != self.connector_id || envelope.account != self.account {
            return Err(SessionError::Identity);
        }
        if envelope.exp <= now || envelope.exp > now.saturating_add(MESSAGE_MAX_LIFETIME_S) {
            return Err(SessionError::Expired);
        }
        if !self.status_is_fresh(now) {
            return Err(SessionError::StaleStatus);
        }
        if self.state.is_revoked(&envelope.key_id) {
            return Err(SessionError::Signature);
        }
        let key = self
            .signing_certs
            .get(&envelope.key_id)
            .and_then(|cert| cert.at(now))
            .ok_or(SessionError::Signature)?;
        let bytes = canonical("reyin connect msg v1", envelope.value())?;
        key.verify_strict(&bytes, &Signature::from_bytes(&envelope.signature))
            .map_err(|_| SessionError::Signature)?;
        self.state.accept_sequence(&envelope.key_id, envelope.seq)?;
        Ok(envelope.body.clone())
    }

    /// The Ed25519 key trusted for a key id at a given time, when its
    /// certificate is inside its validity window.
    pub fn key(&self, key_id: &str, now: i64) -> Option<VerifyingKey> {
        if self.state.is_revoked(key_id) {
            return None;
        }
        self.signing_certs
            .get(key_id)
            .or_else(|| self.status_certs.get(key_id))
            .and_then(|cert| cert.at(now))
    }

    /// The root key pinned for this session.
    pub fn root(&self) -> VerifyingKey {
        self.root
    }
}

/// Connector auth frame value for hello.
pub fn auth_value(
    keys: &DeviceKeys,
    connector_id: &str,
    nonce_s: &[u8; 32],
    nonce_c: &[u8; 32],
    ts: i64,
    last_seq: u64,
) -> (Value, [u8; 64]) {
    let value = Value::Array(vec![
        Value::Bytes(nonce_s.to_vec()),
        Value::Bytes(nonce_c.to_vec()),
        Value::Integer(ts.into()),
        Value::Text(connector_id.to_string()),
        Value::Integer(last_seq.into()),
    ]);
    // Fixed fields only (bytes, integers, text; no map), so encoding cannot fail.
    let bytes = canonical("reyin connect auth v1", value.clone())
        .expect("an auth array of fixed scalar fields always encodes");
    (value, keys.signing().sign(&bytes).to_bytes())
}

/// Verify an auth frame value against the connector identity and nonces.
#[allow(clippy::too_many_arguments)]
pub fn verify_auth(
    value: &Value,
    signature: &[u8; 64],
    identity: &VerifyingKey,
    nonce_s: &[u8; 32],
    nonce_c: &[u8; 32],
    connector_id: &str,
    last_seq: u64,
    ts: i64,
    now: i64,
) -> Result<(), SessionError> {
    if (i128::from(ts) - i128::from(now)).abs() > 300 {
        return Err(SessionError::Expired);
    }
    let expected = Value::Array(vec![
        Value::Bytes(nonce_s.to_vec()),
        Value::Bytes(nonce_c.to_vec()),
        Value::Integer(ts.into()),
        Value::Text(connector_id.to_string()),
        Value::Integer(last_seq.into()),
    ]);
    if &expected != value {
        return Err(SessionError::Malformed);
    }
    let bytes = canonical("reyin connect auth v1", expected)?;
    identity
        .verify_strict(&bytes, &Signature::from_bytes(signature))
        .map_err(|_| SessionError::Signature)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::cert::{CertRole, key_id};
    use ed25519_dalek::SigningKey;

    fn signed_cert(
        root: &SigningKey,
        signer: &SigningKey,
        role: CertRole,
        now: i64,
    ) -> SignedCertificate {
        let cert = Certificate {
            key_id: key_id(&signer.verifying_key().to_bytes()),
            role,
            pubkey: signer.verifying_key().to_bytes(),
            not_before: now - 10,
            not_after: now + 10_000,
        };
        let bytes = canonical("reyin connect cert v1", cert.value()).unwrap();
        let signature = root.sign(&bytes).to_bytes();
        SignedCertificate { cert, signature }
    }

    fn make_welcome(root: &SigningKey, signing: &SigningKey, now: i64) -> (Welcome, [u8; 64]) {
        let cert = signed_cert(root, signing, CertRole::Signing, now);
        let status = signed_cert(root, signing, CertRole::Status, now);
        let crl = RevocationList {
            seq: 1,
            reset_epoch: 0,
            revoked_key_ids: Vec::new(),
            issued_at: now,
            next_update: now + 3600,
        };
        let crl_bytes = canonical("reyin connect crl v1", crl.value()).unwrap();
        let crl_signature = signing.sign(&crl_bytes).to_bytes();
        let welcome = Welcome {
            signer_key_id: cert.cert.key_id.clone(),
            nonce_c: [1u8; 32],
            connector_id: "conn".into(),
            account: "acct".into(),
            session: "session".into(),
            heartbeat_s: 30,
            certs: vec![cert, status],
            crl,
            crl_signature,
            newest_reset: None,
            policy: ServerPolicy {
                exposed: vec!["printer".into()],
                allow_raw: true,
                allow_native: true,
                allow_remote_settings: true,
                max_payload_mib: 64,
                require_confirm_reprint: false,
            },
            seq_base: 0,
            issued_at: now,
        };
        let signature = welcome.sign(signing).unwrap();
        (welcome, signature)
    }

    fn envelope(kind: &str, body: Value, signing: &SigningKey, now: i64) -> Envelope {
        let mut envelope = Envelope {
            connector_id: "conn".into(),
            account: "acct".into(),
            kind: kind.into(),
            key_id: key_id(&signing.verifying_key().to_bytes()),
            seq: 1,
            exp: now.saturating_add(60),
            body,
            signature: [0u8; 64],
        };
        envelope.signature = envelope.signature(signing).unwrap();
        envelope
    }

    #[test]
    fn welcome_and_messages_verify_and_reject_replays() {
        let now = 1_000;
        let root = SigningKey::from_bytes(&[1u8; 32]);
        let signing = SigningKey::from_bytes(&[2u8; 32]);
        let (welcome, signature) = make_welcome(&root, &signing, now);
        let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
        session
            .apply_welcome(&welcome, &signature, &[1u8; 32], now)
            .unwrap();
        assert_eq!(session.account, "acct");
        assert_eq!(session.policy.exposed, vec!["printer"]);
        let envelope = envelope("job.offer", Value::Text("body".into()), &signing, now);
        assert_eq!(
            session.accept(&envelope, now).unwrap(),
            Value::Text("body".into())
        );
        assert_eq!(session.accept(&envelope, now), Err(SessionError::Replay));
        let mut changed = envelope;
        changed.seq = 2;
        changed.exp = now - 1;
        changed.signature = changed.signature(&signing).unwrap();
        assert_eq!(session.accept(&changed, now), Err(SessionError::Expired));
    }

    #[test]
    fn rejects_revoked_certificates_stale_crls_and_wrong_accounts() {
        let now = 1_000;
        let root = SigningKey::from_bytes(&[1u8; 32]);
        let signing = SigningKey::from_bytes(&[2u8; 32]);
        let (welcome, signature) = make_welcome(&root, &signing, now);

        let mut revoked = ConnectorState::default();
        revoked
            .revoked_key_ids
            .insert(key_id(&signing.verifying_key().to_bytes()));
        let mut session = Session::new(root.verifying_key(), "conn", revoked);
        assert!(
            session
                .apply_welcome(&welcome, &signature, &[1u8; 32], now)
                .is_err()
        );

        let mut stale = welcome.clone();
        stale.crl.next_update = now - 100_000;
        let stale_sig = stale.sign(&signing).unwrap();
        let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
        assert_eq!(
            session.apply_welcome(&stale, &stale_sig, &[1u8; 32], now),
            Err(SessionError::StaleStatus)
        );

        let (welcome2, signature2) = make_welcome(&root, &signing, now);
        let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
        session
            .apply_welcome(&welcome2, &signature2, &[1u8; 32], now)
            .unwrap();
        let mut wrong = envelope("job.offer", Value::Null, &signing, now);
        wrong.account = "other".into();
        assert_eq!(session.accept(&wrong, now), Err(SessionError::Identity));
    }

    #[test]
    fn rejects_wrong_nonce_status_signing_and_bad_key_ids() {
        let now = 1_000;
        let root = SigningKey::from_bytes(&[1u8; 32]);
        let signing = SigningKey::from_bytes(&[2u8; 32]);
        let (welcome, signature) = make_welcome(&root, &signing, now);
        let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
        assert!(
            session
                .apply_welcome(&welcome, &signature, &[9u8; 32], now)
                .is_err()
        );

        let mut bad_id = signed_cert(&root, &signing, CertRole::Signing, now);
        bad_id.cert.key_id = "sha256:not-the-key".into();
        let bytes = canonical("reyin connect cert v1", bad_id.cert.value()).unwrap();
        bad_id.signature = root.sign(&bytes).to_bytes();
        assert!(
            bad_id
                .cert
                .verify_with(&root.verifying_key(), &bad_id.signature, now)
                .is_err()
        );

        let signing_cert = signed_cert(&root, &signing, CertRole::Signing, now);
        let status_key = SigningKey::from_bytes(&[3u8; 32]);
        let status_cert = signed_cert(&root, &status_key, CertRole::Status, now);
        let mut welcome = welcome;
        welcome.certs = vec![signing_cert, status_cert.clone()];
        welcome.signer_key_id = status_cert.cert.key_id.clone();
        let signature = welcome.sign(&signing).unwrap();
        let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
        assert_eq!(
            session.apply_welcome(&welcome, &signature, &[1u8; 32], now),
            Err(SessionError::Signature)
        );
    }

    #[test]
    fn rejects_messages_after_crl_staleness_and_accepts_root_signed_crl() {
        let now = 1_000;
        let root = SigningKey::from_bytes(&[1u8; 32]);
        let signing = SigningKey::from_bytes(&[2u8; 32]);
        let (welcome, signature) = make_welcome(&root, &signing, now);
        let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
        session
            .apply_welcome(&welcome, &signature, &[1u8; 32], now)
            .unwrap();
        let mut envelope = envelope("job.offer", Value::Null, &signing, now);
        envelope.exp = now + 85 * 3600 + 60;
        envelope.signature = envelope.signature(&signing).unwrap();
        assert_eq!(
            session.accept(&envelope, now + 85 * 3600),
            Err(SessionError::StaleStatus)
        );

        let (mut root_welcome, _) = make_welcome(&root, &signing, now);
        root_welcome.crl_signature = root
            .sign(&canonical("reyin connect crl v1", root_welcome.crl.value()).unwrap())
            .to_bytes();
        let signature = root_welcome.sign(&signing).unwrap();
        let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
        session
            .apply_welcome(&root_welcome, &signature, &[1u8; 32], now)
            .unwrap();
        assert!(session.status_is_fresh(now));
    }

    #[test]
    fn crl_push_accepts_a_second_status_key_and_revokes_its_signer() {
        let now = 1_000;
        let root = SigningKey::from_bytes(&[1u8; 32]);
        let signing = SigningKey::from_bytes(&[2u8; 32]);
        let status_a = SigningKey::from_bytes(&[3u8; 32]);
        let status_b = SigningKey::from_bytes(&[4u8; 32]);
        let (mut welcome, _) = make_welcome(&root, &signing, now);
        welcome
            .certs
            .push(signed_cert(&root, &status_a, CertRole::Status, now));
        welcome
            .certs
            .push(signed_cert(&root, &status_b, CertRole::Status, now));
        let signature = welcome.sign(&signing).unwrap();
        let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
        session
            .apply_welcome(&welcome, &signature, &[1u8; 32], now)
            .unwrap();

        // status_b signs the pushed list; status_c (untrusted) must be rejected.
        let crl = RevocationList {
            seq: 2,
            reset_epoch: 0,
            revoked_key_ids: vec![key_id(&status_a.verifying_key().to_bytes())],
            issued_at: now + 10,
            next_update: now + 3600,
        };
        let push = CrlPush {
            crl: crl.clone(),
            signature: status_b
                .sign(&canonical("reyin connect crl v1", crl.value()).unwrap())
                .to_bytes(),
        };
        session.apply_crl_push(&push, now + 20).unwrap();
        assert!(
            session
                .state
                .is_revoked(&key_id(&status_a.verifying_key().to_bytes())),
            "revoked status key"
        );
        assert_eq!(
            session
                .state
                .status_sequence
                .get(&key_id(&status_b.verifying_key().to_bytes())),
            Some(&2)
        );
        let signing_key_id = key_id(&signing.verifying_key().to_bytes());
        assert_eq!(
            session.state.sequence.get(&signing_key_id),
            None,
            "pushing lists does not advance message sequences"
        );

        // A list signed by an untrusted key is rejected.
        let mut next = crl.clone();
        next.seq = 3;
        next.issued_at = now + 30;
        let mut forged = CrlPush {
            crl: next,
            signature: [0u8; 64],
        };
        let forged_key = SigningKey::from_bytes(&[9u8; 32]);
        forged.signature = forged_key
            .sign(&canonical("reyin connect crl v1", forged.crl.value()).unwrap())
            .to_bytes();
        assert_eq!(
            session.apply_crl_push(&forged, now + 40),
            Err(SessionError::Signature)
        );
    }

    #[test]
    fn policy_push_replaces_the_server_policy() {
        let now = 1_000;
        let root = SigningKey::from_bytes(&[1u8; 32]);
        let signing = SigningKey::from_bytes(&[2u8; 32]);
        let (welcome, signature) = make_welcome(&root, &signing, now);
        let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
        session
            .apply_welcome(&welcome, &signature, &[1u8; 32], now)
            .unwrap();
        let policy = ServerPolicy {
            exposed: vec!["other".into()],
            allow_raw: false,
            ..welcome.policy.clone()
        };
        session.set_policy(policy.clone());
        assert_eq!(session.policy, policy);
    }

    #[test]
    fn untrusted_time_arithmetic_cannot_overflow() {
        let now = 1_000;
        let root = SigningKey::from_bytes(&[1u8; 32]);
        let signing = SigningKey::from_bytes(&[2u8; 32]);
        let (mut welcome, _) = make_welcome(&root, &signing, now);
        welcome.crl.next_update = i64::MAX;
        welcome.crl_signature = signing
            .sign(&canonical("reyin connect crl v1", welcome.crl.value()).unwrap())
            .to_bytes();
        let signature = welcome.sign(&signing).unwrap();
        let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
        assert!(
            session
                .apply_welcome(&welcome, &signature, &[1u8; 32], now)
                .is_ok(),
            "future dating is handled by the issued_at rule"
        );
        let mut envelope = envelope("job.offer", Value::Null, &signing, now);
        envelope.exp = i64::MAX;
        envelope.signature = envelope.signature(&signing).unwrap();
        assert_eq!(session.accept(&envelope, now), Err(SessionError::Expired));
    }
}
